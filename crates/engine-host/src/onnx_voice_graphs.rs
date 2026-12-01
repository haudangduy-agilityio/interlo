//! Runtime sessions and graph calls for voice synthesis.

use crate::error::EngineError;
use crate::onnx_seq2seq::run_failed;
use crate::onnx_vad::{file_name, shared_environment};
use crate::voice_rules::{
    external_weight_name, CodecAudio, Frame, StepFailed, VoiceModel, VoiceSizes, LABEL,
};
use ort::environment::Environment;
use ort::session::{Session, SessionInputValue, SessionOutputs};
use ort::value::{DynValue, PrimitiveTensorElementType, Tensor};
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

/// Starting bound in bytes for the codec graph, the one graph that the adapter
/// reads into memory itself. The other graphs hold their weights and go to the
/// runtime by path; the caller supplies verified files.
const MAX_CODEC_GRAPH_BYTES: u64 = 64 * 1024 * 1024;
/// Starting bound in bytes for the external weight file.
const MAX_WEIGHT_BYTES: u64 = 256 * 1024 * 1024;
pub(crate) const TEXT_ENCODER_FILE: &str = "text_encoder.onnx";
pub(crate) const PREFIX_STEP_FILE: &str = "prefix_step.onnx";
pub(crate) const LOCAL_FRAME_DECODE_FILE: &str = "local_frame_decode.onnx";
pub(crate) const CODEC_GRAPH_FILE: &str = "codec/decode_full.onnx";
pub(crate) const CODEC_WEIGHTS_FILE: &str = "codec/decode_shared.data";
pub(crate) const VOICE_PRESET_FILE: &str = "voices/preset.bin";
pub(crate) const MODEL_FILES: [&str; 5] = [
    TEXT_ENCODER_FILE,
    PREFIX_STEP_FILE,
    LOCAL_FRAME_DECODE_FILE,
    CODEC_GRAPH_FILE,
    CODEC_WEIGHTS_FILE,
];
const INTRA_OP_THREADS: usize = 4;
const TEXT_TEMPERATURE: f32 = 1.0;
const TEXT_TOPK: i64 = 50;
const AUDIO_TEMPERATURE: f32 = 0.8;
const AUDIO_TOPK: i64 = 25;
const AUDIO_TOPP: f32 = 0.95;
const REPETITION_PENALTY: f32 = 1.2;
const CFG_SCALE: f32 = 1.0;

/// The loaded sessions of one voice model.
pub(crate) struct VoiceGraphs {
    text_encoder: Session,
    prefix_step: Session,
    local_frame_decode: Session,
    codec: Session,
    /// The runtime reads the codec weights from this buffer. Declared after the
    /// sessions so that it is dropped after them.
    _codec_weights: Arc<[u8]>,
}

/// Load the sessions from `dir`. The codec weights go to the runtime from
/// memory, under the name that the codec graph holds; nothing is written.
pub(crate) fn load(dir: &Path) -> Result<VoiceGraphs, EngineError> {
    let codec_path = dir.join(CODEC_GRAPH_FILE);
    let codec_graph = read_bounded(&codec_path, MAX_CODEC_GRAPH_BYTES)?;
    let weight_name = external_weight_name(&codec_graph)?;
    let weights: Arc<[u8]> = Arc::from(read_bounded(
        &dir.join(CODEC_WEIGHTS_FILE),
        MAX_WEIGHT_BYTES,
    )?);

    let environment = shared_environment()
        .map_err(|_| EngineError::Backend(format!("{LABEL}: runtime start failed")))?;
    let text_encoder = load_session(&environment, &dir.join(TEXT_ENCODER_FILE), None)?;
    let prefix_step = load_session(&environment, &dir.join(PREFIX_STEP_FILE), None)?;
    let local_frame_decode = load_session(&environment, &dir.join(LOCAL_FRAME_DECODE_FILE), None)?;
    let codec = load_session(
        &environment,
        &codec_path,
        Some((&weight_name, Arc::clone(&weights))),
    )?;
    Ok(VoiceGraphs {
        text_encoder,
        prefix_step,
        local_frame_decode,
        codec,
        _codec_weights: weights,
    })
}

fn read_bounded(path: &Path, maximum: u64) -> Result<Vec<u8>, EngineError> {
    let name = file_name(path);
    let file = std::fs::File::open(path)
        .map_err(|_| EngineError::Backend(format!("cannot read {name}")))?;
    read_capped(file, maximum, &name)
}

fn read_capped(reader: impl Read, maximum: u64, name: &str) -> Result<Vec<u8>, EngineError> {
    let mut bytes = Vec::new();
    reader
        .take(maximum.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| EngineError::Backend(format!("cannot read {name}")))?;
    if bytes.len() as u64 > maximum {
        return Err(EngineError::Backend(format!(
            "{name} is larger than {maximum} bytes"
        )));
    }
    Ok(bytes)
}

fn load_session(
    environment: &Environment,
    path: &Path,
    weights: Option<(&str, Arc<[u8]>)>,
) -> Result<Session, EngineError> {
    let name = file_name(path);
    // The runtime text may hold the model folder, so the error is fixed.
    let fail = || run_failed(LABEL, &format!("load {name}"));
    let mut builder = Session::builder(environment)
        .map_err(|_| fail())?
        .with_intra_threads(INTRA_OP_THREADS)
        .map_err(|_| fail())?;
    if let Some((name, bytes)) = weights {
        builder = builder
            .with_external_initializer_file_in_memory(name, bytes)
            .map_err(|_| fail())?;
    }
    builder.commit_from_file(path).map_err(|_| fail())
}

fn tensor<T: PrimitiveTensorElementType + std::fmt::Debug + Clone + 'static>(
    shape: &[usize],
    values: Vec<T>,
) -> Result<SessionInputValue<'static>, StepFailed> {
    Tensor::from_array((shape.to_vec(), values))
        .map(|tensor| tensor.into_dyn().into())
        .map_err(|_| StepFailed)
}

/// Take one output as an owned runtime value.
fn output(outputs: &mut SessionOutputs<'_>, name: &str) -> Result<DynValue, StepFailed> {
    outputs.remove(name).ok_or(StepFailed)
}

fn values<T: PrimitiveTensorElementType>(value: &DynValue) -> Result<&[T], StepFailed> {
    value
        .try_extract_tensor::<T>()
        .map(|(_, data)| data)
        .map_err(|_| StepFailed)
}

/// The state of one synthesis call. The cache and the text tensors stay runtime
/// values and go back into the next run without a copy.
pub(crate) struct VoiceRun<'a> {
    graphs: &'a mut VoiceGraphs,
    sizes: VoiceSizes,
    preset: &'a [f32],
    start_embed: Vec<f32>,
    cross_kv: Option<DynValue>,
    text_valid: Option<DynValue>,
    hidden: Vec<f32>,
    cache: Option<(DynValue, DynValue)>,
}

impl<'a> VoiceRun<'a> {
    pub(crate) fn new(graphs: &'a mut VoiceGraphs, sizes: VoiceSizes, preset: &'a [f32]) -> Self {
        Self {
            graphs,
            sizes,
            preset,
            start_embed: Vec::new(),
            cross_kv: None,
            text_valid: None,
            hidden: Vec::new(),
            cache: None,
        }
    }

    /// One run of the prefix graph over `use_embed.len()` new positions.
    fn prefix(
        &mut self,
        embed: Vec<f32>,
        use_embed: Vec<bool>,
        codes: Vec<i64>,
        positions: Vec<i64>,
        bidirectional: Vec<bool>,
    ) -> Result<(), StepFailed> {
        let sizes = self.sizes;
        let length = use_embed.len();
        let (past, past_valid) = self.cache.take().ok_or(StepFailed)?;
        let cross_kv = self.cross_kv.as_ref().ok_or(StepFailed)?;
        let text_valid = self.text_valid.as_ref().ok_or(StepFailed)?;
        let inputs: Vec<(&str, SessionInputValue<'_>)> = vec![
            (
                "external_embed",
                tensor(&[1, length, sizes.d_model], embed)?,
            ),
            ("use_external_embed", tensor(&[1, length], use_embed)?),
            (
                "frame_codes",
                tensor(&[1, length, sizes.num_codebooks], codes)?,
            ),
            ("new_pos", tensor(&[1, length], positions)?),
            ("new_valid", tensor(&[1, length], vec![true; length])?),
            ("new_bidirectional", tensor(&[1, length], bidirectional)?),
            ("packed_kv", past.into()),
            ("past_valid", past_valid.into()),
            ("cross_kv", cross_kv.into()),
            ("text_valid", text_valid.into()),
        ];
        let mut outputs = self
            .graphs
            .prefix_step
            .run(inputs)
            .map_err(|_| StepFailed)?;
        let hidden = output(&mut outputs, "hidden")?;
        let hidden = values::<f32>(&hidden)?;
        let start = hidden.len().checked_sub(sizes.d_model).ok_or(StepFailed)?;
        self.hidden = hidden.get(start..).ok_or(StepFailed)?.to_vec();
        self.cache = Some((
            output(&mut outputs, "new_packed_kv")?,
            output(&mut outputs, "full_valid")?,
        ));
        Ok(())
    }
}

impl VoiceModel for VoiceRun<'_> {
    fn encode_text(&mut self, ids: &[i64]) -> Result<(), StepFailed> {
        let length = i64::try_from(ids.len()).map_err(|_| StepFailed)?;
        let inputs: Vec<(&str, SessionInputValue<'_>)> = vec![
            ("text_ids", tensor(&[1, ids.len()], ids.to_vec())?),
            ("txt_lengths", tensor(&[1], vec![length])?),
        ];
        let mut outputs = self
            .graphs
            .text_encoder
            .run(inputs)
            .map_err(|_| StepFailed)?;
        let start = output(&mut outputs, "soa_embed")?;
        self.start_embed = values::<f32>(&start)?.to_vec();
        if self.start_embed.len() != self.sizes.d_model {
            return Err(StepFailed);
        }
        self.cross_kv = Some(output(&mut outputs, "cross_kv")?);
        self.text_valid = Some(output(&mut outputs, "text_valid")?);
        Ok(())
    }

    fn first_step(&mut self) -> Result<(), StepFailed> {
        let sizes = self.sizes;
        let voice_rows = sizes.n_voice_queries;
        let length = voice_rows + 1;
        let mut embed = self.preset.to_vec();
        embed.extend_from_slice(&self.start_embed);
        if embed.len() != length * sizes.d_model {
            return Err(StepFailed);
        }
        // An empty cache: no past positions yet.
        let head_width = sizes.d_model / sizes.n_heads;
        let past = Tensor::from_array((
            vec![sizes.n_layers, 2, 1, sizes.n_heads, 0, head_width],
            Vec::<f32>::new(),
        ))
        .map_err(|_| StepFailed)?;
        let past_valid =
            Tensor::from_array((vec![1_usize, 0], Vec::<bool>::new())).map_err(|_| StepFailed)?;
        self.cache = Some((past.into_dyn(), past_valid.into_dyn()));
        let positions = (0_i64..).take(length).collect();
        let mut bidirectional = vec![true; voice_rows];
        bidirectional.push(false);
        self.prefix(
            embed,
            vec![true; length],
            vec![0; length * sizes.num_codebooks],
            positions,
            bidirectional,
        )
    }

    fn decode_frame(
        &mut self,
        refuse_end: bool,
        seen: &[bool],
        ctrl_draw: f32,
        code_draws: &[f32],
    ) -> Result<Frame, StepFailed> {
        let sizes = self.sizes;
        let inputs: Vec<(&str, SessionInputValue<'_>)> = vec![
            (
                "global_hidden",
                tensor(&[1, sizes.d_model], self.hidden.clone())?,
            ),
            ("forbid_eoa", tensor(&[1], vec![refuse_end])?),
            ("text_temperature", tensor(&[1], vec![TEXT_TEMPERATURE])?),
            ("text_topk", tensor(&[1], vec![TEXT_TOPK])?),
            ("audio_temperature", tensor(&[1], vec![AUDIO_TEMPERATURE])?),
            ("audio_topk", tensor(&[1], vec![AUDIO_TOPK])?),
            ("audio_topp", tensor(&[1], vec![AUDIO_TOPP])?),
            (
                "audio_repetition_penalty",
                tensor(&[1], vec![REPETITION_PENALTY])?,
            ),
            (
                "seen_mask",
                tensor(
                    &[1, sizes.num_codebooks, sizes.codebook_size],
                    seen.to_vec(),
                )?,
            ),
            ("ctrl_random_u", tensor(&[1], vec![ctrl_draw])?),
            (
                "audio_random_u",
                tensor(&[1, sizes.num_codebooks], code_draws.to_vec())?,
            ),
            ("cfg_scale", tensor(&[1], vec![CFG_SCALE])?),
        ];
        let mut outputs = self
            .graphs
            .local_frame_decode
            .run(inputs)
            .map_err(|_| StepFailed)?;
        let end = output(&mut outputs, "is_eoa")?;
        let end = *values::<i32>(&end)?.first().ok_or(StepFailed)?;
        let codes = output(&mut outputs, "codes")?;
        Ok(Frame {
            codes: values::<i32>(&codes)?
                .iter()
                .map(|&code| i64::from(code))
                .collect(),
            is_end: end != 0,
        })
    }

    fn next_step(&mut self, index: usize, codes: &[i64]) -> Result<(), StepFailed> {
        let sizes = self.sizes;
        // The voice rows and the start row come first, then one row per frame.
        let position = i64::try_from(sizes.n_voice_queries + index).map_err(|_| StepFailed)?;
        self.prefix(
            vec![0.0; sizes.d_model],
            vec![false],
            codes.to_vec(),
            vec![position],
            vec![false],
        )
    }

    fn decode_audio(&mut self, frames: &[Vec<i64>]) -> Result<CodecAudio, StepFailed> {
        let books = self.sizes.num_codebooks;
        let count = i32::try_from(frames.len()).map_err(|_| StepFailed)?;
        let codes = frames
            .iter()
            .flatten()
            .map(|&code| i32::try_from(code).map_err(|_| StepFailed))
            .collect::<Result<Vec<_>, _>>()?;
        let inputs: Vec<(&str, SessionInputValue<'_>)> = vec![
            ("audio_codes", tensor(&[1, frames.len(), books], codes)?),
            ("audio_code_lengths", tensor(&[1], vec![count])?),
        ];
        let mut outputs = self.graphs.codec.run(inputs).map_err(|_| StepFailed)?;
        let length = output(&mut outputs, "audio_lengths")?;
        let length = i64::from(*values::<i32>(&length)?.first().ok_or(StepFailed)?);
        let audio = output(&mut outputs, "audio")?;
        let (shape, samples) = audio.try_extract_tensor::<f32>().map_err(|_| StepFailed)?;
        Ok(CodecAudio {
            shape: shape.to_vec(),
            samples: samples.to_vec(),
            length,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::read_capped;
    use crate::error::EngineError;
    use std::io::{self, Read};

    struct FailingReader;

    impl Read for FailingReader {
        fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("reader failed"))
        }
    }

    fn backend_text(error: EngineError) -> String {
        match error {
            EngineError::Backend(text) => text,
            other => other.to_string(),
        }
    }

    #[test]
    fn read_capped_accepts_maximum_and_rejects_one_more() {
        assert_eq!(read_capped(&b"abcd"[..], 4, "graph").unwrap(), b"abcd");
        assert_eq!(
            backend_text(read_capped(&b"abcde"[..], 4, "graph").unwrap_err()),
            "graph is larger than 4 bytes"
        );
    }

    #[test]
    fn read_capped_reports_reader_failure() {
        assert_eq!(
            backend_text(read_capped(FailingReader, 4, "graph").unwrap_err()),
            "cannot read graph"
        );
    }
}
