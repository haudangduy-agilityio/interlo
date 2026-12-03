//! Fakes of the tests of the session: model files, the hasher and the computer.

use std::collections::VecDeque;
use std::fs::File;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use audio_io::{
    AudioOutput, DeviceInfo, DeviceKind, DeviceListError, DeviceSnapshot, HeadphoneOpenError,
    ListeningOutput, MicConfig, MicPermission, OutputError, ProbeEnv, Transport,
};
use engine_host::live_chain::{Clock, FrameSource, MonotonicClock};
use engine_host::traits::{Engine, Recognition, Recognizer, Synthesizer, Translator, Vad};
use engine_host::{EngineError, FRAME_SAMPLES};
use meeting_core::policy::Provider;
use meeting_core::protocol::Language;
use model_store::{FileDigest, Hasher, ModelFile, Pack, Sha256Hasher};

use crate::commands::setup::{SetupAnswer, SetupCheck};
use crate::events::{
    BannerEvent, CaptionEvent, LatencyEvent, RunState, SessionSink, StatusSink, VoiceEvent,
    VoiceStatus,
};
use crate::ipc::{
    IpcResult, MeetingHandle, SetupItemId, SetupState, SetupStatus, StartChecks, StartMeetingArgs,
};
use crate::models_dir::ModelFolder;
use crate::session::capture::{Capture, Microphone, OpenFailed};
use crate::session::feed::SharedStore;
use crate::session::machine::{LoadedEngines, Machine};
use crate::session::model_check::ModelCheck;
use crate::session::policy::shared_policy;
use crate::session::voice::PLAYER_THREAD;
use crate::session::{PageId, Session};

/// SHA-256 of the bytes `abc`, the content of every test model file.
const ABC_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

const fn file(rel_path: &'static str) -> ModelFile {
    ModelFile {
        rel_path,
        url: "https://models.example.com/file",
        sha256_hex: ABC_SHA256,
        size_bytes: 3,
    }
}

/// The model table of the tests: the three packs of the real table, with small
/// files.
pub static PACKS: [Pack; 3] = [
    Pack {
        id: "asr",
        files: &[file("a.bin"), file("vad/vad.onnx")],
    },
    Pack {
        id: "translation",
        files: &[file("t.bin")],
    },
    Pack {
        id: "voice",
        files: &[file("v.bin"), file("sub/w.bin")],
    },
];

/// Every file of `PACKS` as `<pack>/<file>`.
pub const FILES: [&str; 5] = [
    "asr/a.bin",
    "asr/vad/vad.onnx",
    "translation/t.bin",
    "voice/v.bin",
    "voice/sub/w.bin",
];

/// A model folder with the files of `PACKS`, removed on drop.
pub struct Folder(PathBuf);

impl Folder {
    pub fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("interlo-session-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for name in FILES {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"abc").unwrap();
        }
        Self(root)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn at(&self, relative: &str) -> PathBuf {
        self.0.join(relative)
    }

    pub fn source(&self) -> ModelFolder {
        ModelFolder::At(self.0.clone())
    }

    /// The owner of the files this test made.
    pub fn uid(&self) -> u32 {
        std::fs::metadata(&self.0).unwrap().uid()
    }

    /// The file number of one file, as the recording hasher reports it.
    pub fn number(&self, relative: &str) -> u64 {
        std::fs::metadata(self.at(relative)).unwrap().ino()
    }

    /// A model check of this folder that has started.
    pub fn check(&self) -> ModelCheck {
        ModelCheck::launch(self.source(), &PACKS, self.uid(), Box::new(Sha256Hasher))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Records the file number of every file that is hashed.
#[derive(Clone, Default)]
pub struct Recording(Arc<Mutex<Vec<u64>>>);

impl Recording {
    pub fn hashed(&self) -> Vec<u64> {
        self.0.lock().unwrap().clone()
    }
}

impl Hasher for Recording {
    fn digest(&self, file: &mut File, cap_bytes: u64) -> io::Result<FileDigest> {
        self.0.lock().unwrap().push(file.metadata()?.ino());
        Sha256Hasher.digest(file, cap_bytes)
    }
}

fn device(name: &str, kind: DeviceKind, input: u32, output: u32, how: Transport) -> DeviceInfo {
    DeviceInfo::new(name, name, kind)
        .with_channels(input, output)
        .with_transport(how)
}

/// A computer with everything a session needs: a built-in default microphone,
/// both virtual devices and headphones as the default output.
pub fn working_devices() -> Vec<DeviceInfo> {
    vec![
        device("Mic", DeviceKind::Microphone, 1, 0, Transport::BuiltIn).with_defaults(true, false),
        device("V2", DeviceKind::VirtualInput2ch, 2, 2, Transport::Virtual),
        device(
            "V16",
            DeviceKind::VirtualOutput16ch,
            16,
            16,
            Transport::Virtual,
        ),
        device("Phones", DeviceKind::Headphones, 0, 2, Transport::BuiltIn)
            .with_defaults(false, true),
    ]
}

/// One probe of the fake computer.
struct Probe<'a> {
    devices: Vec<DeviceInfo>,
    permission: MicPermission,
    probes: &'a AtomicUsize,
    /// Held: the microphone probe stays open.
    open_for: &'a Gate,
}

impl ProbeEnv for Probe<'_> {
    fn read_devices(&mut self) -> Result<DeviceSnapshot, DeviceListError> {
        Ok(DeviceSnapshot {
            devices: self.devices.clone(),
            skipped: 0,
        })
    }

    fn probe_microphone(&mut self, _config: &MicConfig) -> MicPermission {
        self.probes.fetch_add(1, Ordering::SeqCst);
        self.open_for.pass();
        self.permission
    }

    fn tap_available(&mut self) -> bool {
        false
    }
}

/// The longest a test waits before it fails.
pub const WAIT: Duration = Duration::from_secs(5);

/// Wait until `ready` is true.
pub fn until(what: &str, ready: impl Fn() -> bool) {
    let started = Instant::now();
    while !ready() {
        assert!(started.elapsed() < WAIT, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// What happened, in order, across the fake computer and the events.
#[derive(Clone, Default)]
pub struct Journal(Arc<Mutex<Vec<String>>>);

impl Journal {
    pub fn add(&self, entry: impl Into<String>) {
        self.0.lock().unwrap().push(entry.into());
    }

    pub fn all(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

/// Stops the calls that pass it while it is held.
#[derive(Default)]
pub struct Gate {
    state: Mutex<(bool, usize)>,
    changed: Condvar,
}

impl Gate {
    pub fn hold(&self) {
        self.state.lock().unwrap().0 = true;
    }

    pub fn release(&self) {
        self.state.lock().unwrap().0 = false;
        self.changed.notify_all();
    }

    /// Hold the calls from now on and give the arrivals so far: the next one
    /// is held.
    pub fn hold_from_here(&self) -> usize {
        let mut state = self.state.lock().unwrap();
        state.0 = true;
        state.1
    }

    /// Calls that have reached the gate, passed ones included.
    pub fn arrived(&self) -> usize {
        self.state.lock().unwrap().1
    }

    pub fn wait_for_arrival(&self, count: usize) {
        until("a call reaches the gate", || self.arrived() >= count);
    }

    fn pass(&self) {
        let mut state = self.state.lock().unwrap();
        state.1 += 1;
        let (state, waited) = self
            .changed
            .wait_timeout_while(state, WAIT, |state| state.0)
            .unwrap();
        drop(state);
        assert!(!waited.timed_out(), "a gate was never released");
    }

    fn pass_bounded(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        state.1 += 1;
        let (state, waited) = self
            .changed
            .wait_timeout_while(state, WAIT, |state| state.0)
            .unwrap();
        let timed_out = waited.timed_out() && state.0;
        drop(state);
        timed_out
    }
}

/// The end timer of the test phrase. It records each wait and holds it until
/// the test ends it.
#[derive(Default)]
pub struct EndTimer {
    waits: Mutex<Vec<Duration>>,
    ended: Mutex<bool>,
    changed: Condvar,
}

impl EndTimer {
    /// The length of each wait, in order.
    pub fn waits(&self) -> Vec<Duration> {
        self.waits.lock().unwrap().clone()
    }

    /// Every wait returns, now and from now on.
    pub fn end(&self) {
        *self.ended.lock().unwrap() = true;
        self.changed.notify_all();
    }

    /// A wait that the test never ends returns after a while, so no thread
    /// outlives the test binary for long.
    fn wait(&self, length: Duration) {
        self.waits.lock().unwrap().push(length);
        let ended = self.ended.lock().unwrap();
        let _ = self
            .changed
            .wait_timeout_while(ended, Duration::from_secs(30), |ended| !*ended);
    }
}

pub struct ReleaseOnDrop<'a>(pub &'a Gate);

impl Drop for ReleaseOnDrop<'_> {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// How the next load goes wrong. A load without one works.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Load {
    Fail,
    Panic,
    Remote,
    RemoteTranslator,
    /// The voice model cannot be opened.
    VoiceFails,
    RemoteSynthesizer,
}

/// What the voice detector or the recognizer does at its next call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Work,
    /// Hears no speech, or recognizes no words.
    Silent,
    Fail,
    Panic,
}

/// The fake engines and what they received. Shared by every load of one test.
#[derive(Default)]
pub struct EngineControls {
    pub detector: Mutex<Mode>,
    /// `true` for a reset, `false` for a frame, in call order.
    pub detector_calls: Mutex<Vec<bool>>,
    pub recognizer: Mutex<Mode>,
    pub recognizer_gate: Gate,
    pub recognizer_calls: AtomicUsize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranslationScript {
    Reply(String),
    Error,
    Panic,
}

#[derive(Default)]
pub struct TranslatorControls {
    pub script: Mutex<VecDeque<TranslationScript>>,
    pub hold: Gate,
    pub calls: Mutex<Vec<(String, Language, Language)>>,
    pub returned: AtomicBool,
    pub hold_timed_out: AtomicBool,
}

/// Samples of one made sentence when the script names none.
pub const SENTENCE_SAMPLES: usize = 480;

/// What the voice engine does at one call.
#[derive(Debug, Clone, PartialEq)]
pub enum VoiceScript {
    Sound(Vec<f32>),
    Error,
    Panic,
}

#[derive(Default)]
pub struct VoiceControls {
    pub script: Mutex<VecDeque<VoiceScript>>,
    pub hold: Gate,
    /// The text of each call.
    pub calls: Mutex<Vec<String>>,
    /// Calls that have returned or panicked.
    pub returned: AtomicUsize,
}

impl VoiceControls {
    pub fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

struct FakeSynthesizer {
    provider: Provider,
    controls: Arc<VoiceControls>,
}

impl Engine for FakeSynthesizer {
    fn provider(&self) -> &Provider {
        &self.provider
    }
}

impl Synthesizer for FakeSynthesizer {
    fn sample_rate(&self) -> u32 {
        48_000
    }

    fn synthesize(&mut self, text: &str, _: Language) -> Result<Vec<f32>, EngineError> {
        struct Returned(Arc<VoiceControls>);
        impl Drop for Returned {
            fn drop(&mut self) {
                self.0.returned.fetch_add(1, Ordering::SeqCst);
            }
        }
        let _returned = Returned(Arc::clone(&self.controls));
        self.controls.calls.lock().unwrap().push(text.to_string());
        if self.controls.hold.pass_bounded() {
            return Err(EngineError::Backend("voice hold timed out".into()));
        }
        let script = self.controls.script.lock().unwrap().pop_front();
        match script {
            Some(VoiceScript::Sound(samples)) => Ok(samples),
            Some(VoiceScript::Error) => Err(EngineError::Backend("scripted".into())),
            Some(VoiceScript::Panic) => panic!("scripted voice panic"),
            None => Ok(vec![0.25; SENTENCE_SAMPLES]),
        }
    }
}

struct FakeVad {
    provider: Provider,
    controls: Arc<EngineControls>,
}

impl Engine for FakeVad {
    fn provider(&self) -> &Provider {
        &self.provider
    }
}

/// A frame is speech when its first sample is not zero.
impl Vad for FakeVad {
    fn is_speech(&mut self, frame: &[f32]) -> Result<bool, EngineError> {
        self.controls.detector_calls.lock().unwrap().push(false);
        let mode = *self.controls.detector.lock().unwrap();
        match mode {
            Mode::Work => Ok(frame[0] != 0.0),
            Mode::Silent => Ok(false),
            Mode::Fail => Err(EngineError::Backend("scripted".into())),
            Mode::Panic => panic!("scripted detector panic"),
        }
    }

    fn reset(&mut self) {
        self.controls.detector_calls.lock().unwrap().push(true);
    }
}

struct FakeRecognizer {
    provider: Provider,
    controls: Arc<EngineControls>,
}

struct FakeTranslator {
    provider: Provider,
    controls: Arc<TranslatorControls>,
}

impl Engine for FakeTranslator {
    fn provider(&self) -> &Provider {
        &self.provider
    }
}

impl Translator for FakeTranslator {
    fn translate(
        &mut self,
        text: &str,
        from: Language,
        to: Language,
    ) -> Result<String, EngineError> {
        struct Returned(Arc<TranslatorControls>);
        impl Drop for Returned {
            fn drop(&mut self) {
                self.0.returned.store(true, Ordering::SeqCst);
            }
        }
        let _returned = Returned(Arc::clone(&self.controls));
        self.controls
            .calls
            .lock()
            .unwrap()
            .push((text.to_string(), from, to));
        let timed_out = self.controls.hold.pass_bounded();
        if timed_out {
            self.controls.hold_timed_out.store(true, Ordering::SeqCst);
            return Err(EngineError::Backend("translator hold timed out".into()));
        }
        let script = self.controls.script.lock().unwrap().pop_front();
        match script {
            Some(TranslationScript::Reply(text)) => Ok(text),
            Some(TranslationScript::Error) => Err(EngineError::Backend("scripted".into())),
            Some(TranslationScript::Panic) => panic!("scripted translator panic"),
            None => Ok(format!("en {text}")),
        }
    }
}

impl Engine for FakeRecognizer {
    fn provider(&self) -> &Provider {
        &self.provider
    }
}

/// Answers `text <n>` for its n-th call.
impl Recognizer for FakeRecognizer {
    fn recognize(&mut self, _samples: &[f32]) -> Result<Recognition, EngineError> {
        let call = self
            .controls
            .recognizer_calls
            .fetch_add(1, Ordering::SeqCst)
            + 1;
        self.controls.recognizer_gate.pass();
        let mode = *self.controls.recognizer.lock().unwrap();
        match mode {
            Mode::Work => Ok(Recognition {
                text: format!("text {call}"),
                detected: Language::Vi,
            }),
            Mode::Silent => Ok(Recognition {
                text: String::new(),
                detected: Language::Vi,
            }),
            Mode::Fail => Err(EngineError::Backend("scripted".into())),
            Mode::Panic => panic!("scripted recognizer panic"),
        }
    }
}

#[derive(Default)]
struct FeedState {
    waiting: VecDeque<f32>,
    failed: bool,
}

/// The samples of one opened microphone: the test pushes, the chain reads.
#[derive(Clone, Default)]
pub struct Feed(Arc<Mutex<FeedState>>);

impl Feed {
    /// Speech long enough for one span, then the silence that ends it.
    pub fn utterance(&self) {
        let mut state = self.0.lock().unwrap();
        state.waiting.extend([0.5_f32; 10 * FRAME_SAMPLES]);
        state.waiting.extend([0.0_f32; 10 * FRAME_SAMPLES]);
    }

    /// Speech that has not ended yet.
    pub fn speech(&self, frames: usize) {
        let mut state = self.0.lock().unwrap();
        state
            .waiting
            .extend(std::iter::repeat_n(0.5_f32, frames * FRAME_SAMPLES));
    }

    /// Samples that the chain has not read.
    pub fn waiting(&self) -> usize {
        self.0.lock().unwrap().waiting.len()
    }

    pub fn fail(&self) {
        self.0.lock().unwrap().failed = true;
    }
}

impl FrameSource for Feed {
    fn read(&mut self, out: &mut [f32]) -> usize {
        let mut state = self.0.lock().unwrap();
        let count = out.len().min(state.waiting.len());
        for slot in &mut out[..count] {
            *slot = state.waiting.pop_front().unwrap_or_default();
        }
        count
    }

    fn failed(&self) -> bool {
        self.0.lock().unwrap().failed
    }
}

/// What a test runs while a microphone closes.
pub type WhileClosing = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

struct FakeCapture {
    stopped: Arc<AtomicUsize>,
    while_closing: WhileClosing,
    journal: Journal,
}

impl Capture for FakeCapture {
    fn stop(&mut self) {
        let run = self.while_closing.lock().unwrap().take();
        if let Some(run) = run {
            run();
        }
        self.stopped.fetch_add(1, Ordering::SeqCst);
        self.journal.add("capture stopped");
    }
}

#[derive(Default)]
struct Heard {
    written: Vec<f32>,
    taken: usize,
    looks: usize,
    failed: bool,
    closed: bool,
    /// The next reading of the player panics.
    panics: bool,
    /// The most frames the device accepts at one write.
    room: Option<usize>,
}

/// One headphone output that the fake computer opened. Its device takes written
/// frames only when the test says so.
#[derive(Clone, Default)]
pub struct Headphones(Arc<Mutex<Heard>>);

impl Headphones {
    /// A destructor reads it too, so a failed assertion must not abort there.
    fn heard(&self) -> MutexGuard<'_, Heard> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Every sample that was written to the output.
    pub fn written(&self) -> Vec<f32> {
        self.heard().written.clone()
    }

    pub fn closed(&self) -> bool {
        self.heard().closed
    }

    /// The device takes up to `frames` more of the written frames.
    pub fn take(&self, frames: usize) {
        let mut heard = self.heard();
        heard.taken = heard.written.len().min(heard.taken + frames);
    }

    pub fn take_all(&self) {
        self.take(usize::MAX / 2);
    }

    /// The device is lost.
    pub fn fail(&self) {
        self.heard().failed = true;
    }

    /// How often the player has read the output.
    pub fn looks(&self) -> usize {
        self.heard().looks
    }

    /// The output panics when the player next reads it.
    pub fn panic_at_next_look(&self) {
        self.heard().panics = true;
    }

    /// The device takes the rest after the last reading of the player, and the
    /// next reading panics.
    pub fn take_all_and_panic_at_next_look(&self) {
        let mut heard = self.heard();
        heard.taken = heard.written.len();
        heard.panics = true;
    }

    /// The device accepts at most `frames` frames at one write.
    pub fn accept_at_most(&self, frames: usize) {
        self.heard().room = Some(frames);
    }
}

struct FakeOutput {
    heard: Headphones,
    journal: Journal,
    /// Held: closing the output does not end.
    close_gate: Arc<Gate>,
}

impl AudioOutput for FakeOutput {
    fn write_frames(&mut self, frames: &[f32]) -> Result<usize, OutputError> {
        let mut heard = self.heard.heard();
        let count = heard.room.unwrap_or(frames.len()).min(frames.len());
        heard.written.extend_from_slice(&frames[..count]);
        Ok(count)
    }

    fn flush(&mut self) -> Result<(), OutputError> {
        Ok(())
    }
}

impl ListeningOutput for FakeOutput {
    fn sample_rate(&self) -> u32 {
        48_000
    }

    fn frames_taken(&self) -> u64 {
        let mut heard = self.heard.heard();
        if std::mem::take(&mut heard.panics) {
            drop(heard);
            panic!("scripted output panic");
        }
        heard.looks += 1;
        heard.taken as u64
    }

    fn silent_frames(&self) -> u64 {
        0
    }

    fn failed(&self) -> bool {
        self.heard.heard().failed
    }
}

impl Drop for FakeOutput {
    fn drop(&mut self) {
        self.close_gate.pass();
        self.heard.heard().closed = true;
        self.journal.add("headphones closed");
    }
}

/// The fake computer and its controls. It runs the real setup check on fake
/// devices.
pub struct Fake {
    setup: SetupCheck,
    pub devices: Mutex<Vec<DeviceInfo>>,
    pub permission: Mutex<MicPermission>,
    /// How many of the next setup answers say that the microphone check waited.
    pub waits: AtomicUsize,
    pub setup_gate: Gate,
    /// What `meeting_running` answered at each setup check.
    pub asked: Mutex<Vec<bool>>,
    /// How often the setup check opened the microphone.
    pub probes: AtomicUsize,
    /// Held: a microphone probe of the setup check is open and does not end.
    pub probe_gate: Gate,
    /// Held: a probe worker that an earlier check abandoned is still alive.
    pub worker_gate: Gate,
    /// The worker does not end inside any limit.
    pub worker_stuck: AtomicBool,
    /// The limit of each wait for the probe worker.
    pub idle_limits: Mutex<Vec<Duration>>,
    /// What goes wrong at the next loads, in order.
    pub next_loads: Mutex<VecDeque<Load>>,
    pub load_gate: Gate,
    /// The folder of each load.
    pub loads: Mutex<Vec<PathBuf>>,
    /// The folder of each load of the voice alone.
    pub voice_loads: Mutex<Vec<PathBuf>>,
    /// The device list cannot be read.
    pub devices_fail: AtomicBool,
    /// How often the device list was read outside a setup check.
    pub device_reads: AtomicUsize,
    pub engines: Arc<EngineControls>,
    pub translator: Arc<TranslatorControls>,
    pub voice: Arc<VoiceControls>,
    pub open_fails: AtomicBool,
    /// The next setup check panics.
    pub setup_panics: AtomicBool,
    /// The next opening of a microphone panics.
    pub open_panics: AtomicBool,
    pub open_gate: Gate,
    /// Runs inside the next stop of a microphone.
    pub while_closing: WhileClosing,
    /// How each microphone was asked for.
    pub opened: Mutex<Vec<MicConfig>>,
    pub feeds: Mutex<Vec<Feed>>,
    pub stopped: Arc<AtomicUsize>,
    pub headphone_gate: Gate,
    /// Why the headphones cannot be opened.
    pub headphone_error: Mutex<Option<HeadphoneOpenError>>,
    /// The next headphone output is lost from its open on.
    pub next_output_failed: AtomicBool,
    /// The name of each headphone output that was asked for.
    pub asked_headphones: Mutex<Vec<String>>,
    pub outputs: Mutex<Vec<Headphones>>,
    /// Held: a headphone output that is being closed stays open.
    pub close_gate: Arc<Gate>,
    /// The end of each test phrase.
    pub end_timer: Arc<EndTimer>,
    pub journal: Journal,
}

impl Fake {
    pub fn new(journal: Journal) -> Arc<Self> {
        Arc::new(Self {
            setup: SetupCheck::default(),
            devices: Mutex::new(working_devices()),
            permission: Mutex::new(MicPermission::Granted),
            waits: AtomicUsize::new(0),
            setup_gate: Gate::default(),
            asked: Mutex::default(),
            probes: AtomicUsize::new(0),
            probe_gate: Gate::default(),
            worker_gate: Gate::default(),
            worker_stuck: AtomicBool::new(false),
            idle_limits: Mutex::default(),
            next_loads: Mutex::default(),
            load_gate: Gate::default(),
            loads: Mutex::default(),
            voice_loads: Mutex::default(),
            devices_fail: AtomicBool::new(false),
            device_reads: AtomicUsize::new(0),
            engines: Arc::default(),
            translator: Arc::default(),
            voice: Arc::default(),
            open_fails: AtomicBool::new(false),
            setup_panics: AtomicBool::new(false),
            open_panics: AtomicBool::new(false),
            open_gate: Gate::default(),
            while_closing: WhileClosing::default(),
            opened: Mutex::default(),
            feeds: Mutex::default(),
            stopped: Arc::default(),
            headphone_gate: Gate::default(),
            headphone_error: Mutex::default(),
            next_output_failed: AtomicBool::new(false),
            asked_headphones: Mutex::default(),
            outputs: Mutex::default(),
            close_gate: Arc::default(),
            end_timer: Arc::default(),
            journal,
        })
    }

    /// The feed of the n-th opened microphone, from 0.
    pub fn feed(&self, index: usize) -> Feed {
        until("the microphone is opened", || {
            self.feeds.lock().unwrap().len() > index
        });
        self.feeds.lock().unwrap()[index].clone()
    }

    /// The n-th opened headphone output, from 0.
    pub fn headphones(&self, index: usize) -> Headphones {
        until("the headphones are opened", || {
            self.outputs.lock().unwrap().len() > index
        });
        self.outputs.lock().unwrap()[index].clone()
    }

    /// Microphones that were opened and are not stopped.
    pub fn open_captures(&self) -> usize {
        self.feeds.lock().unwrap().len() - self.stopped.load(Ordering::SeqCst)
    }
}

/// The `Machine` of a test.
pub struct FakeMac(pub Arc<Fake>);

impl Machine for FakeMac {
    fn setup(&self, meeting_running: &dyn Fn() -> bool) -> SetupAnswer {
        let fake = &self.0;
        fake.setup_gate.pass();
        if fake.setup_panics.swap(false, Ordering::SeqCst) {
            panic!("scripted setup panic");
        }
        let running = meeting_running();
        fake.asked.lock().unwrap().push(running);
        let waits = fake.waits.load(Ordering::SeqCst) > 0;
        if waits {
            fake.waits.fetch_sub(1, Ordering::SeqCst);
        }
        let mut probe = Probe {
            devices: fake.devices.lock().unwrap().clone(),
            permission: *fake.permission.lock().unwrap(),
            probes: &fake.probes,
            open_for: &fake.probe_gate,
        };
        fake.setup.answer(&mut probe, &|| waits || running)
    }

    fn probe_idle(&self, limit: Duration) -> bool {
        let fake = &self.0;
        fake.idle_limits.lock().unwrap().push(limit);
        fake.worker_gate.pass();
        !fake.worker_stuck.load(Ordering::SeqCst)
    }

    fn engines(&self, folder: &Path) -> Result<LoadedEngines, EngineError> {
        let fake = &self.0;
        fake.journal.add("load start");
        fake.loads.lock().unwrap().push(folder.to_path_buf());
        let plan = fake.next_loads.lock().unwrap().pop_front();
        fake.load_gate.pass();
        fake.journal.add("load end");
        let provider = |name| match plan {
            Some(Load::Remote) => Provider::remote(name),
            _ => Provider::local(name),
        };
        match plan {
            Some(Load::Fail) => Err(EngineError::Backend(format!(
                "cannot read {}",
                folder.display()
            ))),
            Some(Load::Panic) => panic!("scripted loader panic"),
            Some(Load::VoiceFails) => Err(EngineError::Backend("cannot open the voice".into())),
            _ => Ok(LoadedEngines {
                vad: Box::new(FakeVad {
                    provider: provider("fake-vad"),
                    controls: Arc::clone(&fake.engines),
                }),
                recognizer: Box::new(FakeRecognizer {
                    provider: provider("fake-recognizer"),
                    controls: Arc::clone(&fake.engines),
                }),
                translator: Box::new(FakeTranslator {
                    provider: if plan == Some(Load::RemoteTranslator) {
                        Provider::remote("fake-translator")
                    } else {
                        provider("fake-translator")
                    },
                    controls: Arc::clone(&fake.translator),
                }),
                synthesizer: Box::new(FakeSynthesizer {
                    provider: if plan == Some(Load::RemoteSynthesizer) {
                        Provider::remote("fake-synthesizer")
                    } else {
                        provider("fake-synthesizer")
                    },
                    controls: Arc::clone(&fake.voice),
                }),
            }),
        }
    }

    fn voice(&self, folder: &Path) -> Result<Box<dyn Synthesizer>, EngineError> {
        let fake = &self.0;
        fake.journal.add("voice load");
        fake.voice_loads.lock().unwrap().push(folder.to_path_buf());
        let plan = fake.next_loads.lock().unwrap().pop_front();
        fake.load_gate.pass();
        let provider = match plan {
            Some(Load::Fail | Load::VoiceFails) => {
                return Err(EngineError::Backend("cannot open the voice".into()))
            }
            Some(Load::Panic) => panic!("scripted loader panic"),
            Some(Load::Remote | Load::RemoteSynthesizer) => Provider::remote("fake-synthesizer"),
            _ => Provider::local("fake-synthesizer"),
        };
        Ok(Box::new(FakeSynthesizer {
            provider,
            controls: Arc::clone(&fake.voice),
        }))
    }

    fn output_devices(&self) -> Result<Vec<DeviceInfo>, DeviceListError> {
        let fake = &self.0;
        fake.journal.add("read devices");
        fake.device_reads.fetch_add(1, Ordering::SeqCst);
        if fake.devices_fail.load(Ordering::SeqCst) {
            return Err(DeviceListError::ToolFailed);
        }
        Ok(fake.devices.lock().unwrap().clone())
    }

    fn open_microphone(&self, config: MicConfig) -> Result<Microphone, OpenFailed> {
        let fake = &self.0;
        fake.journal.add("open");
        fake.opened.lock().unwrap().push(config);
        fake.open_gate.pass();
        if fake.open_panics.swap(false, Ordering::SeqCst) {
            panic!("scripted open panic");
        }
        if fake.open_fails.load(Ordering::SeqCst) {
            return Err(OpenFailed);
        }
        let feed = Feed::default();
        fake.feeds.lock().unwrap().push(feed.clone());
        Ok(Microphone {
            source: Box::new(feed),
            capture: Box::new(FakeCapture {
                stopped: Arc::clone(&fake.stopped),
                while_closing: Arc::clone(&fake.while_closing),
                journal: fake.journal.clone(),
            }),
        })
    }

    fn open_headphones(&self, name: &str) -> Result<Box<dyn ListeningOutput>, HeadphoneOpenError> {
        let fake = &self.0;
        fake.journal.add("open headphones");
        fake.asked_headphones.lock().unwrap().push(name.to_string());
        fake.headphone_gate.pass();
        if let Some(why) = *fake.headphone_error.lock().unwrap() {
            return Err(why);
        }
        let headphones = Headphones::default();
        if fake.next_output_failed.swap(false, Ordering::SeqCst) {
            headphones.fail();
        }
        fake.outputs.lock().unwrap().push(headphones.clone());
        Ok(Box::new(FakeOutput {
            heard: headphones,
            journal: fake.journal.clone(),
            close_gate: Arc::clone(&fake.close_gate),
        }))
    }
}

/// One event that the session sent to the webview.
#[derive(Debug, Clone, PartialEq)]
pub enum Sent {
    Status(RunState),
    Caption(CaptionEvent),
    Latency(LatencyEvent),
    Banner(BannerEvent),
    Voice(VoiceEvent),
}

/// A report of the player on whose delivery the webview side panics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportPanic {
    Voice(VoiceStatus),
    Latency,
}

/// The events of a test, in order.
#[derive(Clone)]
pub struct Events {
    sent: Arc<Mutex<Vec<Sent>>>,
    journal: Journal,
    panic_at: Arc<Mutex<Option<ReportPanic>>>,
}

impl Events {
    pub fn new(journal: Journal) -> Self {
        Self {
            sent: Arc::default(),
            journal,
            panic_at: Arc::default(),
        }
    }

    /// Panic once, when the player thread next delivers this report.
    pub fn panic_at(&self, report: ReportPanic) {
        *self.panic_at.lock().unwrap() = Some(report);
    }

    fn deliver(&self, report: ReportPanic) {
        if std::thread::current().name() != Some(PLAYER_THREAD) {
            return;
        }
        let due = self
            .panic_at
            .lock()
            .unwrap()
            .take_if(|wanted| *wanted == report)
            .is_some();
        // The lock is free again, so the next report passes.
        assert!(!due, "scripted report panic");
    }

    pub fn all(&self) -> Vec<Sent> {
        self.sent.lock().unwrap().clone()
    }

    pub fn strong_count(&self) -> usize {
        Arc::strong_count(&self.sent)
    }

    pub fn statuses(&self) -> Vec<RunState> {
        self.all()
            .into_iter()
            .filter_map(|sent| match sent {
                Sent::Status(state) => Some(state),
                _ => None,
            })
            .collect()
    }

    pub fn captions(&self) -> Vec<CaptionEvent> {
        self.all()
            .into_iter()
            .filter_map(|sent| match sent {
                Sent::Caption(caption) => Some(caption),
                _ => None,
            })
            .collect()
    }

    pub fn banners(&self) -> Vec<BannerEvent> {
        self.all()
            .into_iter()
            .filter_map(|sent| match sent {
                Sent::Banner(banner) => Some(banner),
                _ => None,
            })
            .collect()
    }

    /// The voice states of one line, in order.
    pub fn voice_of(&self, line_id: &str) -> Vec<(VoiceStatus, Option<u32>)> {
        self.all()
            .into_iter()
            .filter_map(|sent| match sent {
                Sent::Voice(event) if event.line_id == line_id => {
                    Some((event.status, event.delay_ms))
                }
                _ => None,
            })
            .collect()
    }

    fn push(&self, sent: Sent) {
        self.sent.lock().unwrap().push(sent);
    }
}

impl StatusSink for Events {
    fn emit_status(&self, state: RunState) {
        self.journal.add(format!("status {state:?}"));
        self.push(Sent::Status(state));
    }
}

impl SessionSink for Events {
    fn emit_caption(&self, event: CaptionEvent) {
        self.push(Sent::Caption(event));
    }

    fn emit_latency(&self, event: LatencyEvent) {
        self.deliver(ReportPanic::Latency);
        self.push(Sent::Latency(event));
    }

    fn emit_banner(&self, event: BannerEvent) {
        self.push(Sent::Banner(event));
    }

    fn emit_voice(&self, event: VoiceEvent) {
        self.deliver(ReportPanic::Voice(event.status));
        self.push(Sent::Voice(event));
    }
}

/// A clock that moves only when the test moves it.
#[derive(Default)]
pub struct ManualClock(AtomicU64);

impl ManualClock {
    pub fn set(&self, now_ms: u64) {
        self.0.store(now_ms, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// A clock that moves only when the test moves it, and that can hold the player
/// thread at its next reading.
#[derive(Default)]
pub struct PlayerClock {
    pub now: ManualClock,
    pub player: Gate,
    /// The next reading panics.
    pub panic_once: AtomicBool,
    /// The next reading of the player thread panics, once it passed the gate.
    pub player_panics: AtomicBool,
}

impl Clock for PlayerClock {
    fn now_ms(&self) -> u64 {
        assert!(
            !self.panic_once.swap(false, Ordering::SeqCst),
            "scripted clock panic"
        );
        if std::thread::current().name() == Some(PLAYER_THREAD) {
            self.player.pass_bounded();
            assert!(
                !self.player_panics.swap(false, Ordering::SeqCst),
                "scripted player panic"
            );
        }
        self.now.now_ms()
    }
}

/// A session on the fake computer with this model check.
pub fn session_with(models: ModelCheck) -> Session {
    let machine = FakeMac(Fake::new(Journal::default()));
    let clock = Arc::new(MonotonicClock::default());
    Session::new(
        Box::new(machine),
        models,
        shared_policy(),
        clock,
        Some(memory_store()),
    )
}

/// A database in memory, as the journal of a test meeting.
pub fn memory_store() -> Arc<Mutex<store::Store>> {
    Arc::new(Mutex::new(
        store::Store::open_in_memory().expect("in-memory store"),
    ))
}

/// A session with its model folder, its fake computer and its events.
pub struct Rig {
    pub folder: Folder,
    pub hashes: Recording,
    pub fake: Arc<Fake>,
    pub session: Session,
    pub events: Events,
    /// The database of the session; none for a rig without one.
    pub store: SharedStore,
    next_id: AtomicUsize,
}

impl Rig {
    pub fn new() -> Self {
        Self::timed(Arc::new(MonotonicClock::default()))
    }

    /// A rig whose session reads the time from `clock`.
    pub fn timed(clock: Arc<dyn Clock>) -> Self {
        Self::build(clock, Some(memory_store()))
    }

    /// A rig whose session writes its journal into `store` (none: no database).
    pub fn with_store(store: SharedStore) -> Self {
        Self::build(Arc::new(MonotonicClock::default()), store)
    }

    fn build(clock: Arc<dyn Clock>, store: SharedStore) -> Self {
        let folder = Folder::new();
        let hashes = Recording::default();
        let models = ModelCheck::launch(
            folder.source(),
            &PACKS,
            folder.uid(),
            Box::new(hashes.clone()),
        );
        let journal = Journal::default();
        let fake = Fake::new(journal.clone());
        let machine = FakeMac(Arc::clone(&fake));
        let timer = Arc::clone(&fake.end_timer);
        Self {
            folder,
            hashes,
            session: Session::new(
                Box::new(machine),
                models,
                shared_policy(),
                clock,
                store.clone(),
            )
            .with_end_wait(Arc::new(move |length| timer.wait(length))),
            store,
            events: Events::new(journal),
            fake,
            next_id: AtomicUsize::new(1),
        }
    }

    pub fn start_with(&self, args: &StartMeetingArgs) -> IpcResult<MeetingHandle> {
        self.run(self.request(), args)
    }

    /// A start request reaches the app. Gives the page it belongs to.
    pub fn request(&self) -> PageId {
        self.session.start_requested();
        self.session.take_requested_page()
    }

    /// Run the start of a request of `page`.
    pub fn run(&self, page: PageId, args: &StartMeetingArgs) -> IpcResult<MeetingHandle> {
        let id = format!("m{}", self.next_id.fetch_add(1, Ordering::SeqCst));
        self.session
            .start(args, id, Arc::new(self.events.clone()), page)
    }

    pub fn start(&self) -> IpcResult<MeetingHandle> {
        self.start_with(&start_args("speak", true))
    }

    pub fn stop(&self) -> IpcResult<MeetingHandle> {
        self.session.stop(&self.events)
    }

    /// How often one file of the model folder was hashed.
    pub fn hashed(&self, relative: &str) -> usize {
        let number = self.folder.number(relative);
        let hashed = self.hashes.hashed();
        hashed.iter().filter(|seen| **seen == number).count()
    }
}

pub fn start_args(mode: &str, headphones_confirmed: bool) -> StartMeetingArgs {
    StartMeetingArgs {
        mode: mode.to_string(),
        meeting_app_id: "meeting-app".to_string(),
        checks: StartChecks {
            headphones_confirmed,
            meeting_mic_confirmed: true,
        },
    }
}

/// State and detail of the model rows, in the order `sr`, `tr`, `enV`, `viV`.
pub fn model_rows(status: &SetupStatus) -> Vec<(SetupState, String)> {
    [
        SetupItemId::Sr,
        SetupItemId::Tr,
        SetupItemId::EnV,
        SetupItemId::ViV,
    ]
    .into_iter()
    .map(|id| {
        let item = status.items.iter().find(|item| item.id == id).unwrap();
        (item.state, item.detail.clone())
    })
    .collect()
}

pub fn model_states(status: &SetupStatus) -> Vec<SetupState> {
    model_rows(status)
        .into_iter()
        .map(|(state, _)| state)
        .collect()
}
