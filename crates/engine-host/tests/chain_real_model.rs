//! The whole speech chain with the real models and a synthetic speech file.
//!
//! The models and the audio stay outside git. `INTERLO_MODELS_DIR` names the
//! folder that holds `M1-35/vad/vad.onnx`, `M1-35/asr/`, `M1-35/translation/`,
//! `SL-03/voice/` (the voice pack with the pinned voice) and
//! `M1-36/vi_001.wav`. When the variable is not set, each test prints one SKIP
//! line and passes. When it is set and a file is missing, the test fails and
//! names the file. No test writes into the folder or writes sound to a file.

// Test code: the sink of this file and one test use `unwrap`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use engine_host::live_chain::{
    Caption, ChainEnd, ChainSink, Clock, Engines, FrameSource, Latency, LiveChain, MonotonicClock,
    Translation, TranslationOutcome,
};
use engine_host::{
    Engine, EngineError, OnnxRecognizer, OnnxSynthesizer, OnnxTranslator, OnnxVad, Synthesizer,
    Vad, FRAME_SAMPLES,
};
use meeting_core::policy::{PrivacyPolicy, Provider};
use meeting_core::protocol::Language;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant};
use tokenizers::normalizers::NFC;
use tokenizers::{NormalizedString, Normalizer};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const SKIP_LINE: &str = "SKIP real-model test: INTERLO_MODELS_DIR is not set";
const LEAD_IN_SAMPLES: usize = 8_000;
const TAIL_SAMPLES: usize = 16_000;
/// Words that must match for a pass: 13 of the 15 words of the sentence.
const PASS_WORDS: usize = 13;
/// The longest the chain may take for the sentence in a debug build.
const WAIT: Duration = Duration::from_secs(180);
const VOICE_DIR: &str = "SL-03/voice";
const VOICE_FILES: [&str; 8] = [
    "config.json",
    "tokenizer.json",
    "voices/preset.bin",
    "text_encoder.onnx",
    "prefix_step.onnx",
    "local_frame_decode.onnx",
    "codec/decode_full.onnx",
    "codec/decode_shared.data",
];
/// Bounds of the spoken length for each word of the English sentence.
const MIN_MS_PER_WORD: u64 = 150;
const MAX_MS_PER_WORD: u64 = 1_000;
/// The level is measured in parts of this length.
const WINDOW_MS: u64 = 100;
/// A part with a root mean square above this value is audible.
const AUDIBLE_RMS: f32 = 0.01;
/// The tests that load the whole chain run one at a time: two sets of models
/// need twice the memory.
static ONE_CHAIN: Mutex<()> = Mutex::new(());

fn one_chain() -> MutexGuard<'static, ()> {
    ONE_CHAIN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The models folder from the variable value, or the skip line.
fn resolve(value: Option<&str>) -> Result<PathBuf, &'static str> {
    value.map(PathBuf::from).ok_or(SKIP_LINE)
}

/// A file under the models folder; a missing file is an error that names it.
fn require(dir: &Path, relative: &str) -> Result<PathBuf, String> {
    let path = dir.join(relative);
    if path.is_file() {
        Ok(path)
    } else {
        Err(format!("missing file for the real-model test: {relative}"))
    }
}

/// The models folder, or `None` after printing the skip line.
fn models_dir() -> Option<PathBuf> {
    let value = std::env::var("INTERLO_MODELS_DIR").ok();
    match resolve(value.as_deref()) {
        Ok(dir) => Some(dir),
        Err(line) => {
            println!("{line}");
            None
        }
    }
}

/// Mono 32-bit float WAV at 16 kHz to samples. Anything else is an error.
fn read_wav(path: &Path) -> Result<Vec<f32>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read wav: {e}"))?;
    let word = |at: usize| -> Result<u32, String> {
        let part = bytes.get(at..at + 4).ok_or("wav is cut short")?;
        Ok(u32::from_le_bytes([part[0], part[1], part[2], part[3]]))
    };
    let half = |at: usize| -> Result<u16, String> {
        let part = bytes.get(at..at + 2).ok_or("wav is cut short")?;
        Ok(u16::from_le_bytes([part[0], part[1]]))
    };
    if bytes.get(0..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
        return Err("not a RIFF WAVE file".into());
    }
    let mut at = 12;
    let mut format_ok = false;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = word(at + 4)? as usize;
        let body = at + 8;
        if id == b"fmt " {
            format_ok = half(body)? == 3
                && half(body + 2)? == 1
                && word(body + 4)? == 16_000
                && half(body + 14)? == 32;
        } else if id == b"data" {
            if !format_ok {
                return Err("wav must be mono 32-bit float at 16 kHz".into());
            }
            let data = bytes
                .get(body..body + size)
                .ok_or("wav data is cut short")?;
            return Ok(data
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| f32::from_le_bytes(*c))
                .collect());
        }
        at = body + size + (size & 1);
    }
    Err("wav has no data chunk".into())
}

/// The sentence of row `vi_001` of the reading list, read at run time.
fn sentence() -> Result<String, String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/m0/reading-list.md");
    let text = std::fs::read_to_string(&path).map_err(|e| format!("read reading list: {e}"))?;
    for line in text.lines() {
        let cells: Vec<&str> = line.split('|').map(str::trim).collect();
        if cells.len() >= 4 && cells[1] == "vi_001" {
            return Ok(cells[3].to_string());
        }
    }
    Err("row vi_001 not found in the reading list".into())
}

/// Lower-cased, composed words of a text; every character that is not a
/// letter, a digit or white space is removed.
fn words(text: &str) -> Vec<String> {
    let mut normalized = NormalizedString::from(text.to_lowercase());
    if NFC.normalize(&mut normalized).is_err() {
        return Vec::new();
    }
    let cleaned: String = normalized
        .get()
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect();
    cleaned.split_whitespace().map(str::to_string).collect()
}

/// Expected words that the recognized text holds. A recognized word is used
/// once.
fn words_correct(expected: &str, got: &str) -> usize {
    let mut left = words(got);
    let mut correct = 0;
    for word in words(expected) {
        if let Some(at) = left.iter().position(|w| *w == word) {
            left.swap_remove(at);
            correct += 1;
        }
    }
    correct
}

/// Hands out the stream, then reports through `drained` how often the reader
/// came back after the last sample.
struct Stream {
    samples: Vec<f32>,
    at: usize,
    drained: Arc<AtomicU32>,
}

impl FrameSource for Stream {
    fn read(&mut self, out: &mut [f32]) -> usize {
        let count = out.len().min(self.samples.len() - self.at);
        out[..count].copy_from_slice(&self.samples[self.at..self.at + count]);
        self.at += count;
        if count == 0 {
            self.drained.fetch_add(1, Ordering::SeqCst);
        }
        count
    }

    fn failed(&self) -> bool {
        false
    }
}

/// The translation test needs no voice, so every sentence stays silent.
struct NoVoice(Provider);

impl Engine for NoVoice {
    fn provider(&self) -> &Provider {
        &self.0
    }
}

impl Synthesizer for NoVoice {
    fn sample_rate(&self) -> u32 {
        48_000
    }

    fn synthesize(&mut self, _: &str, _: Language) -> Result<Vec<f32>, EngineError> {
        Err(EngineError::NotImplemented)
    }
}

/// One voice result as the sink receives it.
struct Speech {
    line_id: u64,
    /// From the end of speech to the arrival at the sink.
    ready_ms: u64,
    samples: Vec<f32>,
}

#[derive(Default)]
struct Heard {
    captions: Vec<Caption>,
    translations: Vec<Translation>,
    latencies: Vec<Latency>,
    failures: usize,
    translation_stops: usize,
    speeches: Vec<Speech>,
    speech_failures: Vec<u64>,
    voice_stops: usize,
    ends: Vec<ChainEnd>,
}

impl Heard {
    /// A translation has arrived and each English line has its voice answer.
    fn is_complete(&self) -> bool {
        let english = self
            .translations
            .iter()
            .filter(|t| matches!(t.outcome, TranslationOutcome::Done { .. }))
            .count();
        !self.translations.is_empty() && self.speeches.len() + self.speech_failures.len() >= english
    }
}

/// Stands for the output. It shares the clock of its chain.
#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Heard>>, Arc<MonotonicClock>);

impl ChainSink for Sink {
    fn caption(&mut self, caption: Caption) {
        self.0.lock().unwrap().captions.push(caption);
    }

    fn latency(&mut self, latency: Latency) {
        self.0.lock().unwrap().latencies.push(latency);
    }

    fn translation(&mut self, translation: Translation) {
        self.0.lock().unwrap().translations.push(translation);
    }

    fn translation_stopped(&mut self) {
        self.0.lock().unwrap().translation_stops += 1;
    }

    fn recognition_failed(&mut self) {
        self.0.lock().unwrap().failures += 1;
    }

    fn speech(&mut self, line_id: u64, ended_ms: u64, samples: Vec<f32>) {
        let ready_ms = self.1.now_ms().saturating_sub(ended_ms);
        self.0.lock().unwrap().speeches.push(Speech {
            line_id,
            ready_ms,
            samples,
        });
    }

    fn speech_failed(&mut self, line_id: u64) {
        self.0.lock().unwrap().speech_failures.push(line_id);
    }

    fn voice_stopped(&mut self) {
        self.0.lock().unwrap().voice_stops += 1;
    }

    fn ended(&mut self, end: ChainEnd) {
        self.0.lock().unwrap().ends.push(end);
    }
}

#[test]
fn real_model_tests_skip_with_a_message_when_the_folder_is_not_set() {
    assert_eq!(resolve(None), Err(SKIP_LINE));
    assert_eq!(resolve(Some("/models")), Ok(PathBuf::from("/models")));
}

#[test]
fn real_model_test_fails_when_a_file_is_missing() {
    let error = require(Path::new("/nonexistent-models-folder"), "M1-36/vi_001.wav");
    assert_eq!(
        error,
        Err("missing file for the real-model test: M1-36/vi_001.wav".to_string())
    );
}

/// Runs the test sentence through the real detector, recognizer and translator
/// with `voice`, until each English line has its voice answer. Then it stops.
fn run_sentence(
    dir: &Path,
    voice: Box<dyn Synthesizer>,
) -> Result<Sink, Box<dyn std::error::Error>> {
    let detector = require(dir, "M1-35/vad/vad.onnx")?;
    for name in [
        "encoder.onnx",
        "decoder.onnx",
        "tokenizer.json",
        "config.json",
    ] {
        require(dir, &format!("M1-35/asr/{name}"))?;
    }
    for name in [
        "encoder.onnx",
        "decoder.onnx",
        "tokenizer.json",
        "config.json",
    ] {
        require(dir, &format!("M1-35/translation/{name}"))?;
    }
    let speech = read_wav(&require(dir, "M1-36/vi_001.wav")?)?;
    let mut samples = vec![0.0_f32; LEAD_IN_SAMPLES];
    samples.extend_from_slice(&speech);
    samples.extend(std::iter::repeat_n(0.0_f32, TAIL_SAMPLES));

    let engines = Engines::new(
        Box::new(OnnxVad::open(&detector)?),
        Box::new(OnnxRecognizer::open(&dir.join("M1-35/asr"))?),
        Box::new(OnnxTranslator::open(&dir.join("M1-35/translation"))?),
        voice,
        Arc::new(RwLock::new(PrivacyPolicy::local_only())),
    )?;
    let drained = Arc::new(AtomicU32::new(0));
    let sink = Sink::default();
    let clock = Arc::clone(&sink.1);
    let chain = LiveChain::start(
        Box::new(Stream {
            samples,
            at: 0,
            drained: Arc::clone(&drained),
        }),
        Arc::new(engines),
        clock,
        Box::new(sink.clone()),
    )?;
    let started = Instant::now();
    while drained.load(Ordering::SeqCst) < 2
        || chain.pending_spans() > 0
        || !sink.0.lock().unwrap().is_complete()
    {
        assert!(started.elapsed() < WAIT, "the chain did not finish");
        std::thread::sleep(Duration::from_millis(20));
    }
    chain.stop();
    Ok(sink)
}

/// Checks for one caption with the words of the sentence and one English line
/// for it. Gives the line number and the English text.
fn check_text(heard: &Heard) -> Result<(u64, &str), Box<dyn std::error::Error>> {
    assert_eq!((heard.failures, heard.ends.as_slice()), (0, &[][..]));
    for caption in &heard.captions {
        println!("caption delay: {} ms", caption.delay_ms);
    }
    let text = heard
        .captions
        .iter()
        .map(|c| c.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let expected = sentence()?;
    let correct = words_correct(&expected, &text);
    println!("words correct: {correct} of {}", words(&expected).len());
    assert_eq!(words(&expected).len(), 15);
    assert!(correct >= PASS_WORDS, "{correct} words correct");
    assert_eq!(heard.captions.len(), 1, "expected one caption line");
    assert_eq!(heard.translations.len(), 1, "expected one translation line");
    let caption = &heard.captions[0];
    let translation = &heard.translations[0];
    assert_eq!(translation.line_id, caption.line_id);
    assert_eq!(translation.source_delay_ms, caption.delay_ms);
    let (text, delay_ms) = match &translation.outcome {
        TranslationOutcome::Done { text, delay_ms } => (text, delay_ms),
        _ => return Err("translation did not complete".into()),
    };
    assert!(!text.trim().is_empty(), "translation text is empty");
    assert!(*delay_ms >= caption.delay_ms);
    println!("translation delay: {delay_ms} ms");
    Ok((caption.line_id, text))
}

#[test]
fn real_chain_translates_the_test_sentence() -> TestResult {
    let Some(dir) = models_dir() else {
        return Ok(());
    };
    let _one = one_chain();
    let sink = run_sentence(&dir, Box::new(NoVoice(Provider::local("no-voice"))))?;

    let heard = sink.0.lock().unwrap();
    check_text(&heard)?;
    let latency = heard.latencies.last().expect("latency report");
    let target = latency.target.expect("target latency report");
    println!(
        "target latency p50/p95: {}/{} ms",
        target.p50_ms, target.p95_ms
    );
    Ok(())
}

/// The number of parts of the sound, and how many of them are audible.
fn audible_parts(samples: &[f32], part: usize) -> (usize, usize) {
    let audible = samples
        .chunks(part)
        .filter(|chunk| {
            let squares: f32 = chunk.iter().map(|s| s * s).sum();
            (squares / chunk.len() as f32).sqrt() > AUDIBLE_RMS
        })
        .count();
    (samples.chunks(part).len(), audible)
}

#[test]
fn real_chain_speaks_the_test_sentence() -> TestResult {
    let Some(dir) = models_dir() else {
        return Ok(());
    };
    for name in VOICE_FILES {
        require(&dir, &format!("{VOICE_DIR}/{name}"))?;
    }
    let _one = one_chain();
    let voice = OnnxSynthesizer::open(&dir.join(VOICE_DIR))?;
    let rate = u64::from(voice.sample_rate());
    let sink = run_sentence(&dir, Box::new(voice))?;

    let heard = sink.0.lock().unwrap();
    let (line_id, english) = check_text(&heard)?;
    assert_eq!(
        (
            heard.translation_stops,
            heard.voice_stops,
            heard.speech_failures.as_slice()
        ),
        (0, 0, &[][..]),
        "translation stops, voice stops, lines not spoken"
    );
    assert_eq!(heard.speeches.len(), 1, "expected one voice result");
    let speech = &heard.speeches[0];
    assert_eq!(speech.line_id, line_id, "the voice is for another line");
    assert!(!speech.samples.is_empty(), "the voice is empty");
    assert!(speech.samples.iter().all(|s| s.is_finite()));

    let english_words = english.split_whitespace().count() as u64;
    let length_ms = speech.samples.len() as u64 * 1_000 / rate;
    let peak = speech
        .samples
        .iter()
        .fold(0.0_f32, |max, s| max.max(s.abs()));
    let (parts, audible) = audible_parts(&speech.samples, (rate * WINDOW_MS / 1_000) as usize);
    println!(
        "voice ready: {} ms after the end of speech",
        speech.ready_ms
    );
    println!(
        "voice audio: {} samples at {rate} Hz, {length_ms} ms for {english_words} English words",
        speech.samples.len()
    );
    println!("voice level: peak {peak:.3}, {audible} of {parts} parts audible");
    let plausible = english_words * MIN_MS_PER_WORD..=english_words * MAX_MS_PER_WORD;
    assert!(
        plausible.contains(&length_ms),
        "{length_ms} ms of voice for {english_words} words"
    );
    assert!(
        audible * 3 >= parts,
        "the voice is silent: {audible} of {parts} parts audible"
    );
    Ok(())
}

/// Frames of the padded stream that end inside the speech.
const MID_SPEECH_FRAMES: usize = 80;

fn answers(vad: &mut dyn Vad, samples: &[f32]) -> Result<Vec<bool>, EngineError> {
    samples
        .as_chunks::<FRAME_SAMPLES>()
        .0
        .iter()
        .map(|frame| vad.is_speech(frame))
        .collect()
}

/// The chain resets the detector through the `Vad` trait, at the start of each
/// session.
#[test]
fn reset_through_the_trait_gives_the_answers_of_a_fresh_detector() -> TestResult {
    let Some(dir) = models_dir() else {
        return Ok(());
    };
    let model = require(&dir, "M1-35/vad/vad.onnx")?;
    let speech = read_wav(&require(&dir, "M1-36/vi_001.wav")?)?;
    let mut samples = vec![0.0_f32; LEAD_IN_SAMPLES];
    samples.extend_from_slice(&speech);
    let head = &samples[..MID_SPEECH_FRAMES * FRAME_SAMPLES];
    let tail = &samples[LEAD_IN_SAMPLES..];

    let mut leftovers = 0;
    for threshold in [0.01_f32, 0.5, 0.99] {
        let open = || OnnxVad::open(&model).and_then(|vad| vad.with_threshold(threshold));
        let fresh = answers(&mut open()?, tail)?;
        let mut used = open()?;
        answers(&mut used, head)?;
        leftovers += usize::from(answers(&mut used, tail)? != fresh);

        let mut reset = open()?;
        answers(&mut reset, head)?;
        let engine: &mut dyn Vad = &mut reset;
        engine.reset();
        assert_eq!(answers(engine, tail)?, fresh, "threshold {threshold}");
    }
    // Without a reset the answers differ somewhere, so the check above can fail.
    assert!(leftovers > 0, "the state of the detector had no effect");
    Ok(())
}
