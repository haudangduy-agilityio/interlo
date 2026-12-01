//! Pure rules for the local voice adapter.

use crate::error::EngineError;
use crate::onnx_seq2seq::{compose, config_error, config_size, run_failed};
use meeting_core::protocol::Language;

pub(crate) const LABEL: &str = "voice model";
pub(crate) const SAMPLE_RATE_HZ: u32 = 48_000;
pub(crate) const MAX_TEXT_IDS: usize = 512;
pub(crate) const REFUSED_END_FRAMES: usize = 4;
pub(crate) const MAX_FRAMES: usize = 1_500;
pub(crate) const BASE_FRAMES: usize = 50; // Starting frame limit; one frame is 80 ms of audio.
pub(crate) const FRAMES_PER_TEXT_ID: usize = 12; // Starting frame limit; one frame is 80 ms of audio.
const MAX_TABLE_VALUES: usize = 1 << 22;
const WRAPPER_IDS: usize = 2;
const START_ID: i64 = 1;
const END_ID: i64 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct VoiceSizes {
    pub(crate) num_codebooks: usize,
    pub(crate) codebook_size: usize,
    pub(crate) d_model: usize,
    pub(crate) n_heads: usize,
    pub(crate) n_layers: usize,
    pub(crate) n_voice_queries: usize,
    pub(crate) sample_rate: usize,
}

pub(crate) fn voice_sizes(config: &str) -> Result<VoiceSizes, EngineError> {
    let sizes = VoiceSizes {
        num_codebooks: config_size(config, "num_codebooks")?,
        codebook_size: config_size(config, "codebook_size")?,
        d_model: config_size(config, "d_model")?,
        n_heads: config_size(config, "n_heads")?,
        n_layers: config_size(config, "n_layers")?,
        n_voice_queries: config_size(config, "n_voice_queries")?,
        sample_rate: config_size(config, "sample_rate")?,
    };
    if sizes.sample_rate != SAMPLE_RATE_HZ as usize {
        return Err(config_error("value is not supported", "sample_rate"));
    }
    if !sizes.d_model.is_multiple_of(sizes.n_heads) {
        return Err(config_error("value is not supported", "d_model"));
    }
    let table_size = sizes
        .num_codebooks
        .checked_mul(sizes.codebook_size)
        .ok_or_else(|| config_error("value is out of range", "codebook_size"))?;
    if table_size > MAX_TABLE_VALUES {
        return Err(config_error("value is out of range", "codebook_size"));
    }
    let preset_size = sizes
        .n_voice_queries
        .checked_mul(sizes.d_model)
        .ok_or_else(|| config_error("value is out of range", "n_voice_queries"))?;
    if preset_size > MAX_TABLE_VALUES {
        return Err(config_error("value is out of range", "n_voice_queries"));
    }
    let frame_table_size = sizes
        .n_voice_queries
        .checked_add(1)
        .and_then(|rows| rows.checked_mul(sizes.num_codebooks))
        .ok_or_else(|| config_error("value is out of range", "num_codebooks"))?;
    if frame_table_size > MAX_TABLE_VALUES {
        return Err(config_error("value is out of range", "num_codebooks"));
    }
    Ok(sizes)
}

pub(crate) fn run_request<T>(
    language: Language,
    text: &str,
    encode: impl FnOnce(&str) -> Result<Vec<i64>, StepFailed>,
    run: impl FnOnce(Vec<i64>) -> Result<T, EngineError>,
) -> Result<Option<T>, EngineError> {
    if language != Language::En {
        return Err(rule_error("only English is supported"));
    }
    let Some(cleaned) = prepare_text(text)? else {
        return Ok(None);
    };
    let body = encode(&cleaned).map_err(|_| run_failed(LABEL, "token encode"))?;
    let ids = wrap_ids(&body)?;
    run(ids).map(Some)
}

pub(crate) fn prepare_text(text: &str) -> Result<Option<String>, EngineError> {
    let composed = compose(LABEL, text)?;
    let cleaned = composed.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.chars().any(char::is_alphanumeric) {
        Ok(Some(cleaned))
    } else {
        Ok(None)
    }
}

pub(crate) fn wrap_ids(body: &[i64]) -> Result<Vec<i64>, EngineError> {
    if body.len() > MAX_TEXT_IDS {
        return Err(rule_error("the input is too long"));
    }
    let mut ids = Vec::with_capacity(body.len() + 2);
    ids.push(START_ID);
    ids.extend_from_slice(body);
    ids.push(END_ID);
    Ok(ids)
}

pub(crate) fn frame_limit_for(wrapped_ids: &[i64]) -> usize {
    let body_ids = wrapped_ids.len().saturating_sub(WRAPPER_IDS);
    BASE_FRAMES
        .saturating_add(FRAMES_PER_TEXT_ID.saturating_mul(body_ids))
        .min(MAX_FRAMES)
}

#[derive(Debug)]
pub(crate) struct StepFailed;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Frame {
    pub(crate) codes: Vec<i64>,
    pub(crate) is_end: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CodecAudio {
    pub(crate) shape: Vec<i64>,
    pub(crate) samples: Vec<f32>,
    pub(crate) length: i64,
}

pub(crate) trait VoiceModel {
    fn encode_text(&mut self, ids: &[i64]) -> Result<(), StepFailed>;
    fn first_step(&mut self) -> Result<(), StepFailed>;
    fn decode_frame(
        &mut self,
        refuse_end: bool,
        seen: &[bool],
        ctrl_draw: f32,
        code_draws: &[f32],
    ) -> Result<Frame, StepFailed>;
    fn next_step(&mut self, index: usize, codes: &[i64]) -> Result<(), StepFailed>;
    fn decode_audio(&mut self, frames: &[Vec<i64>]) -> Result<CodecAudio, StepFailed>;
}

pub(crate) fn generate_audio<M: VoiceModel>(
    model: &mut M,
    ids: &[i64],
    limit: usize,
    codebooks: usize,
    codebook_size: usize,
) -> Result<Vec<f32>, EngineError> {
    model
        .encode_text(ids)
        .map_err(|_| run_failed(LABEL, "text encoder run"))?;
    model
        .first_step()
        .map_err(|_| run_failed(LABEL, "prefix step run"))?;
    // Which codes each codebook has used so far, one flag per code.
    let mut seen = vec![false; codebooks * codebook_size];
    let mut frames = Vec::new();
    let mut random = SeededDraws::new();

    for number in 1..=limit {
        let code_draws = (0..codebooks).map(|_| random.next()).collect::<Vec<_>>();
        let ctrl_draw = random.next();
        let refuse_end = number <= REFUSED_END_FRAMES;
        let frame = model
            .decode_frame(refuse_end, &seen, ctrl_draw, &code_draws)
            .map_err(|_| run_failed(LABEL, "frame decode run"))?;
        check_frame_codes(&frame.codes, codebooks, codebook_size)?;
        for (book, &code) in seen.chunks_mut(codebook_size).zip(&frame.codes) {
            if let Some(flag) = usize::try_from(code).ok().and_then(|at| book.get_mut(at)) {
                *flag = true;
            }
        }
        frames.push(frame.codes);
        if frame.is_end && !refuse_end {
            let audio = model
                .decode_audio(&frames)
                .map_err(|_| run_failed(LABEL, "codec run"))?;
            return mix_to_mono(&audio);
        }
        // The frame just pushed feeds the next one; none follows the last.
        if let Some(codes) = frames.last().filter(|_| number < limit) {
            model
                .next_step(number, codes)
                .map_err(|_| run_failed(LABEL, "prefix step run"))?;
        }
    }
    Err(rule_error("no end marker within the frame limit"))
}

/// xorshift64* with a fixed seed; each synthesis call starts it again.
#[derive(Debug)]
pub(crate) struct SeededDraws(u64);

impl SeededDraws {
    pub(crate) fn new() -> Self {
        Self(0x9E37_79B9_7F4A_7C15)
    }

    pub(crate) fn next(&mut self) -> f32 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        let value = self.0.wrapping_mul(0x2545_F491_4F6C_DD1D);
        ((value >> 40) as f32) / (1u64 << 24) as f32
    }
}

pub(crate) fn check_frame_codes(
    codes: &[i64],
    codebooks: usize,
    codebook_size: usize,
) -> Result<(), EngineError> {
    if codes.len() != codebooks {
        return Err(rule_error("a frame has a wrong number of codes"));
    }
    let inside = |&code: &i64| usize::try_from(code).is_ok_and(|code| code < codebook_size);
    if !codes.iter().all(inside) {
        return Err(rule_error("a code is outside the codebook"));
    }
    Ok(())
}

/// The mean of the two planar codec channels, up to the length the codec
/// reports.
pub(crate) fn mix_to_mono(audio: &CodecAudio) -> Result<Vec<f32>, EngineError> {
    let wrong_shape = || rule_error("the audio has an unexpected shape");
    let [1, 2, total] = audio.shape[..] else {
        return Err(wrong_shape());
    };
    let total = usize::try_from(total).map_err(|_| wrong_shape())?;
    let length = usize::try_from(audio.length).map_err(|_| wrong_shape())?;
    if total.checked_mul(2) != Some(audio.samples.len()) || length == 0 || length > total {
        return Err(wrong_shape());
    }
    let (left, right) = audio.samples.split_at(total);
    left.iter()
        .zip(right)
        .take(length)
        .map(|(left, right)| {
            // A channel value that is not finite makes the mean not finite.
            let sample = (left + right) / 2.0;
            sample
                .is_finite()
                .then_some(sample)
                .ok_or_else(|| rule_error("a sample is not finite"))
        })
        .collect()
}

/// A fixed error of this adapter: the label and what is wrong, never input data.
fn rule_error(what: &str) -> EngineError {
    EngineError::Backend(format!("{LABEL}: {what}"))
}

pub(crate) fn external_weight_name(graph: &[u8]) -> Result<String, EngineError> {
    // Protobuf field 1 (length 8), the name "location", then field 2.
    const MARKER: &[u8] = b"\x0A\x08location\x12";
    let mut names: Vec<&[u8]> = Vec::new();
    let mut cursor = 0;
    while cursor < graph.len() {
        let Some(relative) = graph[cursor..]
            .windows(MARKER.len())
            .position(|window| window == MARKER)
        else {
            break;
        };
        let at = cursor + relative + MARKER.len();
        let (length, value_start) = read_varint(graph, at).ok_or_else(weight_name_error)?;
        let length = usize::try_from(length).map_err(|_| weight_name_error())?;
        let value_end = value_start
            .checked_add(length)
            .ok_or_else(weight_name_error)?;
        let value = graph
            .get(value_start..value_end)
            .ok_or_else(weight_name_error)?;
        names.push(value);
        cursor = value_end;
    }
    let Some(first) = names.first().copied() else {
        return Err(weight_name_error());
    };
    if names.iter().any(|name| *name != first)
        || first.is_empty()
        // A 255-byte name is the largest single-component name on common filesystems.
        || first.len() > 255
        || first == b"."
        || first == b".."
        || !first
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-.".contains(byte))
    {
        return Err(weight_name_error());
    }
    String::from_utf8(first.to_vec()).map_err(|_| weight_name_error())
}

fn read_varint(bytes: &[u8], mut at: usize) -> Option<(u64, usize)> {
    let mut value = 0_u64;
    for shift in (0..70).step_by(7) {
        let byte = *bytes.get(at)?;
        at = at.checked_add(1)?;
        if shift == 63 && byte > 1 {
            return None;
        }
        value |= u64::from(byte & 0x7F).checked_shl(shift)?;
        if byte & 0x80 == 0 {
            return Some((value, at));
        }
    }
    None
}

fn weight_name_error() -> EngineError {
    rule_error("decode_full.onnx names no plain weight file")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    const CONFIG: &str = r#"{"num_codebooks":16,"codebook_size":1024,"d_model":768,"n_heads":12,"n_layers":9,"n_voice_queries":10,"sample_rate":48000}"#;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum FailingStep {
        Encode,
        First,
        DecodeFrame,
        Next,
        Codec,
    }

    #[derive(Default)]
    struct Script {
        fail_at: Option<FailingStep>,
        returns: Vec<Frame>,
        frame_calls: Vec<(bool, Vec<bool>, f32, Vec<f32>)>,
        encoded: Vec<Vec<i64>>,
        first_calls: usize,
        next_calls: Vec<(usize, Vec<i64>)>,
        decoded_frames: Vec<Vec<Vec<i64>>>,
        codec_calls: usize,
        codec_audio: Option<CodecAudio>,
    }

    impl Script {
        fn with_frames(returns: Vec<Frame>) -> Self {
            Self {
                returns,
                ..Self::default()
            }
        }

        fn marker_frame(codes: Vec<i64>) -> Frame {
            Frame {
                codes,
                is_end: true,
            }
        }

        fn continuing_frame(codes: Vec<i64>) -> Frame {
            Frame {
                codes,
                is_end: false,
            }
        }
    }

    impl VoiceModel for Script {
        fn encode_text(&mut self, ids: &[i64]) -> Result<(), StepFailed> {
            self.encoded.push(ids.to_vec());
            if self.fail_at == Some(FailingStep::Encode) {
                return Err(StepFailed);
            }
            Ok(())
        }

        fn first_step(&mut self) -> Result<(), StepFailed> {
            self.first_calls += 1;
            if self.fail_at == Some(FailingStep::First) {
                return Err(StepFailed);
            }
            Ok(())
        }

        fn decode_frame(
            &mut self,
            refuse_end: bool,
            seen: &[bool],
            ctrl_draw: f32,
            code_draws: &[f32],
        ) -> Result<Frame, StepFailed> {
            self.frame_calls
                .push((refuse_end, seen.to_vec(), ctrl_draw, code_draws.to_vec()));
            if self.fail_at == Some(FailingStep::DecodeFrame) {
                return Err(StepFailed);
            }
            let frame = self.frame_calls.len() - 1;
            Ok(self
                .returns
                .get(frame)
                .cloned()
                .unwrap_or_else(|| Self::continuing_frame(vec![0])))
        }

        fn next_step(&mut self, index: usize, codes: &[i64]) -> Result<(), StepFailed> {
            self.next_calls.push((index, codes.to_vec()));
            if self.fail_at == Some(FailingStep::Next) {
                return Err(StepFailed);
            }
            Ok(())
        }

        fn decode_audio(&mut self, frames: &[Vec<i64>]) -> Result<CodecAudio, StepFailed> {
            self.codec_calls += 1;
            self.decoded_frames.push(frames.to_vec());
            if self.fail_at == Some(FailingStep::Codec) {
                return Err(StepFailed);
            }
            Ok(self.codec_audio.clone().unwrap_or_else(|| CodecAudio {
                shape: vec![1, 2, frames.len() as i64],
                samples: vec![0.0; frames.len() * 2],
                length: frames.len() as i64,
            }))
        }
    }

    fn frames(count: usize, end_at: Option<usize>) -> Vec<Frame> {
        (1..=count)
            .map(|index| {
                let codes = vec![index as i64, 0];
                if end_at == Some(index) {
                    Script::marker_frame(codes)
                } else {
                    Script::continuing_frame(codes)
                }
            })
            .collect()
    }

    fn message(result: Result<Vec<f32>, EngineError>) -> String {
        match result {
            Err(EngineError::Backend(text)) => text,
            Err(other) => other.to_string(),
            Ok(_) => "unexpected success".to_string(),
        }
    }

    fn backend_message(error: EngineError) -> String {
        match error {
            EngineError::Backend(text) => text,
            other => other.to_string(),
        }
    }

    #[test]
    fn voice_sizes_come_from_the_config() {
        let sizes = voice_sizes(CONFIG).expect("valid config sizes");
        assert_eq!(sizes.num_codebooks, 16);
        assert_eq!(sizes.codebook_size, 1024);
        assert_eq!(sizes.d_model, 768);
        assert_eq!(sizes.n_heads, 12);
        assert_eq!(sizes.n_layers, 9);
        assert_eq!(sizes.n_voice_queries, 10);
        assert_eq!(sizes.sample_rate, 48_000);
    }

    #[test]
    fn a_missing_or_zero_size_names_the_key() {
        for key in [
            "num_codebooks",
            "codebook_size",
            "d_model",
            "n_heads",
            "n_layers",
            "n_voice_queries",
            "sample_rate",
        ] {
            let missing_key = format!("\"{key}\":");
            let missing = CONFIG.replace(missing_key.as_str(), "\"missing\":");
            let missing_error = voice_sizes(&missing).unwrap_err().to_string();
            assert!(missing_error.contains(key), "{missing_error}");

            let current_value = format!("\"{key}\":{}", config_value(key));
            let zero_value = format!("\"{key}\":0");
            let zero = CONFIG.replace(current_value.as_str(), zero_value.as_str());
            let zero_error = voice_sizes(&zero).unwrap_err().to_string();
            assert!(zero_error.contains(key), "{zero_error}");
        }
        let indivisible = CONFIG.replace("\"d_model\":768", "\"d_model\":769");
        let error = voice_sizes(&indivisible).unwrap_err().to_string();
        assert!(error.contains("d_model"), "{error}");
    }

    fn config_value(key: &str) -> usize {
        match key {
            "num_codebooks" => 16,
            "codebook_size" => 1024,
            "d_model" => 768,
            "n_heads" => 12,
            "n_layers" => 9,
            "n_voice_queries" => 10,
            "sample_rate" => 48_000,
            _ => 0,
        }
    }

    #[test]
    fn another_sample_rate_is_refused() {
        let changed = CONFIG.replace("\"sample_rate\":48000", "\"sample_rate\":24000");
        let error = voice_sizes(&changed).unwrap_err().to_string();
        assert!(error.contains("sample_rate"), "{error}");
    }

    #[test]
    fn table_products_at_the_limit_are_accepted() {
        let table = CONFIG
            .replace("\"num_codebooks\":16", "\"num_codebooks\":64")
            .replace("\"codebook_size\":1024", "\"codebook_size\":65536")
            .replace("\"d_model\":768", "\"d_model\":64")
            .replace("\"n_heads\":12", "\"n_heads\":1");
        assert!(voice_sizes(&table).is_ok());

        let preset = CONFIG
            .replace("\"n_voice_queries\":10", "\"n_voice_queries\":65536")
            .replace("\"d_model\":768", "\"d_model\":64")
            .replace("\"n_heads\":12", "\"n_heads\":1");
        assert!(voice_sizes(&preset).is_ok());

        let frame_table = CONFIG
            .replace("\"num_codebooks\":16", "\"num_codebooks\":64")
            .replace("\"codebook_size\":1024", "\"codebook_size\":64")
            .replace("\"n_voice_queries\":10", "\"n_voice_queries\":65535")
            .replace("\"d_model\":768", "\"d_model\":64")
            .replace("\"n_heads\":12", "\"n_heads\":1");
        assert!(voice_sizes(&frame_table).is_ok());
    }

    #[test]
    fn oversized_tables_are_refused() {
        let oversized_table = CONFIG
            .replace("\"num_codebooks\":16", "\"num_codebooks\":65")
            .replace("\"codebook_size\":1024", "\"codebook_size\":65536");
        assert!(voice_sizes(&oversized_table).is_err());
        let oversized_preset = CONFIG
            .replace("\"n_voice_queries\":10", "\"n_voice_queries\":65536")
            .replace("\"d_model\":768", "\"d_model\":96");
        assert!(voice_sizes(&oversized_preset).is_err());
        let oversized_frame_table = CONFIG
            .replace("\"num_codebooks\":16", "\"num_codebooks\":65536")
            .replace("\"codebook_size\":1024", "\"codebook_size\":64")
            .replace("\"d_model\":768", "\"d_model\":64")
            .replace("\"n_heads\":12", "\"n_heads\":1")
            .replace("\"n_voice_queries\":10", "\"n_voice_queries\":65536");
        assert!(voice_sizes(&oversized_frame_table).is_err());
    }

    #[test]
    fn a_failed_token_encode_is_a_fixed_error() {
        let mut run_calls = 0;
        let result = run_request(
            Language::En,
            "hello",
            |_| Err(StepFailed),
            |_| {
                run_calls += 1;
                Ok(vec![0.0])
            },
        );
        assert_eq!(
            result,
            Err(EngineError::Backend(
                "voice model: token encode failed".into()
            ))
        );
        assert_eq!(run_calls, 0);
    }

    #[test]
    fn another_language_is_refused_before_a_run() {
        for text in ["", "private-marker sentence"] {
            let mut encode_calls = 0;
            let mut run_calls = 0;
            let result = run_request(
                Language::Vi,
                text,
                |_| {
                    encode_calls += 1;
                    Ok(vec![7])
                },
                |_| {
                    run_calls += 1;
                    Ok(vec![0.0])
                },
            );
            assert_eq!(
                result,
                Err(EngineError::Backend(
                    "voice model: only English is supported".into()
                ))
            );
            assert_eq!(encode_calls, 0);
            assert_eq!(run_calls, 0);
        }
    }

    #[test]
    fn text_without_letter_or_digit_gives_nothing_without_a_run() {
        let long_punctuation = "! ".repeat(600);
        for text in ["", "  ", "?!", long_punctuation.as_str()] {
            let mut encode_calls = 0;
            let mut run_calls = 0;
            let result: Result<Option<Vec<f32>>, EngineError> = run_request(
                Language::En,
                text,
                |_| {
                    encode_calls += 1;
                    Ok(vec![7; 600])
                },
                |_| {
                    run_calls += 1;
                    Ok(vec![0.0])
                },
            );
            assert_eq!(result, Ok(None));
            assert_eq!(encode_calls, 0);
            assert_eq!(run_calls, 0);
        }

        let mut run_calls = 0;
        let result = run_request(
            Language::En,
            "42",
            |_| Ok(vec![42]),
            |_| {
                run_calls += 1;
                Ok(vec![0.0])
            },
        );
        assert_eq!(result, Ok(Some(vec![0.0])));
        assert_eq!(run_calls, 1);
    }

    #[test]
    fn text_is_composed_trimmed_and_collapsed() {
        assert_eq!(
            prepare_text("  Cafe\u{301} \n\t au   lait  ").unwrap(),
            Some("Caf\u{e9} au lait".into())
        );
    }

    #[test]
    fn ids_are_wrapped_with_start_and_end() {
        assert_eq!(wrap_ids(&[7, 8]).unwrap(), vec![1, 7, 8, 2]);
    }

    #[test]
    fn text_of_512_ids_passes_and_513_is_refused() {
        assert_eq!(wrap_ids(&vec![7; 512]).unwrap().len(), 514);
        let error = wrap_ids(&vec![7; 513]).unwrap_err();
        assert_eq!(backend_message(error), "voice model: the input is too long");

        let mut run_calls = 0;
        let result = run_request(
            Language::En,
            "word",
            |_| Ok(vec![7; 513]),
            |_| {
                run_calls += 1;
                Ok(vec![0.0])
            },
        );
        assert_eq!(
            result,
            Err(EngineError::Backend(
                "voice model: the input is too long".into()
            ))
        );
        assert_eq!(run_calls, 0);
    }

    #[test]
    fn frame_limit_ignores_the_start_and_end_ids() {
        assert_eq!(frame_limit_for(&[START_ID, 7, END_ID]), 62);
    }

    #[test]
    fn frame_limit_is_62_1490_and_1500() {
        assert_eq!(frame_limit_for(&[START_ID, 7, END_ID]), 62);
        assert_eq!(frame_limit_for(&[START_ID; 122]), 1490);
        assert_eq!(frame_limit_for(&[START_ID; 123]), 1500);
    }

    #[test]
    fn end_marker_is_refused_on_frames_1_to_4() {
        let mut every_frame_marks_end = frames(5, None);
        for frame in &mut every_frame_marks_end {
            frame.is_end = true;
        }
        let mut model = Script::with_frames(every_frame_marks_end);
        assert!(generate_audio(&mut model, &[1, 7, 2], 9, 2, 8).is_ok());
        assert_eq!(model.frame_calls.len(), 5);
        assert_eq!(
            model
                .frame_calls
                .iter()
                .map(|call| call.0)
                .collect::<Vec<_>>(),
            vec![true, true, true, true, false]
        );
        assert_eq!(
            model.decoded_frames,
            vec![vec![
                vec![1, 0],
                vec![2, 0],
                vec![3, 0],
                vec![4, 0],
                vec![5, 0]
            ]]
        );
        assert_eq!(model.next_calls.len(), 4);
        assert_eq!(model.next_calls[0], (1, vec![1, 0]));
        assert_eq!(model.next_calls[1], (2, vec![2, 0]));
        assert_eq!(model.next_calls[2], (3, vec![3, 0]));
        assert_eq!(model.next_calls[3], (4, vec![4, 0]));
    }

    #[test]
    fn a_marker_on_the_last_allowed_frame_is_accepted() {
        let mut model = Script::with_frames(frames(9, Some(9)));
        assert!(generate_audio(&mut model, &[1, 7, 2], 9, 2, 16).is_ok());
        assert_eq!(model.frame_calls.len(), 9);
        assert_eq!(model.next_calls.len(), 8);
        assert_eq!(model.decoded_frames[0].len(), 9);
    }

    #[test]
    fn no_end_marker_within_the_limit_is_an_error() {
        let mut model = Script::with_frames(frames(4, None));
        assert_eq!(
            message(generate_audio(&mut model, &[1, 7, 2], 4, 2, 16)),
            "voice model: no end marker within the frame limit"
        );
        assert_eq!(model.frame_calls.len(), 4);
        assert_eq!(model.next_calls.len(), 3);
        assert_eq!(model.codec_calls, 0);
    }

    #[test]
    fn a_failed_step_names_itself_and_returns_no_samples() {
        let steps = [
            (FailingStep::Encode, "voice model: text encoder run failed"),
            (FailingStep::First, "voice model: prefix step run failed"),
            (
                FailingStep::DecodeFrame,
                "voice model: frame decode run failed",
            ),
            (FailingStep::Next, "voice model: prefix step run failed"),
            (FailingStep::Codec, "voice model: codec run failed"),
        ];
        for (step, expected) in steps {
            let mut model = Script {
                fail_at: Some(step),
                returns: frames(5, Some(5)),
                ..Script::default()
            };
            assert_eq!(
                message(generate_audio(&mut model, &[1, 7, 2], 5, 2, 16)),
                expected
            );
            match step {
                FailingStep::Encode => assert_eq!(model.encoded, vec![vec![1, 7, 2]]),
                FailingStep::First => assert_eq!(model.first_calls, 1),
                FailingStep::DecodeFrame => assert_eq!(model.frame_calls.len(), 1),
                FailingStep::Next => assert_eq!(model.next_calls.len(), 1),
                FailingStep::Codec => assert_eq!(model.codec_calls, 1),
            }
        }
    }

    #[test]
    fn each_call_gets_the_same_draws_in_range() {
        let run_once = || {
            let mut model = Script::with_frames(frames(3, Some(3)));
            let _ = generate_audio(&mut model, &[1, 7, 2], 3, 2, 16);
            model
        };
        let first = run_once();
        let second = run_once();
        let draws = |model: &Script| {
            model
                .frame_calls
                .iter()
                .map(|call| (call.2, call.3.clone()))
                .collect::<Vec<_>>()
        };
        let first_draws = draws(&first);
        let second_draws = draws(&second);
        assert_eq!(first_draws, second_draws);
        let all_draws: Vec<f32> = first_draws
            .iter()
            .flat_map(|(control, codes)| std::iter::once(*control).chain(codes.iter().copied()))
            .collect();
        assert!(all_draws.iter().all(|draw| (0.0..1.0).contains(draw)));
        assert!(all_draws.windows(2).any(|pair| pair[0] != pair[1]));
    }

    #[test]
    fn used_codes_are_marked_per_codebook() {
        let mut model = Script::with_frames(frames(3, Some(3)));
        let _ = generate_audio(&mut model, &[1, 7, 2], 3, 2, 16);
        let empty = vec![false; 32];
        let mut after_first = empty.clone();
        after_first[1] = true;
        after_first[16] = true;
        let mut after_second = after_first.clone();
        after_second[2] = true;
        assert_eq!(model.frame_calls[0].1, empty);
        assert_eq!(model.frame_calls[1].1, after_first);
        assert_eq!(model.frame_calls[2].1, after_second);
    }

    #[test]
    fn wrong_code_count_is_refused() {
        let mut model = Script::with_frames(vec![Script::marker_frame(vec![1])]);
        assert_eq!(
            message(generate_audio(&mut model, &[1, 7, 2], 1, 2, 8)),
            "voice model: a frame has a wrong number of codes"
        );
        assert!(model.next_calls.is_empty());
        assert_eq!(model.codec_calls, 0);
    }

    #[test]
    fn last_code_in_the_codebook_is_accepted() {
        assert_eq!(check_frame_codes(&[15, 15], 2, 16), Ok(()));
        assert!(check_frame_codes(&[15, 16], 2, 16).is_err());
    }

    #[test]
    fn code_outside_the_codebook_is_refused() {
        for bad in [-1, 8] {
            let mut model = Script::with_frames(vec![Script::marker_frame(vec![bad, 0])]);
            assert_eq!(
                message(generate_audio(&mut model, &[1, 7, 2], 1, 2, 8)),
                "voice model: a code is outside the codebook"
            );
            assert!(model.next_calls.is_empty());
            assert_eq!(model.codec_calls, 0);
        }
    }

    fn audio(shape: Vec<i64>, samples: Vec<f32>, length: i64) -> CodecAudio {
        CodecAudio {
            shape,
            samples,
            length,
        }
    }

    #[test]
    fn wrong_codec_shape_is_refused() {
        let cases = [
            audio(vec![2, 3], vec![0.0; 6], 3),
            audio(vec![2, 2, 3], vec![0.0; 12], 3),
            audio(vec![1, 1, 3], vec![0.0; 3], 3),
            audio(vec![1, 2, 3], vec![0.0; 5], 3),
            audio(vec![1, 2, 3], vec![0.0; 6], 0),
            audio(vec![1, 2, 3], vec![0.0; 6], 4),
            audio(vec![1, 2, 3], vec![0.0; 6], -1),
        ];
        for value in cases {
            assert_eq!(
                backend_message(mix_to_mono(&value).unwrap_err()),
                "voice model: the audio has an unexpected shape"
            );
        }
    }

    #[test]
    fn a_sample_that_is_not_finite_is_refused() {
        for bad in [f32::NAN, f32::INFINITY] {
            for samples in [vec![bad, 1.0, 2.0, 3.0], vec![1.0, 2.0, bad, 3.0]] {
                let value = audio(vec![1, 2, 2], samples, 2);
                assert_eq!(
                    backend_message(mix_to_mono(&value).unwrap_err()),
                    "voice model: a sample is not finite"
                );
            }
        }
    }

    #[test]
    fn channels_are_averaged_up_to_the_reported_length() {
        let value = audio(vec![1, 2, 3], vec![1.0, 3.0, 5.0, 5.0, 7.0, 9.0], 2);
        assert_eq!(mix_to_mono(&value).unwrap(), vec![3.0, 5.0]);
    }

    fn graph_entry(name: &[u8]) -> Vec<u8> {
        let mut graph = vec![0x0A, 0x08];
        graph.extend_from_slice(b"location");
        graph.push(0x12);
        let mut length = name.len();
        while length >= 0x80 {
            graph.push((length as u8) | 0x80);
            length >>= 7;
        }
        graph.push(length as u8);
        graph.extend_from_slice(name);
        graph
    }

    #[test]
    fn codec_weight_name_must_be_a_plain_file_name() {
        let name = b"decode_shared.data";
        assert_eq!(
            external_weight_name(&graph_entry(name)).unwrap(),
            "decode_shared.data"
        );
        let long = vec![b'a'; 128];
        let long_entry = graph_entry(&long);
        assert_eq!(
            external_weight_name(&long_entry).unwrap(),
            String::from_utf8(long).unwrap()
        );
        let mut repeated = graph_entry(name);
        repeated.extend_from_slice(&graph_entry(name));
        assert_eq!(
            external_weight_name(&repeated).unwrap(),
            "decode_shared.data"
        );

        assert_eq!(
            backend_message(external_weight_name(&[]).unwrap_err()),
            "voice model: decode_full.onnx names no plain weight file"
        );
        for invalid in [
            b"a/b".as_slice(),
            b"a\\b",
            b"..",
            b".",
            b"",
            b"a b",
            "é".as_bytes(),
        ] {
            let error = external_weight_name(&graph_entry(invalid)).unwrap_err();
            assert_eq!(
                backend_message(error),
                "voice model: decode_full.onnx names no plain weight file"
            );
        }
        let mut truncated = vec![0x0A, 0x08];
        truncated.extend_from_slice(b"location");
        truncated.extend_from_slice(&[0x12, 0x05, b'a']);
        assert_eq!(
            backend_message(external_weight_name(&truncated).unwrap_err()),
            "voice model: decode_full.onnx names no plain weight file"
        );
        let mut different = graph_entry(b"first.data");
        different.extend_from_slice(&graph_entry(b"second.data"));
        assert_eq!(
            backend_message(external_weight_name(&different).unwrap_err()),
            "voice model: decode_full.onnx names no plain weight file"
        );
        let max_name = vec![b'a'; 255];
        assert_eq!(
            external_weight_name(&graph_entry(&max_name)).unwrap().len(),
            255
        );
        let oversized = graph_entry(&vec![b'a'; 256]);
        assert_eq!(
            backend_message(external_weight_name(&oversized).unwrap_err()),
            "voice model: decode_full.onnx names no plain weight file"
        );
    }

    #[test]
    fn errors_hold_no_text_and_no_folder() {
        let marker_text = "private-marker";
        let marker_folder = "/private/marker-folder";
        let long_text = format!("{marker_text} {}", "x ".repeat(512));
        let mut no_marker = Script::with_frames(frames(1, None));
        let mut wrong_codes = Script::with_frames(vec![Script::marker_frame(vec![0])]);
        let mut invalid_code = Script::with_frames(vec![Script::marker_frame(vec![-1, 0])]);
        let mut bad_shape = Script {
            returns: frames(5, Some(5)),
            ..Script::default()
        };
        bad_shape.codec_audio = Some(audio(vec![1, 1, 5], vec![0.0; 5], 5));
        let mut errors = vec![
            run_request::<Vec<f32>>(Language::Vi, marker_text, |_| Ok(vec![]), |_| Ok(vec![]))
                .unwrap_err(),
            run_request::<Vec<f32>>(
                Language::En,
                &long_text,
                |_| Ok(vec![0; 513]),
                |_| Ok(vec![]),
            )
            .unwrap_err(),
            generate_audio(&mut no_marker, &[1, 7, 2], 1, 2, 16).unwrap_err(),
            generate_audio(&mut wrong_codes, &[1, 7, 2], 1, 2, 16).unwrap_err(),
            generate_audio(&mut invalid_code, &[1, 7, 2], 1, 2, 16).unwrap_err(),
            generate_audio(&mut bad_shape, &[1, 7, 2], 5, 2, 16).unwrap_err(),
            mix_to_mono(&audio(vec![1, 2, 1], vec![f32::NAN, 0.0], 1)).unwrap_err(),
            external_weight_name(&[]).unwrap_err(),
            external_weight_name(&graph_entry(marker_folder.as_bytes())).unwrap_err(),
        ];
        for step in [
            FailingStep::Encode,
            FailingStep::First,
            FailingStep::DecodeFrame,
            FailingStep::Next,
            FailingStep::Codec,
        ] {
            let mut model = Script {
                fail_at: Some(step),
                returns: frames(5, Some(5)),
                ..Script::default()
            };
            errors.push(generate_audio(&mut model, &[1, 7, 2], 5, 2, 16).unwrap_err());
        }

        let expected = [
            "voice model: only English is supported",
            "voice model: the input is too long",
            "voice model: no end marker within the frame limit",
            "voice model: a frame has a wrong number of codes",
            "voice model: a code is outside the codebook",
            "voice model: the audio has an unexpected shape",
            "voice model: a sample is not finite",
            "voice model: decode_full.onnx names no plain weight file",
            "voice model: decode_full.onnx names no plain weight file",
            "voice model: text encoder run failed",
            "voice model: prefix step run failed",
            "voice model: frame decode run failed",
            "voice model: prefix step run failed",
            "voice model: codec run failed",
        ];
        assert_eq!(errors.len(), expected.len());
        for (error, expected_text) in errors.into_iter().zip(expected) {
            let rendered = backend_message(error);
            assert_eq!(rendered, expected_text);
            assert!(!rendered.contains(marker_text));
            assert!(!rendered.contains(marker_folder));
        }
    }
}
