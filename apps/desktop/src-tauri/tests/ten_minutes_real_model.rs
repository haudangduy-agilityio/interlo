//! Ten minutes of synthetic speech through the real speech chain, the caption
//! feed, the journal and the screen events (M1-10, AC-02 evidence run).
//!
//! No microphone, no app window, no network. The models and the speech file
//! stay outside git: `INTERLO_MODELS_DIR` names the folder that holds
//! `M1-35/vad/vad.onnx`, `M1-35/asr/`, `M1-35/translation/` and
//! `M1-36/vi_001.wav`. Without the variable the test prints one SKIP line and
//! passes (a SKIP line is not evidence). With the variable and a missing file it
//! fails and names the file.

// Test code: helpers outside `#[test]` functions unwrap and expect.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use engine_host::live_chain::{
    Caption, ChainEnd, ChainSink, Engines, FrameSource, Latency, LiveChain, MonotonicClock,
    Translation,
};
use engine_host::{Engine, EngineError, OnnxRecognizer, OnnxTranslator, OnnxVad, Synthesizer};
use interlo_desktop::events::{
    BannerEvent, CaptionEvent, LatencyEvent, RunState, SessionSink, StatusSink, VoiceEvent,
};
use interlo_desktop::session::feed::{CaptionFeed, StoreLog};
use meeting_core::coordinator::{Applied, SessionView};
use meeting_core::policy::{PrivacyPolicy, Provider};
use meeting_core::protocol::Language;
use store::Store;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const SKIP_LINE: &str = "SKIP real-model test: INTERLO_MODELS_DIR is not set";
/// Ten minutes of audio at 16 kHz.
const TEN_MINUTES_SAMPLES: usize = 600 * 16_000;
const GAP_SAMPLES: usize = 3 * 16_000;
/// The longest the chain may take for ten minutes of audio (starting value).
const WAIT: Duration = Duration::from_secs(30 * 60);

/// The folder of a run's journal. The journal holds transcript text, so the folder
/// goes on every way out of a test, also when an assert fails.
struct RunFolder(PathBuf);

impl RunFolder {
    fn new(name: &str) -> std::io::Result<Self> {
        let path = std::env::temp_dir().join(format!("interlo-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for RunFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn the_run_folder_goes_when_an_assert_fails() {
    let mut left = None;
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let folder = RunFolder::new("failed-run").unwrap();
        std::fs::write(folder.0.join("journal.db"), "text").unwrap();
        left = Some(folder.0.clone());
        panic!("a failed assert");
    }));
    assert!(failed.is_err());
    assert!(!left.unwrap().exists());
}

fn require(dir: &Path, relative: &str) -> Result<PathBuf, String> {
    let path = dir.join(relative);
    if path.is_file() {
        Ok(path)
    } else {
        Err(format!("missing file for the real-model test: {relative}"))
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

/// The ten-minute run needs no voice.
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

/// Stands for the webview: keeps the caption events and the banners.
#[derive(Default)]
struct Screen {
    captions: Mutex<Vec<CaptionEvent>>,
    banners: Mutex<Vec<BannerEvent>>,
}

impl StatusSink for Screen {
    fn emit_status(&self, _: RunState) {}
}

impl SessionSink for Screen {
    fn emit_caption(&self, event: CaptionEvent) {
        self.captions.lock().unwrap().push(event);
    }
    fn emit_latency(&self, _: LatencyEvent) {}
    fn emit_banner(&self, event: BannerEvent) {
        self.banners.lock().unwrap().push(event);
    }
    fn emit_voice(&self, _: VoiceEvent) {}
}

/// The chain's sink of this test: the same two calls as the shell's.
#[derive(Clone)]
struct FeedSink {
    feed: Arc<CaptionFeed>,
    screen: Arc<Screen>,
    heard: Arc<Mutex<Heard>>,
}

#[derive(Default)]
struct Heard {
    captions: usize,
    translations: usize,
    failures: usize,
    ends: Vec<ChainEnd>,
}

impl ChainSink for FeedSink {
    fn caption(&mut self, caption: Caption) {
        self.feed.caption(&caption, self.screen.as_ref());
        self.heard.lock().unwrap().captions += 1;
    }

    fn latency(&mut self, _: Latency) {}

    fn translation(&mut self, translation: Translation) {
        self.feed.translation(&translation, self.screen.as_ref());
        self.heard.lock().unwrap().translations += 1;
    }

    fn translation_stopped(&mut self) {}

    fn recognition_failed(&mut self) {
        self.heard.lock().unwrap().failures += 1;
    }

    fn speech(&mut self, _: u64, _: u64, _: Vec<f32>) {}

    fn speech_failed(&mut self, _: u64) {}

    fn voice_stopped(&mut self) {}

    fn ended(&mut self, end: ChainEnd) {
        self.heard.lock().unwrap().ends.push(end);
    }
}

type Line = (String, String, bool, String, String);

fn lines_of_screen(events: &[CaptionEvent]) -> Vec<Line> {
    let mut order: Vec<&str> = Vec::new();
    for event in events {
        if !order.contains(&event.line_id.as_str()) {
            order.push(&event.line_id);
        }
    }
    order
        .into_iter()
        .map(|id| {
            let last = events.iter().rev().find(|e| e.line_id == id).unwrap();
            (
                format!("{:?}", last.direction),
                last.source.clone(),
                last.is_final,
                last.target.clone(),
                format!("{:?}", last.target_status),
            )
        })
        .collect()
}

#[test]
fn ten_minutes_through_the_real_chain_give_each_line_once() -> TestResult {
    let Ok(value) = std::env::var("INTERLO_MODELS_DIR") else {
        println!("{SKIP_LINE}");
        return Ok(());
    };
    let dir = PathBuf::from(value);
    let detector = require(&dir, "M1-35/vad/vad.onnx")?;
    for pack in ["asr", "translation"] {
        for name in [
            "encoder.onnx",
            "decoder.onnx",
            "tokenizer.json",
            "config.json",
        ] {
            require(&dir, &format!("M1-35/{pack}/{name}"))?;
        }
    }
    let speech = read_wav(&require(&dir, "M1-36/vi_001.wav")?)?;

    // The sentence, three seconds of silence, again, until ten minutes are full.
    let mut samples = vec![0.0_f32; GAP_SAMPLES];
    let mut sentences = 0;
    while samples.len() < TEN_MINUTES_SAMPLES {
        samples.extend_from_slice(&speech);
        samples.extend(std::iter::repeat_n(0.0_f32, GAP_SAMPLES));
        sentences += 1;
    }
    println!("sentences fed: {sentences}");

    // Declared first, so it is removed after the store is closed.
    let folder = RunFolder::new("ten-minutes")?;
    let store = Arc::new(Mutex::new(Store::open(folder.0.join("journal.db"))?));
    let clock = Arc::new(MonotonicClock::default());
    let feed = Arc::new(CaptionFeed::new(
        "meeting-ten-minutes",
        Box::new(StoreLog::new(Some(Arc::clone(&store)))),
        Arc::clone(&clock) as Arc<_>,
    ));
    let screen = Arc::new(Screen::default());
    let heard = Arc::new(Mutex::new(Heard::default()));

    let engines = Engines::new(
        Box::new(OnnxVad::open(&detector)?),
        Box::new(OnnxRecognizer::open(&dir.join("M1-35/asr"))?),
        Box::new(OnnxTranslator::open(&dir.join("M1-35/translation"))?),
        Box::new(NoVoice(Provider::local("no-voice"))),
        Arc::new(RwLock::new(PrivacyPolicy::local_only())),
    )?;
    let drained = Arc::new(AtomicU32::new(0));
    let chain = LiveChain::start(
        Box::new(Stream {
            samples,
            at: 0,
            drained: Arc::clone(&drained),
        }),
        Arc::new(engines),
        clock,
        Box::new(FeedSink {
            feed: Arc::clone(&feed),
            screen: Arc::clone(&screen),
            heard: Arc::clone(&heard),
        }),
    )?;
    let started = Instant::now();
    loop {
        feed.flush_due(screen.as_ref());
        let done = {
            let heard = heard.lock().unwrap();
            drained.load(Ordering::SeqCst) >= 2
                && chain.pending_spans() == 0
                && heard.captions > 0
                && heard.translations >= heard.captions
        };
        if done {
            break;
        }
        assert!(started.elapsed() < WAIT, "the chain did not finish");
        std::thread::sleep(Duration::from_millis(20));
    }
    chain.stop();
    feed.flush(screen.as_ref());
    println!("chain time: {} s", started.elapsed().as_secs());

    let heard = heard.lock().unwrap();
    assert_eq!((heard.failures, heard.ends.as_slice()), (0, &[][..]));
    let chain_captions = heard.captions;
    println!("chain captions: {chain_captions}");
    assert_eq!(chain_captions, sentences, "one line for each sentence fed");

    let events = screen.captions.lock().unwrap();
    let lines = lines_of_screen(&events);
    let ids: BTreeSet<&str> = events.iter().map(|e| e.line_id.as_str()).collect();
    assert_eq!(ids.len(), chain_captions, "each line once on the screen");
    assert_eq!(lines.len(), chain_captions);
    assert!(lines.iter().all(|l| l.2), "every line is final");
    assert!(
        screen.banners.lock().unwrap().is_empty(),
        "no banner: the journal worked"
    );

    let rows = store
        .lock()
        .unwrap()
        .journal()
        .load("meeting-ten-minutes")?;
    let sources = rows
        .iter()
        .filter(|r| r.event_type == "transcript.segment.updated")
        .count();
    assert_eq!(sources, chain_captions, "each line once in the journal");
    assert_eq!(rows.len(), 2 * chain_captions, "one result for each line");

    let mut view = SessionView::replay("meeting-ten-minutes");
    for env in &rows {
        assert_eq!(view.apply(env), Applied::Applied, "event {}", env.event_id);
    }
    let replayed: Vec<Line> = view
        .captions()
        .into_iter()
        .map(|c| {
            let target = c.target_text.clone().unwrap_or_default();
            let status = match (c.translation_status, target.is_empty()) {
                (Some(meeting_core::protocol::TranslationStatus::Failed), _) => "Failed",
                (Some(meeting_core::protocol::TranslationStatus::Final), true) => "None",
                (Some(meeting_core::protocol::TranslationStatus::Final), false) => "Done",
                _ => "Pending",
            };
            (
                "Out".to_string(),
                c.source_text,
                true,
                target,
                status.to_string(),
            )
        })
        .collect();
    assert_eq!(replayed, lines, "replay equals the screen");
    println!(
        "lines: {chain_captions}; journal rows: {}; replay equal",
        rows.len()
    );
    Ok(())
}
