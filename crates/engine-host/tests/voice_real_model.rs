//! Real-model coverage for the local voice adapter.

// Test code: unwrap and expect report a broken fixture.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use engine_host::{EngineError, EngineRegistry, OnnxSynthesizer, Synthesizer};
use meeting_core::policy::PrivacyPolicy;
use meeting_core::protocol::Language;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use voice_support::{row, IDS};

mod voice_support;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const FILES: [&str; 8] = [
    "config.json",
    "tokenizer.json",
    "voices/preset.bin",
    "text_encoder.onnx",
    "prefix_step.onnx",
    "local_frame_decode.onnx",
    "codec/decode_full.onnx",
    "codec/decode_shared.data",
];
const SKIP: &str = "SKIP real-model test: INTERLO_MODELS_DIR is not set";
const KEPT_BYTES_LIMIT: isize = 4096;

thread_local! {
    static LIVE_BYTES: Cell<isize> = const { Cell::new(0) };
}

struct ThreadBytes;

fn count(change: isize) {
    let _ = LIVE_BYTES.try_with(|live| live.set(live.get() + change));
}

// A global allocator is the only way to see what stays on the heap. Every call
// goes to the system allocator unchanged and the counter is thread local. The
// test `long_text_is_refused_and_keeps_no_word` covers it.
#[allow(unsafe_code)]
unsafe impl GlobalAlloc for ThreadBytes {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size() as isize);
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count(layout.size() as isize);
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        count(-(layout.size() as isize));
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count(size as isize - layout.size() as isize);
        unsafe { System.realloc(ptr, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: ThreadBytes = ThreadBytes;
static ONLY_ONE: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    ONLY_ONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn model_dir() -> Result<Option<PathBuf>, String> {
    let Some(base) = std::env::var_os("INTERLO_MODELS_DIR") else {
        println!("{SKIP}");
        return Ok(None);
    };
    let dir = PathBuf::from(base).join("M1-35/voice");
    for name in FILES {
        if !dir.join(name).is_file() {
            return Err(format!("missing voice model file: {name}"));
        }
    }
    Ok(Some(dir))
}

fn peak(samples: &[f32]) -> f32 {
    samples
        .iter()
        .fold(0.0_f32, |max, value| max.max(value.abs()))
}

fn live_bytes() -> isize {
    LIVE_BYTES.with(Cell::get)
}

#[derive(Debug, PartialEq, Eq)]
struct EntrySnapshot {
    relative_path: PathBuf,
    length: u64,
    change_seconds: i64,
    change_nanoseconds: i64,
    link_target: Option<(PathBuf, u64, i64, i64)>,
}

fn metadata_snapshot(metadata: &std::fs::Metadata) -> (u64, i64, i64) {
    (metadata.len(), metadata.ctime(), metadata.ctime_nsec())
}

fn listing(root: &Path) -> std::io::Result<Vec<EntrySnapshot>> {
    fn visit(root: &Path, current: &Path, entries: &mut Vec<EntrySnapshot>) -> std::io::Result<()> {
        for item in std::fs::read_dir(current)? {
            let item = item?;
            let path = item.path();
            let metadata = std::fs::symlink_metadata(&path)?;
            let own = metadata_snapshot(&metadata);
            let link_target = if metadata.file_type().is_symlink() {
                let destination = std::fs::read_link(&path)?;
                let target = if destination.is_absolute() {
                    destination
                } else {
                    path.parent().unwrap_or(root).join(destination)
                };
                let target_metadata = metadata_snapshot(&std::fs::metadata(&path)?);
                Some((
                    target,
                    target_metadata.0,
                    target_metadata.1,
                    target_metadata.2,
                ))
            } else {
                None
            };
            entries.push(EntrySnapshot {
                relative_path: path
                    .strip_prefix(root)
                    .expect("visited path is under the snapshot root")
                    .to_path_buf(),
                length: own.0,
                change_seconds: own.1,
                change_nanoseconds: own.2,
                link_target,
            });
            if metadata.is_dir() {
                visit(root, &path, entries)?;
            }
        }
        Ok(())
    }

    let mut entries = Vec::new();
    let root_metadata = std::fs::symlink_metadata(root)?;
    let root_snapshot = metadata_snapshot(&root_metadata);
    entries.push(EntrySnapshot {
        relative_path: PathBuf::new(),
        length: root_snapshot.0,
        change_seconds: root_snapshot.1,
        change_nanoseconds: root_snapshot.2,
        link_target: None,
    });
    visit(root, root, &mut entries)?;
    entries.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    Ok(entries)
}

#[test]
fn ten_english_sentences_return_audio() -> TestResult {
    let Some(dir) = model_dir()? else {
        return Ok(());
    };
    let _guard = lock();
    let mut engine = OnnxSynthesizer::open(&dir)?;
    for id in IDS {
        let audio = engine.synthesize(&row(id)?, Language::En)?;
        assert!(
            (24_000..=960_000).contains(&audio.len()),
            "{id}: {}",
            audio.len()
        );
        assert!(audio.iter().all(|sample| sample.is_finite()), "{id}");
        assert!(peak(&audio) > 0.01, "{id}");
    }
    Ok(())
}

#[test]
fn real_engine_reports_48000() -> TestResult {
    let Some(dir) = model_dir()? else {
        return Ok(());
    };
    let _guard = lock();
    assert_eq!(OnnxSynthesizer::open(&dir)?.sample_rate(), 48_000);
    Ok(())
}

#[test]
fn real_engine_refuses_vietnamese_and_gives_nothing_for_empty_text() -> TestResult {
    let Some(dir) = model_dir()? else {
        return Ok(());
    };
    let _guard = lock();
    let mut engine = OnnxSynthesizer::open(&dir)?;
    let expected = Err(EngineError::Backend(
        "voice model: only English is supported".into(),
    ));
    assert_eq!(engine.synthesize("", Language::Vi), expected);
    assert_eq!(engine.synthesize("Xin chao", Language::Vi), expected);
    assert!(engine.synthesize("", Language::En)?.is_empty());
    assert!(engine
        .synthesize("! ".repeat(600).as_str(), Language::En)?
        .is_empty());
    assert!(engine.synthesize("?!", Language::En)?.is_empty());
    Ok(())
}

fn alphabetic_suffix(mut value: usize) -> String {
    let mut letters = ['a'; 4];
    for letter in letters.iter_mut().rev() {
        *letter = char::from(b'a' + (value % 26) as u8);
        value /= 26;
    }
    letters.iter().collect()
}

fn distinct_words() -> String {
    (0..600)
        .map(|index| format!("voiceword{}", alphabetic_suffix(index)))
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn long_text_is_refused_and_keeps_no_word() -> TestResult {
    let Some(dir) = model_dir()? else {
        return Ok(());
    };
    let _guard = lock();
    let mut engine = OnnxSynthesizer::open(&dir)?;
    let before = live_bytes();
    {
        let text = distinct_words();
        assert!(text.split_whitespace().all(|word| word.len() >= 8));
        assert!(text.len() > 4096);
        let error = engine.synthesize(&text, Language::En).unwrap_err();
        assert_eq!(
            error.to_string(),
            "engine failed: voice model: the input is too long"
        );
        assert!(!error.to_string().contains("voiceword"));
        drop(error);
        drop(text);
    }
    let after = live_bytes();
    assert!(
        after - before <= KEPT_BYTES_LIMIT,
        "{} bytes stay after the call",
        after - before
    );
    Ok(())
}

#[test]
fn pack_with_listed_names_only_loads_and_stays_unchanged() -> TestResult {
    let Some(dir) = model_dir()? else {
        return Ok(());
    };
    let _guard = lock();
    let temp = std::env::temp_dir().join(format!(
        "voice-adapter-fixture-links-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(temp.join("voices"))?;
    std::fs::create_dir_all(temp.join("codec"))?;
    for name in FILES {
        let target = temp.join(name);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::os::unix::fs::symlink(dir.join(name), target)?;
    }
    let before = listing(&temp)?;
    let mut engine = OnnxSynthesizer::open(&temp)?;
    assert!(!engine.synthesize(&row("en_001")?, Language::En)?.is_empty());
    let after = listing(&temp)?;
    assert_eq!(before, after);
    std::fs::remove_dir_all(temp)?;
    Ok(())
}

#[test]
fn registry_hands_out_the_local_voice() -> TestResult {
    let Some(dir) = model_dir()? else {
        return Ok(());
    };
    let _guard = lock();
    let mut registry = EngineRegistry::new();
    let policy = PrivacyPolicy::default();
    registry.set_synthesizer(Box::new(OnnxSynthesizer::open(&dir)?), &policy)?;
    assert!(!registry
        .get_synthesizer(&policy)?
        .synthesize(&row("en_001")?, Language::En)?
        .is_empty());
    Ok(())
}
