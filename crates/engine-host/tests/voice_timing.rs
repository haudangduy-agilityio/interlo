//! Opt-in timing run for the ten reading-list sentences.

// Test code: unwrap and expect report a broken fixture.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use engine_host::{OnnxSynthesizer, Synthesizer};
use meeting_core::protocol::Language;
use std::path::Path;
use std::time::Instant;
use tokenizers::normalizers::NFC;
use tokenizers::{NormalizedString, Normalizer, Tokenizer};
use voice_support::{row, IDS};

mod voice_support;

type TestResult = Result<(), Box<dyn std::error::Error>>;
const SAMPLES_PER_FRAME: usize = 3_840; // 80 ms at 48 kHz.
const RUNS_PER_SENTENCE: usize = 3;
// This repeats the adapter cleanup because that helper is private.
fn clean(text: &str) -> Result<String, Box<dyn std::error::Error>> {
    let mut normalized = NormalizedString::from(text);
    NFC.normalize(&mut normalized).map_err(|e| e.to_string())?;
    Ok(normalized
        .get()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" "))
}

#[test]
fn voice_time_and_frames_per_sentence() -> TestResult {
    let (Some(models), Some(_enabled)) = (
        std::env::var_os("INTERLO_MODELS_DIR"),
        std::env::var_os("INTERLO_VOICE_TIMING"),
    ) else {
        println!("SKIP voice timing: INTERLO_MODELS_DIR and INTERLO_VOICE_TIMING must be set");
        return Ok(());
    };
    let dir = Path::new(&models).join("M1-35/voice");
    let load = Instant::now();
    let mut engine = OnnxSynthesizer::open(&dir)?;
    println!("load_ms={}", load.elapsed().as_millis());
    let tokenizer = Tokenizer::from_file(dir.join("tokenizer.json")).map_err(|e| e.to_string())?;
    let warmup = clean(&row(IDS[0])?)?;
    let warmup_audio = engine.synthesize(&warmup, Language::En)?;
    assert!(!warmup_audio.is_empty());
    let mut largest_ratio = 0.0_f64;
    for id in IDS {
        let text = clean(&row(id)?)?;
        let token_ids = tokenizer
            .encode(text.as_str(), false)
            .map_err(|e| e.to_string())?
            .get_ids()
            .len();
        let mut durations = Vec::new();
        let mut frames = 0;
        let mut seconds = 0.0;
        for _ in 0..RUNS_PER_SENTENCE {
            let start = Instant::now();
            let samples = engine.synthesize(&text, Language::En)?;
            assert!(!samples.is_empty(), "{id} returned no audio");
            durations.push(start.elapsed().as_millis());
            frames = samples.len() / SAMPLES_PER_FRAME;
            seconds = samples.len() as f64 / f64::from(engine.sample_rate());
        }
        durations.sort_unstable();
        let largest = *durations.last().unwrap_or(&0);
        let median = durations[1];
        let ratio = frames as f64 / token_ids.max(1) as f64;
        largest_ratio = largest_ratio.max(ratio);
        println!(
            "{id} | {text} | ids={token_ids} | frames={frames} | seconds={seconds:.3} | median_ms={median} | largest_ms={largest}"
        );
    }
    println!("largest_frames_to_ids_ratio={largest_ratio:.3}");
    Ok(())
}
