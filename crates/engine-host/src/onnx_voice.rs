//! English text to mono speech with an in-process model.
//!
//! The adapter reads `config.json`, `tokenizer.json`, `voices/preset.bin` and
//! five model files. It checks text, shapes and frame rules but does not check a
//! checksum; the caller supplies verified files. The adapter opens no network
//! connection, stores no audio and writes no files. Filter the `ort` and
//! `tokenizers` log targets because their runtime messages may include paths or
//! text. It allocates and blocks, so it runs on a worker thread, never in an
//! audio callback.

use crate::error::EngineError;
use crate::onnx_seq2seq::{parse_tokenizer, read_text_file, CONFIG_FILE, TOKENIZER_FILE};
use crate::onnx_vad::file_name;
use crate::onnx_voice_graphs::{load, VoiceGraphs, VoiceRun, MODEL_FILES, VOICE_PRESET_FILE};
use crate::traits::{Engine, Synthesizer};
use crate::voice_rules::{
    frame_limit_for, generate_audio, run_request, voice_sizes, StepFailed, VoiceSizes,
    SAMPLE_RATE_HZ,
};
use meeting_core::policy::Provider;
use meeting_core::protocol::Language;
use std::path::Path;
use tokenizers::Tokenizer;

/// Local voice synthesis engine.
pub struct OnnxSynthesizer {
    provider: Provider,
    tokenizer: Tokenizer,
    sizes: VoiceSizes,
    preset: Vec<f32>,
    graphs: VoiceGraphs,
}

impl std::fmt::Debug for OnnxSynthesizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OnnxSynthesizer").finish_non_exhaustive()
    }
}

impl OnnxSynthesizer {
    /// Load the model files from `dir`. The call blocks, so use a worker thread.
    pub fn open(dir: &Path) -> Result<Self, EngineError> {
        let config = read_text_file(&dir.join(CONFIG_FILE))?;
        let sizes = voice_sizes(&config)?;
        let tokenizer_text = read_text_file(&dir.join(TOKENIZER_FILE))?;
        // Avoid retaining words across calls; this adapter does not need a reusable
        // cache and should not keep caller text after synthesis returns.
        let tokenizer = without_word_cache(parse_tokenizer(&tokenizer_text)?);
        let preset = read_preset(&dir.join(VOICE_PRESET_FILE), sizes)?;
        for relative in MODEL_FILES {
            let path = dir.join(relative);
            if !path.is_file() {
                return Err(EngineError::Backend(format!(
                    "voice model file is missing: {}",
                    file_name(&path)
                )));
            }
        }
        let graphs = load(dir)?;
        Ok(Self {
            provider: Provider::local("onnx-voice"),
            tokenizer,
            sizes,
            preset,
            graphs,
        })
    }
}

fn without_word_cache(mut tokenizer: Tokenizer) -> Tokenizer {
    let mut model = tokenizer.get_model().clone();
    model.resize_cache(0);
    tokenizer.with_model(model);
    tokenizer
}

fn read_preset(path: &Path, sizes: VoiceSizes) -> Result<Vec<f32>, EngineError> {
    let name = file_name(path);
    let wrong_size = || EngineError::Backend("preset.bin has a wrong size".to_string());
    let expected_values = sizes
        .n_voice_queries
        .checked_mul(sizes.d_model)
        .ok_or_else(wrong_size)?;
    let expected_bytes = expected_values.checked_mul(4).ok_or_else(wrong_size)?;
    let metadata = std::fs::metadata(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            EngineError::Backend(format!("voice model file is missing: {name}"))
        } else {
            EngineError::Backend(format!("cannot read {name}"))
        }
    })?;
    if !metadata.is_file() || usize::try_from(metadata.len()).ok() != Some(expected_bytes) {
        return Err(wrong_size());
    }
    let bytes =
        std::fs::read(path).map_err(|_| EngineError::Backend(format!("cannot read {name}")))?;
    if bytes.len() != expected_bytes {
        return Err(wrong_size());
    }
    // The length check above leaves no rest after the groups of four bytes.
    let values: Vec<f32> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|raw| f32::from_le_bytes(*raw))
        .collect();
    if !values.iter().all(|value| value.is_finite()) {
        return Err(EngineError::Backend(
            "preset.bin holds a value that is not finite".to_string(),
        ));
    }
    Ok(values)
}

impl Engine for OnnxSynthesizer {
    fn provider(&self) -> &Provider {
        &self.provider
    }
}

impl Synthesizer for OnnxSynthesizer {
    fn sample_rate(&self) -> u32 {
        SAMPLE_RATE_HZ
    }

    fn synthesize(&mut self, text: &str, language: Language) -> Result<Vec<f32>, EngineError> {
        let tokenizer = &self.tokenizer;
        let sizes = self.sizes;
        let preset = &self.preset;
        let graphs = &mut self.graphs;
        run_request(
            language,
            text,
            |cleaned| {
                tokenizer
                    .encode(cleaned, false)
                    .map(|encoding| encoding.get_ids().iter().map(|&id| i64::from(id)).collect())
                    .map_err(|_| StepFailed)
            },
            |ids| {
                // The limit follows the text ids, without the start and end ids.
                let limit = frame_limit_for(&ids);
                generate_audio(
                    &mut VoiceRun::new(graphs, sizes, preset),
                    &ids,
                    limit,
                    sizes.num_codebooks,
                    sizes.codebook_size,
                )
            },
        )
        .map(Option::unwrap_or_default)
    }
}

#[cfg(test)]
mod tests {
    use super::OnnxSynthesizer;

    fn assert_send<T: Send>() {}

    #[test]
    fn onnx_synthesizer_is_send() {
        assert_send::<OnnxSynthesizer>();
    }
}
