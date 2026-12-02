//! The speech chain of one session: samples in, captions and their voice out.
//!
//! Four worker threads. The reader takes samples from the source, runs the voice
//! activity detector, builds spans and checks for source failure. Recognition
//! emits captions and queues their text; translation processes that queue in
//! order and queues each English line; the voice thread makes the sound of those
//! lines in order. Slow engines do not block the reader, and a slow voice does
//! not hold back text. Waiting spans and lines have no fixed bound.
//!
//! Every call of the sink happens under one gate lock, and `stop` closes the
//! gate under that lock: nothing is sent after `stop` returns, and `stop` does
//! not wait for a running engine call. `ChainSink` states what a sink must
//! not do.
//!
//! The chain opens no connection, writes no file, logs no sentence text and
//! keeps no sound that it has passed on or dropped.

use crate::error::EngineError;
use crate::live_translate::{self, TranslationJob};
use crate::live_voice::{self, VoiceJob};
use crate::registry::EngineRegistry;
use crate::speech_events::{SpeechConfig, SpeechDetector, FRAME_SAMPLES};
use crate::traits::{Recognizer, Synthesizer, Translator, Vad};
use crate::utterance::{Span, SpanBuilder};
use meeting_core::policy::PrivacyPolicy;
use std::collections::VecDeque;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard};
use std::thread;
use std::time::{Duration, Instant};

/// The source is checked for a failure this often. Starting value.
pub const CAPTURE_CHECK_MS: u64 = 200;
/// How long the reader waits when the source has no sample. Starting value.
const IDLE_WAIT: Duration = Duration::from_millis(5);
/// The most samples that one read takes.
const READ_SAMPLES: usize = 4 * FRAME_SAMPLES;
/// One call and one retry before a recognition counts as failed (FR-66).
const RECOGNITION_ATTEMPTS: u32 = 2;
/// The line that each cut at the length limit writes to the error output.
pub const FORCED_CUT_LINE: &str = "span cut at the limit";

/// Where the chain reads mono 16 kHz samples from. The chain drops the source
/// when the session ends.
pub trait FrameSource: Send {
    /// Copy ready samples to the start of `out` and return how many. Never waits.
    fn read(&mut self, out: &mut [f32]) -> usize;
    /// True once the source cannot deliver samples any more.
    fn failed(&self) -> bool;
}

/// Milliseconds from any fixed point. It never goes back.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
}

/// The clock of the running program.
#[derive(Debug, Clone)]
pub struct MonotonicClock(Instant);

impl Default for MonotonicClock {
    fn default() -> Self {
        Self(Instant::now())
    }
}

impl Clock for MonotonicClock {
    fn now_ms(&self) -> u64 {
        u64::try_from(self.0.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

/// The text of one span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caption {
    /// A number that no other caption of this program run has.
    pub line_id: u64,
    pub text: String,
    /// From the moment the end of speech was detected (or the cut) to the text.
    pub delay_ms: u64,
}

/// Nearest-rank percentiles of the delays of this session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Latency {
    pub source: Percentiles,
    pub target: Option<Percentiles>,
    /// The delay of the voice. Absent before the first voice delay.
    pub voice: Option<Percentiles>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Percentiles {
    pub p50_ms: u64,
    pub p95_ms: u64,
}

#[derive(Default)]
pub(super) struct LatencySamples {
    source: Vec<u64>,
    target: Vec<u64>,
    voice: Vec<u64>,
}

impl LatencySamples {
    pub(super) fn add_source(&mut self, delay_ms: u64) -> Latency {
        insert_delay(&mut self.source, delay_ms);
        self.snapshot()
    }

    pub(super) fn add_target(&mut self, delay_ms: u64) -> Latency {
        insert_delay(&mut self.target, delay_ms);
        self.snapshot()
    }

    fn add_voice(&mut self, delay_ms: u64) -> Latency {
        insert_delay(&mut self.voice, delay_ms);
        self.snapshot()
    }

    fn snapshot(&self) -> Latency {
        Latency {
            source: percentiles(&self.source),
            target: (!self.target.is_empty()).then(|| percentiles(&self.target)),
            voice: (!self.voice.is_empty()).then(|| percentiles(&self.voice)),
        }
    }
}

fn insert_delay(delays: &mut Vec<u64>, delay_ms: u64) {
    let at = delays.partition_point(|delay| *delay <= delay_ms);
    delays.insert(at, delay_ms);
}

fn percentiles(delays: &[u64]) -> Percentiles {
    Percentiles {
        p50_ms: nearest_rank(delays, 50),
        p95_ms: nearest_rank(delays, 95),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Translation {
    pub line_id: u64,
    pub source_text: String,
    pub source_delay_ms: u64,
    pub outcome: TranslationOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranslationOutcome {
    Done { text: String, delay_ms: u64 },
    Empty,
    Failed,
}

/// Why the chain ended by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChainEnd {
    /// The source reported a failure.
    SourceLost,
    /// The detector or recognizer failed, or a worker panicked outside a
    /// translation or voice call. The caller drops the engines.
    Failed,
}

/// Receives what one session produces. The calls run one at a time under the
/// gate of the session: a sink must not block, must not panic and must not call
/// `stop` or `record_voice` from inside one of them.
///
/// A `translation` with a `Done` outcome leaves its line waiting for the voice.
/// Exactly one `speech` or `speech_failed` of that line follows, in the order of
/// the lines, unless the session ends first. No other line gets one.
pub trait ChainSink: Send {
    /// From the recognition thread.
    fn caption(&mut self, caption: Caption);
    /// From the recognition thread, the translation thread or the thread that
    /// calls `record_voice`.
    fn latency(&mut self, latency: Latency);
    /// From the translation thread.
    fn translation(&mut self, translation: Translation);
    /// From the translation thread.
    fn translation_stopped(&mut self);
    /// One span could not be recognized, also at the second call. From the
    /// recognition thread.
    fn recognition_failed(&mut self);
    /// The sound of one line: mono samples at the rate of the synthesizer.
    /// `ended_ms` is the time of the chain clock at the end of speech, or at the
    /// cut. From the voice thread.
    fn speech(&mut self, line_id: u64, ended_ms: u64, samples: Vec<f32>);
    /// This line is not spoken. From the voice thread.
    fn speech_failed(&mut self, line_id: u64);
    /// The voice engine stopped working. Comes once, before the `speech_failed`
    /// of the line that found it. From the voice thread.
    fn voice_stopped(&mut self);
    /// The chain ended by itself. No call follows this one. From the worker
    /// thread that met the end.
    fn ended(&mut self, end: ChainEnd);
}

/// The loaded engines of the chain, shared by every session. Each engine has
/// its own registry and lock because one registry cannot lend two engines at once.
pub struct Engines {
    detector: Mutex<EngineRegistry>,
    recognizer: Mutex<EngineRegistry>,
    pub(super) translator: Mutex<EngineRegistry>,
    pub(super) synthesizer: Mutex<EngineRegistry>,
    pub(super) policy: Arc<RwLock<PrivacyPolicy>>,
}

impl Engines {
    /// Register the engines. The privacy policy decides whether each may enter.
    pub fn new(
        vad: Box<dyn Vad>,
        recognizer: Box<dyn Recognizer>,
        translator: Box<dyn Translator>,
        synthesizer: Box<dyn Synthesizer>,
        policy: Arc<RwLock<PrivacyPolicy>>,
    ) -> Result<Self, EngineError> {
        let mut detectors = EngineRegistry::new();
        let mut recognizers = EngineRegistry::new();
        let mut translators = EngineRegistry::new();
        let mut synthesizers = EngineRegistry::new();
        {
            let rules = read(&policy);
            detectors.set_vad(vad, &rules)?;
            recognizers.set_recognizer(recognizer, &rules)?;
            translators.set_translator(translator, &rules)?;
            synthesizers.set_synthesizer(synthesizer, &rules)?;
        }
        Ok(Self {
            detector: Mutex::new(detectors),
            recognizer: Mutex::new(recognizers),
            translator: Mutex::new(translators),
            synthesizer: Mutex::new(synthesizers),
            policy,
        })
    }

    /// True once a call of any engine panicked. The caller
    /// then drops these engines and loads new ones. A panic in a call that
    /// outlives its session sends no `ended`, so ask before a new session.
    pub fn is_broken(&self) -> bool {
        self.detector.is_poisoned()
            || self.recognizer.is_poisoned()
            || self.translator.is_poisoned()
            || self.synthesizer.is_poisoned()
    }
}

impl std::fmt::Debug for Engines {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engines").finish_non_exhaustive()
    }
}

/// The gate and the queue of a session stay usable after a panic: it ends that
/// session. The engine locks are different, see `lock_registry`.
pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The lock of one engine. A poisoned lock means that a call of this engine
/// panicked: no session uses it again.
fn lock_registry(
    registry: &Mutex<EngineRegistry>,
) -> Result<MutexGuard<'_, EngineRegistry>, ChainEnd> {
    registry.lock().map_err(|_| ChainEnd::Failed)
}

pub(super) fn read(policy: &RwLock<PrivacyPolicy>) -> RwLockReadGuard<'_, PrivacyPolicy> {
    policy.read().unwrap_or_else(PoisonError::into_inner)
}

/// A span that waits for the recognizer.
struct Waiting {
    span: Span,
    /// When speech ended, or when the span was cut.
    ended_ms: u64,
}

pub(super) struct WorkQueue<T> {
    items: Mutex<VecDeque<T>>,
    ready: Condvar,
}

impl<T> WorkQueue<T> {
    fn new() -> Self {
        Self {
            items: Mutex::new(VecDeque::new()),
            ready: Condvar::new(),
        }
    }

    pub(super) fn push(&self, item: T, closed: &AtomicBool) -> bool {
        let mut items = lock(&self.items);
        if closed.load(Ordering::SeqCst) {
            return false;
        }
        items.push_back(item);
        drop(items);
        self.ready.notify_one();
        true
    }

    pub(super) fn next(&self, closed: &AtomicBool) -> Option<T> {
        let mut items = lock(&self.items);
        loop {
            if closed.load(Ordering::SeqCst) {
                return None;
            }
            if let Some(item) = items.pop_front() {
                return Some(item);
            }
            items = self
                .ready
                .wait(items)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn clear(&self) -> usize {
        let mut items = lock(&self.items);
        let count = items.len();
        items.clear();
        drop(items);
        self.ready.notify_all();
        count
    }
}

/// State shared by the four workers and the owner of the session.
pub(super) struct Shared {
    /// Written only to close, and under the gate lock by `stop` and `end`.
    pub(super) closed: AtomicBool,
    gate: Mutex<Box<dyn ChainSink>>,
    queue: WorkQueue<Waiting>,
    pub(super) translations: WorkQueue<TranslationJob>,
    pub(super) voices: WorkQueue<VoiceJob>,
    /// Set once and never cleared: this session makes no further voice call.
    pub(super) voice_off: AtomicBool,
    pending: AtomicUsize,
    pub(super) latency: Mutex<LatencySamples>,
}

impl Shared {
    pub(super) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub(super) fn is_voice_off(&self) -> bool {
        self.voice_off.load(Ordering::SeqCst)
    }

    /// Call the sink, unless the session is closed.
    pub(super) fn send(&self, call: impl FnOnce(&mut dyn ChainSink)) -> bool {
        let mut sink = lock(&self.gate);
        if !self.is_closed() {
            call(sink.as_mut());
            true
        } else {
            false
        }
    }

    /// Close the gate. Waits for a sink call that runs now, never for an engine.
    fn close(&self) {
        {
            let _gate = lock(&self.gate);
            self.closed.store(true, Ordering::SeqCst);
        }
        self.drop_queued();
    }

    /// Close the gate and tell the sink why the chain ended, one time.
    fn end(&self, end: ChainEnd) {
        {
            let mut sink = lock(&self.gate);
            if self.closed.swap(true, Ordering::SeqCst) {
                return;
            }
            sink.ended(end);
        }
        self.drop_queued();
    }

    /// Free the audio of the waiting spans and the text of the waiting lines,
    /// and wake the threads that wait for them.
    fn drop_queued(&self) {
        self.pending.fetch_sub(self.queue.clear(), Ordering::SeqCst);
        self.translations.clear();
        self.voices.clear();
    }

    fn add(&self, waiting: Waiting) {
        self.pending.fetch_add(1, Ordering::SeqCst);
        if !self.queue.push(waiting, &self.closed) {
            self.pending.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// The oldest waiting span, or `None` once the session is closed.
    fn next(&self) -> Option<Waiting> {
        self.queue.next(&self.closed)
    }
}

/// The reader thread: samples to spans until the session closes.
fn read_stream(
    shared: &Shared,
    engines: &Engines,
    mut source: Box<dyn FrameSource>,
    clock: &dyn Clock,
    started_ms: u64,
) -> Result<(), ChainEnd> {
    {
        let mut registry = lock_registry(&engines.detector)?;
        if shared.is_closed() {
            return Ok(());
        }
        // The policy lock is free again before the engine runs.
        let vad = registry.get_vad(&read(&engines.policy));
        vad.map_err(|_| ChainEnd::Failed)?.reset();
    }
    let mut detector = SpeechDetector::new(SpeechConfig::default());
    let mut spans = SpanBuilder::new();
    let mut samples = [0.0; READ_SAMPLES];
    let mut unframed: Vec<f32> = Vec::with_capacity(READ_SAMPLES + FRAME_SAMPLES);
    let mut next_check_ms = started_ms + CAPTURE_CHECK_MS;
    while !shared.is_closed() {
        let now_ms = clock.now_ms();
        if now_ms >= next_check_ms {
            if source.failed() {
                return Err(ChainEnd::SourceLost);
            }
            while next_check_ms <= now_ms {
                next_check_ms += CAPTURE_CHECK_MS;
            }
        }
        let count = source.read(&mut samples);
        if count == 0 {
            thread::sleep(IDLE_WAIT);
            continue;
        }
        unframed.extend_from_slice(&samples[..count]);
        let (frames, _) = unframed.as_chunks::<FRAME_SAMPLES>();
        let framed = frames.len() * FRAME_SAMPLES;
        for frame in frames {
            let event = {
                let mut registry = lock_registry(&engines.detector)?;
                // A closed session leaves the detector to the next session.
                if shared.is_closed() {
                    return Ok(());
                }
                // The policy lock is free again before the engine runs.
                let vad = registry.get_vad(&read(&engines.policy));
                vad.and_then(|vad| detector.push(vad, frame))
                    .map_err(|_| ChainEnd::Failed)?
            };
            for span in spans.push(frame, event) {
                if span.forced {
                    eprintln!("{FORCED_CUT_LINE}");
                }
                shared.add(Waiting {
                    span,
                    ended_ms: clock.now_ms(),
                });
            }
        }
        unframed.drain(..framed);
    }
    Ok(())
}

/// The text of one span, with the retry of FR-66. `Ok(None)`: both calls
/// failed, or the session closed.
fn recognize(
    shared: &Shared,
    engines: &Engines,
    samples: &[f32],
) -> Result<Option<String>, ChainEnd> {
    for _ in 0..RECOGNITION_ATTEMPTS {
        // A session that starts after a stop waits here for the old call.
        let mut registry = lock_registry(&engines.recognizer)?;
        if shared.is_closed() {
            return Ok(None);
        }
        // The policy lock is free again before the engine runs.
        let recognizer = registry.get_recognizer(&read(&engines.policy));
        if let Ok(recognition) = recognizer.and_then(|engine| engine.recognize(samples)) {
            return Ok(Some(recognition.text));
        }
    }
    Ok(None)
}

/// Counts one span as done when it drops, also when its call panics.
struct Done<'a>(&'a AtomicUsize);

impl Drop for Done<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The recognition thread: spans to captions, in order.
fn recognize_spans(shared: &Shared, engines: &Engines, clock: &dyn Clock) -> Result<(), ChainEnd> {
    /// Line numbers of the whole program run.
    static NEXT_LINE: AtomicU64 = AtomicU64::new(1);
    while let Some(Waiting { span, ended_ms }) = shared.next() {
        let _done = Done(&shared.pending);
        let text = recognize(shared, engines, &span.samples)?;
        let delay_ms = clock.now_ms().saturating_sub(ended_ms);
        // The audio of the span is not needed after its call.
        drop(span);
        match text {
            None => {
                shared.send(|sink| sink.recognition_failed());
            }
            Some(text) if text.trim().is_empty() => {}
            Some(text) => {
                let line_id = NEXT_LINE.fetch_add(1, Ordering::Relaxed);
                let source_text = text.clone();
                let sent = shared.send(|sink| {
                    let latency = lock(&shared.latency).add_source(delay_ms);
                    sink.caption(Caption {
                        line_id,
                        text,
                        delay_ms,
                    });
                    sink.latency(latency);
                });
                if sent {
                    shared.translations.push(
                        TranslationJob {
                            line_id,
                            source_text,
                            source_delay_ms: delay_ms,
                            ended_ms,
                        },
                        &shared.closed,
                    );
                }
            }
        }
    }
    Ok(())
}

/// Run one worker; a panic ends the session instead of the program.
fn guarded(shared: &Shared, work: impl FnOnce() -> Result<(), ChainEnd>) {
    match panic::catch_unwind(AssertUnwindSafe(work)) {
        Ok(Ok(())) => {}
        Ok(Err(end)) => shared.end(end),
        Err(_) => shared.end(ChainEnd::Failed),
    }
}

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) -> Result<(), EngineError> {
    thread::Builder::new()
        .name(name.to_string())
        .spawn(work)
        .map(drop)
        .map_err(|_| EngineError::Backend("a worker thread could not start".into()))
}

/// A running session of the chain. Dropping it ends the session too.
pub struct LiveChain {
    shared: Arc<Shared>,
}

impl LiveChain {
    /// Start the reader, recognition, translation and voice threads of one
    /// session.
    pub fn start(
        source: Box<dyn FrameSource>,
        engines: Arc<Engines>,
        clock: Arc<dyn Clock>,
        sink: Box<dyn ChainSink>,
    ) -> Result<Self, EngineError> {
        let chain = Self {
            shared: Arc::new(Shared {
                closed: AtomicBool::new(false),
                gate: Mutex::new(sink),
                queue: WorkQueue::new(),
                translations: WorkQueue::new(),
                voices: WorkQueue::new(),
                voice_off: AtomicBool::new(false),
                pending: AtomicUsize::new(0),
                latency: Mutex::new(LatencySamples::default()),
            }),
        };
        let started_ms = clock.now_ms();
        let (shared, recognizer_engines) = (Arc::clone(&chain.shared), Arc::clone(&engines));
        let recognizer_clock = Arc::clone(&clock);
        spawn("live-recognizer", move || {
            guarded(&shared, || {
                recognize_spans(&shared, &recognizer_engines, recognizer_clock.as_ref())
            });
        })?;
        let (shared, voice_engines) = (Arc::clone(&chain.shared), Arc::clone(&engines));
        spawn("live-voice", move || {
            guarded(&shared, || live_voice::run(&shared, &voice_engines));
        })?;
        let (shared, translator_engines) = (Arc::clone(&chain.shared), Arc::clone(&engines));
        let translator_clock = Arc::clone(&clock);
        spawn("live-translator", move || {
            let worker_shared = Arc::clone(&shared);
            guarded(shared.as_ref(), || {
                live_translate::run(worker_shared, translator_engines, translator_clock)
            });
        })?;
        let shared = Arc::clone(&chain.shared);
        // On an error the drop of `chain` ends the thread that did start.
        spawn("live-reader", move || {
            guarded(&shared, || {
                read_stream(&shared, &engines, source, clock.as_ref(), started_ms)
            });
        })?;
        Ok(chain)
    }

    /// End the session. Nothing is sent after this call returns. Waiting spans
    /// and lines are dropped; a running engine call is not waited for.
    pub fn stop(&self) {
        self.shared.close();
    }

    /// Start no new work: waiting spans are dropped and no new send to the sink
    /// begins. A send that runs now may still finish its calls. Does not wait for
    /// it, so it may be called under a lock that the sink takes. `stop` waits.
    pub fn cancel(&self) {
        // No gate lock here: the caller may hold a lock that the sink takes.
        self.shared.closed.store(true, Ordering::SeqCst);
        self.shared.drop_queued();
    }

    /// Make no further voice call in this session, for example after the output
    /// is lost. Every line that has no sound yet gets `speech_failed`; the lines
    /// behind a running call get it when that call returns. Takes no lock, so
    /// any thread may call it.
    pub fn voice_off(&self) {
        self.shared.voice_off.store(true, Ordering::SeqCst);
    }

    /// Add the voice delay of a sentence whose first sample the output has
    /// taken, and send the latency report. Does nothing once the session is
    /// closed. It calls the sink on this thread and waits for a running sink
    /// call: never call it from inside one, or under a lock that the sink takes.
    pub fn record_voice(&self, delay_ms: u64) {
        self.shared.send(|sink| {
            let latency = lock(&self.shared.latency).add_voice(delay_ms);
            sink.latency(latency);
        });
    }

    /// Spans that wait for the recognizer or are in its call.
    pub fn pending_spans(&self) -> usize {
        self.shared.pending.load(Ordering::SeqCst)
    }
}

impl Drop for LiveChain {
    /// Does not wait for a sink call that runs now: call `stop` first when
    /// nothing may follow.
    fn drop(&mut self) {
        // A drop inside a sink call must not block, so it only cancels.
        self.cancel();
    }
}

impl std::fmt::Debug for LiveChain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveChain").finish_non_exhaustive()
    }
}

/// The nearest-rank percentile of `sorted`, which holds at least one value.
pub(super) fn nearest_rank(sorted: &[u64], percent: usize) -> u64 {
    let rank = (percent * sorted.len()).div_ceil(100).max(1);
    sorted.get(rank - 1).copied().unwrap_or_default()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::traits::{Engine, Recognition, Synthesizer, Translator};
    use meeting_core::policy::Provider;
    use meeting_core::protocol::Language;
    use std::sync::mpsc::{channel, Receiver, Sender};

    /// The longest a test waits for the chain before it fails.
    pub(crate) const WAIT: Duration = Duration::from_secs(5);

    /// Wait until `ready` is true.
    pub(crate) fn until(what: &str, ready: impl Fn() -> bool) {
        let started = Instant::now();
        while !ready() {
            assert!(started.elapsed() < WAIT, "timed out: {what}");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[derive(Default)]
    pub(crate) struct TestClock(AtomicU64);

    impl TestClock {
        pub(crate) fn set(&self, now_ms: u64) {
            self.0.store(now_ms, Ordering::SeqCst);
        }
    }

    impl Clock for TestClock {
        fn now_ms(&self) -> u64 {
            self.0.load(Ordering::SeqCst)
        }
    }

    #[derive(Default)]
    struct FeedState {
        waiting: VecDeque<f32>,
        pushed: usize,
        read: usize,
        empty_reads: u64,
        failed: bool,
        released: bool,
    }

    /// The microphone of a test: the test pushes samples, the chain reads them.
    #[derive(Clone, Default)]
    pub(crate) struct Feed(Arc<Mutex<FeedState>>);

    impl Feed {
        pub(crate) fn push(&self, samples: &[f32]) {
            let mut state = self.0.lock().unwrap();
            state.waiting.extend(samples.iter().copied());
            state.pushed += samples.len();
        }

        fn fail(&self) {
            self.0.lock().unwrap().failed = true;
        }

        fn released(&self) -> bool {
            self.0.lock().unwrap().released
        }

        fn all_read(&self) -> bool {
            let state = self.0.lock().unwrap();
            state.waiting.is_empty() && state.read == state.pushed
        }

        fn empty_reads(&self) -> u64 {
            self.0.lock().unwrap().empty_reads
        }

        /// Wait until the reader has handled every pushed sample and has come
        /// back for more, `rounds` times.
        pub(crate) fn settle(&self, rounds: u64) {
            until("the samples are read", || self.all_read());
            let seen = self.empty_reads();
            until("the reader comes back", || {
                self.empty_reads() >= seen + rounds
            });
        }

        fn source(&self) -> Box<dyn FrameSource> {
            Box::new(FeedSource(self.clone()))
        }
    }

    struct FeedSource(Feed);

    /// The most samples that one read of the test source gives. Not a multiple
    /// of a frame, so most reads end in the middle of one.
    const FEED_READ: usize = 700;

    impl FrameSource for FeedSource {
        fn read(&mut self, out: &mut [f32]) -> usize {
            let mut state = self.0 .0.lock().unwrap();
            let count = out.len().min(state.waiting.len()).min(FEED_READ);
            for slot in &mut out[..count] {
                *slot = state.waiting.pop_front().unwrap_or_default();
            }
            state.read += count;
            if count == 0 {
                state.empty_reads += 1;
            }
            count
        }

        fn failed(&self) -> bool {
            self.0 .0.lock().unwrap().failed
        }
    }

    impl Drop for FeedSource {
        fn drop(&mut self) {
            self.0 .0.lock().unwrap().released = true;
        }
    }

    /// What the detector does at its next frame.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Detector {
        Work,
        Fail,
        Panic,
    }

    /// A frame is speech when its first sample is not zero.
    struct LevelVad {
        provider: Provider,
        mode: Arc<Mutex<Detector>>,
        /// `true` for a reset, `false` for a frame, in call order.
        calls: Arc<Mutex<Vec<bool>>>,
    }

    impl Engine for LevelVad {
        fn provider(&self) -> &Provider {
            &self.provider
        }
    }

    impl Vad for LevelVad {
        fn is_speech(&mut self, frame: &[f32]) -> Result<bool, EngineError> {
            self.calls.lock().unwrap().push(false);
            let mode = *self.mode.lock().unwrap();
            match mode {
                Detector::Work => Ok(frame[0] != 0.0),
                Detector::Fail => Err(EngineError::Backend("scripted".into())),
                Detector::Panic => panic!("scripted detector panic"),
            }
        }

        fn reset(&mut self) {
            self.calls.lock().unwrap().push(true);
        }
    }

    /// One call that the recognizer received.
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub(crate) struct Call {
        /// The first sample of the span that is not zero: it names the utterance.
        pub(crate) level: f32,
        pub(crate) samples: usize,
    }

    pub(crate) enum Reply {
        Text(&'static str),
        Fail,
        Panic,
    }

    pub(crate) enum TranslationReply {
        Ok(&'static str),
        Err,
        Panic,
    }

    struct HeldTranslator {
        provider: Provider,
        calls: Sender<String>,
        replies: Receiver<TranslationReply>,
        count: Arc<AtomicUsize>,
        finished: Sender<()>,
    }

    impl Engine for HeldTranslator {
        fn provider(&self) -> &Provider {
            &self.provider
        }
    }

    impl Translator for HeldTranslator {
        fn translate(
            &mut self,
            text: &str,
            from: Language,
            to: Language,
        ) -> Result<String, EngineError> {
            self.count.fetch_add(1, Ordering::SeqCst);
            let _ = self.calls.send(format!("{from:?}->{to:?}:{text}"));
            match self.replies.recv_timeout(WAIT) {
                Ok(TranslationReply::Ok(text)) => {
                    let _ = self.finished.send(());
                    Ok(text.to_string())
                }
                Ok(TranslationReply::Err) | Err(_) => {
                    let _ = self.finished.send(());
                    Err(EngineError::Backend("scripted".into()))
                }
                Ok(TranslationReply::Panic) => {
                    let _ = self.finished.send(());
                    panic!("scripted translator panic")
                }
            }
        }
    }

    /// A recognizer that reports each call and then waits for the test's answer.
    struct HeldRecognizer {
        provider: Provider,
        calls: Sender<Call>,
        replies: Receiver<Reply>,
        count: Arc<AtomicUsize>,
    }

    impl Engine for HeldRecognizer {
        fn provider(&self) -> &Provider {
            &self.provider
        }
    }

    impl Recognizer for HeldRecognizer {
        fn recognize(&mut self, samples: &[f32]) -> Result<Recognition, EngineError> {
            self.count.fetch_add(1, Ordering::SeqCst);
            let level = samples.iter().copied().find(|s| *s != 0.0).unwrap_or(0.0);
            let _ = self.calls.send(Call {
                level,
                samples: samples.len(),
            });
            match self.replies.recv_timeout(WAIT) {
                Ok(Reply::Text(text)) => Ok(Recognition {
                    text: text.to_string(),
                    detected: Language::Vi,
                }),
                Ok(Reply::Panic) => panic!("scripted recognizer panic"),
                Ok(Reply::Fail) | Err(_) => Err(EngineError::Backend("scripted".into())),
            }
        }
    }

    /// What the sink of one session received, in order.
    #[derive(Debug, Clone, PartialEq)]
    pub(crate) enum Sent {
        Caption(Caption),
        Latency(Latency),
        Translation(Translation),
        TranslationStopped,
        RecognitionFailed,
        Speech {
            line_id: u64,
            ended_ms: u64,
            samples: Vec<f32>,
        },
        SpeechFailed(u64),
        VoiceStopped,
        Ended(ChainEnd),
    }

    #[derive(Clone, Default)]
    pub(crate) struct Recorder(Arc<Mutex<Vec<Sent>>>);

    impl Recorder {
        pub(crate) fn all(&self) -> Vec<Sent> {
            self.0.lock().unwrap().clone()
        }

        pub(crate) fn captions(&self) -> Vec<Caption> {
            self.all()
                .into_iter()
                .filter_map(|sent| match sent {
                    Sent::Caption(caption) => Some(caption),
                    _ => None,
                })
                .collect()
        }

        fn latencies(&self) -> Vec<(u64, u64)> {
            self.all()
                .into_iter()
                .filter_map(|sent| match sent {
                    Sent::Latency(value) => Some((value.source.p50_ms, value.source.p95_ms)),
                    _ => None,
                })
                .collect()
        }

        fn wait_for(&self, count: usize) -> Vec<Sent> {
            until("the sink receives", || self.all().len() >= count);
            self.all()
        }

        fn sink(&self) -> Box<dyn ChainSink> {
            Box::new(self.clone())
        }
    }

    impl ChainSink for Recorder {
        fn caption(&mut self, caption: Caption) {
            self.0.lock().unwrap().push(Sent::Caption(caption));
        }

        fn latency(&mut self, latency: Latency) {
            self.0.lock().unwrap().push(Sent::Latency(latency));
        }

        fn translation(&mut self, translation: Translation) {
            self.0.lock().unwrap().push(Sent::Translation(translation));
        }
        fn translation_stopped(&mut self) {
            self.0.lock().unwrap().push(Sent::TranslationStopped);
        }

        fn recognition_failed(&mut self) {
            self.0.lock().unwrap().push(Sent::RecognitionFailed);
        }

        fn speech(&mut self, line_id: u64, ended_ms: u64, samples: Vec<f32>) {
            self.0.lock().unwrap().push(Sent::Speech {
                line_id,
                ended_ms,
                samples,
            });
        }

        fn speech_failed(&mut self, line_id: u64) {
            self.0.lock().unwrap().push(Sent::SpeechFailed(line_id));
        }

        fn voice_stopped(&mut self) {
            self.0.lock().unwrap().push(Sent::VoiceStopped);
        }

        fn ended(&mut self, end: ChainEnd) {
            self.0.lock().unwrap().push(Sent::Ended(end));
        }
    }

    pub(crate) enum VoiceReply {
        Ok(Vec<f32>),
        Err,
        Panic,
    }

    /// A synthesizer that reports each call and then waits for the test's answer.
    struct HeldSynthesizer {
        provider: Provider,
        calls: Sender<String>,
        replies: Receiver<VoiceReply>,
        count: Arc<AtomicUsize>,
        finished: Sender<()>,
    }

    impl Engine for HeldSynthesizer {
        fn provider(&self) -> &Provider {
            &self.provider
        }
    }

    impl Synthesizer for HeldSynthesizer {
        fn sample_rate(&self) -> u32 {
            48_000
        }

        fn synthesize(&mut self, text: &str, language: Language) -> Result<Vec<f32>, EngineError> {
            self.count.fetch_add(1, Ordering::SeqCst);
            let _ = self.calls.send(format!("{language:?}:{text}"));
            let reply = self.replies.recv_timeout(WAIT);
            let _ = self.finished.send(());
            match reply {
                Ok(VoiceReply::Ok(samples)) => Ok(samples),
                Ok(VoiceReply::Panic) => panic!("scripted voice panic"),
                Ok(VoiceReply::Err) | Err(_) => Err(EngineError::Backend("scripted".into())),
            }
        }
    }

    /// True once every worker thread of the session has returned.
    pub(crate) fn workers_done(chain: &LiveChain) -> bool {
        Arc::strong_count(&chain.shared) == 1
    }

    /// Engines of a test with the handles that steer them.
    pub(crate) struct Rig {
        pub(crate) engines: Arc<Engines>,
        detector: Arc<Mutex<Detector>>,
        detector_calls: Arc<Mutex<Vec<bool>>>,
        calls: Receiver<Call>,
        replies: Sender<Reply>,
        recognizer_calls: Arc<AtomicUsize>,
        translation_calls: Receiver<String>,
        translation_replies: Sender<TranslationReply>,
        translator_count: Arc<AtomicUsize>,
        translation_finished: Receiver<()>,
        voice_calls: Receiver<String>,
        voice_replies: Sender<VoiceReply>,
        pub(crate) voice_count: Arc<AtomicUsize>,
        pub(crate) voice_finished: Receiver<()>,
        pub(crate) clock: Arc<TestClock>,
    }

    impl Rig {
        pub(crate) fn new() -> Self {
            let detector = Arc::new(Mutex::new(Detector::Work));
            let detector_calls = Arc::new(Mutex::new(Vec::new()));
            let (call_sender, calls) = channel();
            let (replies, reply_receiver) = channel();
            let recognizer_calls = Arc::new(AtomicUsize::new(0));
            let (translation_sender, translation_calls) = channel();
            let (translation_replies, translation_receiver) = channel();
            let translator_count = Arc::new(AtomicUsize::new(0));
            let (finished_sender, translation_finished) = channel();
            let (voice_sender, voice_calls) = channel();
            let (voice_replies, voice_receiver) = channel();
            let voice_count = Arc::new(AtomicUsize::new(0));
            let (voice_finished_sender, voice_finished) = channel();
            let engines = Engines::new(
                Box::new(LevelVad {
                    provider: Provider::local("level-vad"),
                    mode: Arc::clone(&detector),
                    calls: Arc::clone(&detector_calls),
                }),
                Box::new(HeldRecognizer {
                    provider: Provider::local("held-recognizer"),
                    calls: call_sender,
                    replies: reply_receiver,
                    count: Arc::clone(&recognizer_calls),
                }),
                Box::new(HeldTranslator {
                    provider: Provider::local("held-translator"),
                    calls: translation_sender,
                    replies: translation_receiver,
                    count: Arc::clone(&translator_count),
                    finished: finished_sender,
                }),
                Box::new(HeldSynthesizer {
                    provider: Provider::local("held-synthesizer"),
                    calls: voice_sender,
                    replies: voice_receiver,
                    count: Arc::clone(&voice_count),
                    finished: voice_finished_sender,
                }),
                Arc::new(RwLock::new(PrivacyPolicy::local_only())),
            )
            .unwrap();
            Self {
                engines: Arc::new(engines),
                detector,
                detector_calls,
                calls,
                replies,
                recognizer_calls,
                translation_calls,
                translation_replies,
                translator_count,
                translation_finished,
                voice_calls,
                voice_replies,
                voice_count,
                voice_finished,
                clock: Arc::new(TestClock::default()),
            }
        }

        pub(crate) fn session(&self) -> (LiveChain, Feed, Recorder) {
            let feed = Feed::default();
            let recorder = Recorder::default();
            let clock = Arc::clone(&self.clock) as Arc<dyn Clock>;
            let chain = LiveChain::start(
                feed.source(),
                Arc::clone(&self.engines),
                clock,
                recorder.sink(),
            )
            .unwrap();
            (chain, feed, recorder)
        }

        pub(crate) fn next_call(&self) -> Call {
            self.calls
                .recv_timeout(WAIT)
                .expect("the recognizer is not called")
        }

        pub(crate) fn answer(&self, reply: Reply) {
            self.replies.send(reply).unwrap();
        }

        pub(crate) fn next_translation(&self) -> String {
            self.translation_calls
                .recv_timeout(WAIT)
                .expect("translator was not called")
        }

        pub(crate) fn answer_translation(&self, reply: TranslationReply) {
            self.translation_replies.send(reply).unwrap();
        }

        fn wait_translation_finished(&self) {
            self.translation_finished
                .recv_timeout(WAIT)
                .expect("translator call did not return");
        }

        pub(crate) fn next_voice_call(&self) -> String {
            self.voice_calls
                .recv_timeout(WAIT)
                .expect("the synthesizer is not called")
        }

        /// No synthesizer call waits to be taken.
        pub(crate) fn no_voice_call(&self) -> bool {
            self.voice_calls.try_recv().is_err()
        }

        pub(crate) fn answer_voice(&self, reply: VoiceReply) {
            self.voice_replies.send(reply).unwrap();
        }

        /// The next call is for the utterance `level`; answer it.
        fn answer_next(&self, level: f32, reply: Reply) {
            assert_eq!(self.next_call().level, level);
            self.answer(reply);
        }
    }

    /// Silence, then `frames` frames of speech at `level`, then enough silence
    /// to end it.
    pub(crate) fn utterance(level: f32, frames: usize) -> Vec<f32> {
        let mut samples = vec![0.0; 10 * FRAME_SAMPLES];
        samples.extend(vec![level; frames * FRAME_SAMPLES]);
        samples.extend(vec![0.0; 8 * FRAME_SAMPLES]);
        samples
    }

    #[test]
    fn each_span_gives_one_final_caption() {
        let rig = Rig::new();
        let (first, feed, sink) = rig.session();
        for (level, text) in [(1.0, "một"), (2.0, "  "), (3.0, "ba")] {
            feed.push(&utterance(level, 10));
            rig.answer_next(level, Reply::Text(text));
        }
        sink.wait_for(4);
        feed.settle(2);
        until("no span waits", || first.pending_spans() == 0);
        first.stop();
        let captions = sink.captions();
        assert_eq!(
            captions.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
            ["một", "ba"],
            "an empty text gives no caption"
        );
        assert_eq!(sink.latencies().len(), 2);

        let (second, feed, later) = rig.session();
        feed.push(&utterance(4.0, 10));
        rig.answer_next(4.0, Reply::Text("bốn"));
        later.wait_for(2);
        second.stop();
        let mut lines: Vec<u64> = captions
            .iter()
            .chain(later.captions().iter())
            .map(|c| c.line_id)
            .collect();
        assert_eq!(lines.len(), 3);
        lines.sort_unstable();
        lines.dedup();
        assert_eq!(lines.len(), 3, "a line number is used once");
    }

    #[test]
    fn waiting_spans_run_in_order_without_blocking_capture() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        for level in [1.0, 2.0, 3.0] {
            feed.push(&utterance(level, 10));
        }
        // The first call is held: the reader still reads every sample.
        // Lead-in and 10 frames of speech: no sample is lost between reads.
        let whole = |level| Call {
            level,
            samples: 8_192,
        };
        assert_eq!(rig.next_call(), whole(1.0));
        feed.settle(2);
        until("three spans wait", || chain.pending_spans() == 3);
        assert_eq!(rig.recognizer_calls.load(Ordering::SeqCst), 1);
        assert_eq!(sink.all(), []);

        rig.answer(Reply::Text("một"));
        for (level, text) in [(2.0, "hai"), (3.0, "ba")] {
            assert_eq!(rig.next_call(), whole(level));
            rig.answer(Reply::Text(text));
        }
        sink.wait_for(6);
        chain.stop();
        assert_eq!(
            sink.captions()
                .iter()
                .map(|c| c.text.as_str())
                .collect::<Vec<_>>(),
            ["một", "hai", "ba"]
        );
    }

    #[test]
    fn delay_counts_from_the_end_report_to_the_text() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        rig.clock.set(1_000);
        feed.push(&utterance(1.0, 10));
        assert_eq!(rig.next_call().level, 1.0);
        rig.clock.set(1_100);
        feed.push(&utterance(2.0, 10));
        feed.settle(2);
        until("the second span waits", || chain.pending_spans() == 2);
        rig.clock.set(1_450);
        rig.answer(Reply::Text("một"));
        assert_eq!(rig.next_call().level, 2.0);
        rig.clock.set(2_000);
        rig.answer(Reply::Text("hai"));
        sink.wait_for(4);

        // A forced cut: the time counts from the cut, not from the start of the
        // span, while speech goes on.
        let mut speech = vec![0.0; 10 * FRAME_SAMPLES];
        speech.extend(vec![3.0; 100 * FRAME_SAMPLES]);
        feed.push(&speech);
        feed.settle(2);
        rig.clock.set(5_000);
        feed.push(&vec![3.0; 380 * FRAME_SAMPLES]);
        let cut = rig.next_call();
        assert_eq!((cut.level, cut.samples), (3.0, 240_000));
        rig.clock.set(5_600);
        rig.answer(Reply::Text("ba"));
        sink.wait_for(6);
        chain.stop();
        assert_eq!(
            sink.captions()
                .iter()
                .map(|c| c.delay_ms)
                .collect::<Vec<_>>(),
            [450, 900, 600]
        );
    }

    #[test]
    fn latency_uses_nearest_rank_over_the_session() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        // Not in rising order: the percentiles are taken over sorted delays.
        for (index, delay) in [400_u64, 100, 300, 200].into_iter().enumerate() {
            let base = 1_000 * (index as u64 + 1);
            rig.clock.set(base);
            feed.push(&utterance(1.0, 10));
            assert_eq!(rig.next_call().level, 1.0);
            rig.clock.set(base + delay);
            rig.answer(Reply::Text("câu"));
            sink.wait_for(2 * (index + 1));
        }
        chain.stop();
        assert_eq!(
            sink.latencies(),
            [(400, 400), (100, 400), (300, 400), (200, 400)]
        );

        let (chain, feed, later) = rig.session();
        rig.clock.set(10_000);
        feed.push(&utterance(1.0, 10));
        assert_eq!(rig.next_call().level, 1.0);
        rig.clock.set(10_700);
        rig.answer(Reply::Text("câu"));
        later.wait_for(2);
        chain.stop();
        assert_eq!(later.latencies(), [(700, 700)]);
    }

    #[test]
    fn nearest_rank_takes_the_value_at_the_rounded_up_rank() {
        let values: Vec<u64> = (1..=20).map(|n| n * 10).collect();
        assert_eq!(nearest_rank(&values, 50), 100);
        assert_eq!(nearest_rank(&values, 95), 190);
        assert_eq!(nearest_rank(&values, 96), 200);
        assert_eq!(nearest_rank(&[7], 50), 7);
        assert_eq!(nearest_rank(&[7], 95), 7);
    }

    #[test]
    fn failed_recognition_is_retried_once() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        feed.push(&utterance(1.0, 10));
        let first = rig.next_call();
        rig.answer(Reply::Fail);
        assert_eq!(rig.next_call(), first, "the same span is sent again");
        rig.answer(Reply::Text("một"));
        let sent = sink.wait_for(2);
        assert!(matches!(&sent[0], Sent::Caption(c) if c.text == "một"));

        feed.push(&utterance(2.0, 10));
        rig.answer_next(2.0, Reply::Fail);
        rig.answer_next(2.0, Reply::Fail);
        let sent = sink.wait_for(3);
        assert_eq!(sent[2], Sent::RecognitionFailed);

        // No third call: the next one belongs to the next span.
        feed.push(&utterance(3.0, 10));
        rig.answer_next(3.0, Reply::Text("ba"));
        let sent = sink.wait_for(5);
        chain.stop();
        assert!(matches!(&sent[3], Sent::Caption(c) if c.text == "ba"));
        assert_eq!(rig.recognizer_calls.load(Ordering::SeqCst), 5);
        assert_eq!(
            sent.iter()
                .filter(|s| **s == Sent::RecognitionFailed)
                .count(),
            1
        );
    }

    #[test]
    fn the_reader_resets_the_detector_before_the_first_frame() {
        let rig = Rig::new();
        for _ in 0..2 {
            let (chain, feed, _sink) = rig.session();
            feed.push(&vec![0.0; 4 * FRAME_SAMPLES]);
            feed.settle(2);
            chain.stop();
            until("the source is released", || feed.released());
        }
        let calls = rig.detector_calls.lock().unwrap().clone();
        let session = [true, false, false, false, false];
        assert_eq!(calls, [session, session].concat());
    }

    #[test]
    fn engines_refuse_a_remote_provider() {
        use crate::mock::Mock;
        let policy = Arc::new(RwLock::new(PrivacyPolicy::local_only()));
        let text = || Recognition {
            text: "xin".into(),
            detected: Language::Vi,
        };
        let remote_recognizer = Mock::new(text()).remote("far-away");
        let calls = remote_recognizer.calls();
        let result = Engines::new(
            Box::new(Mock::new(true)),
            Box::new(remote_recognizer),
            Box::new(Mock::new(String::new())),
            Box::new(Mock::new(Vec::<f32>::new())),
            Arc::clone(&policy),
        );
        assert!(matches!(result, Err(EngineError::Denied { .. })));
        assert_eq!(calls.count(), 0);
        let remote_detector = Mock::new(true).remote("far-away");
        let result = Engines::new(
            Box::new(remote_detector),
            Box::new(Mock::new(text())),
            Box::new(Mock::new(String::new())),
            Box::new(Mock::new(Vec::<f32>::new())),
            policy,
        );
        assert!(matches!(result, Err(EngineError::Denied { .. })));
    }

    pub(crate) fn translation_events(sink: &Recorder) -> Vec<Translation> {
        sink.all()
            .into_iter()
            .filter_map(|event| match event {
                Sent::Translation(value) => Some(value),
                _ => None,
            })
            .collect()
    }

    pub(crate) fn recognize(rig: &Rig, feed: &Feed, level: f32, text: &'static str) {
        feed.push(&utterance(level, 10));
        assert_eq!(rig.next_call().level, level);
        rig.answer(Reply::Text(text));
    }

    fn until_captions(sink: &Recorder, count: usize) {
        until("captions arrive", || sink.captions().len() >= count);
    }

    #[test]
    fn caption_is_sent_before_its_translation() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        recognize(&rig, &feed, 1.0, "source one");
        assert_eq!(rig.next_translation(), "Vi->En:source one");
        until_captions(&sink, 1);
        assert!(!sink.all().iter().any(|e| matches!(e, Sent::Translation(_))));
        rig.answer_translation(TranslationReply::Ok("english"));
        until("translation arrives", || {
            !translation_events(&sink).is_empty()
        });
        let events = sink.all();
        let caption_at = events
            .iter()
            .position(|e| matches!(e, Sent::Caption(_)))
            .unwrap();
        let translation_at = events
            .iter()
            .position(|e| matches!(e, Sent::Translation(_)))
            .unwrap();
        assert!(caption_at < translation_at);
        let caption = sink.captions()[0].clone();
        assert_eq!(
            translation_events(&sink),
            [Translation {
                line_id: caption.line_id,
                source_text: caption.text,
                source_delay_ms: caption.delay_ms,
                outcome: TranslationOutcome::Done {
                    text: "english".into(),
                    delay_ms: caption.delay_ms
                }
            }]
        );
        chain.stop();
    }

    #[test]
    fn translation_delay_counts_from_the_end_report() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        feed.push(&utterance(1.0, 10));
        assert_eq!(rig.next_call().level, 1.0);
        rig.clock.set(300);
        rig.answer(Reply::Text("first"));
        assert_eq!(rig.next_translation(), "Vi->En:first");
        assert_eq!(sink.captions()[0].delay_ms, 300);
        feed.push(&utterance(2.0, 10));
        assert_eq!(rig.next_call().level, 2.0);
        rig.answer(Reply::Text("second"));
        until_captions(&sink, 2);
        rig.clock.set(800);
        rig.answer_translation(TranslationReply::Ok("one"));
        until("first translation", || translation_events(&sink).len() == 1);
        let first = translation_events(&sink)[0].clone();
        assert_eq!(first.source_delay_ms, 300);
        assert_eq!(
            first.outcome,
            TranslationOutcome::Done {
                text: "one".into(),
                delay_ms: 800
            }
        );
        assert_eq!(rig.next_translation(), "Vi->En:second");
        rig.clock.set(1300);
        rig.answer_translation(TranslationReply::Ok("two"));
        until("second translation", || {
            translation_events(&sink).len() == 2
        });
        assert_eq!(translation_events(&sink)[1].source_delay_ms, 0);
        assert_eq!(
            translation_events(&sink)[1].outcome,
            TranslationOutcome::Done {
                text: "two".into(),
                delay_ms: 1000
            }
        );
        chain.stop();
    }

    #[test]
    fn latency_reports_both_percentiles() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        rig.clock.set(0);
        feed.push(&utterance(1.0, 10));
        assert_eq!(rig.next_call().level, 1.0);
        rig.clock.set(10);
        rig.answer(Reply::Text("first"));
        assert_eq!(rig.next_translation(), "Vi->En:first");
        rig.clock.set(30);
        rig.answer_translation(TranslationReply::Ok("en1"));
        rig.wait_translation_finished();
        until("first translation", || translation_events(&sink).len() == 1);

        rig.clock.set(30);
        feed.push(&utterance(2.0, 10));
        assert_eq!(rig.next_call().level, 2.0);
        rig.clock.set(50);
        rig.answer(Reply::Text("second"));
        assert_eq!(rig.next_translation(), "Vi->En:second");
        rig.clock.set(70);
        rig.answer_translation(TranslationReply::Err);
        rig.wait_translation_finished();
        assert_eq!(rig.next_translation(), "Vi->En:second");
        rig.answer_translation(TranslationReply::Err);
        rig.wait_translation_finished();
        until("failed second result", || {
            translation_events(&sink).len() == 2
        });

        rig.clock.set(70);
        feed.push(&utterance(3.0, 10));
        assert_eq!(rig.next_call().level, 3.0);
        rig.clock.set(100);
        rig.answer(Reply::Text("third"));
        assert_eq!(rig.next_translation(), "Vi->En:third");
        rig.clock.set(160);
        rig.answer_translation(TranslationReply::Ok("en3"));
        rig.wait_translation_finished();
        until("third translation", || translation_events(&sink).len() == 3);

        let latencies: Vec<Latency> = sink
            .all()
            .into_iter()
            .filter_map(|e| match e {
                Sent::Latency(v) => Some(v),
                _ => None,
            })
            .collect();
        assert_eq!(
            latencies,
            [
                Latency {
                    source: Percentiles {
                        p50_ms: 10,
                        p95_ms: 10
                    },
                    target: None,
                    voice: None
                },
                Latency {
                    source: Percentiles {
                        p50_ms: 10,
                        p95_ms: 10
                    },
                    target: Some(Percentiles {
                        p50_ms: 30,
                        p95_ms: 30
                    }),
                    voice: None
                },
                Latency {
                    source: Percentiles {
                        p50_ms: 10,
                        p95_ms: 20
                    },
                    target: Some(Percentiles {
                        p50_ms: 30,
                        p95_ms: 30
                    }),
                    voice: None
                },
                Latency {
                    source: Percentiles {
                        p50_ms: 20,
                        p95_ms: 30
                    },
                    target: Some(Percentiles {
                        p50_ms: 30,
                        p95_ms: 30
                    }),
                    voice: None
                },
                Latency {
                    source: Percentiles {
                        p50_ms: 20,
                        p95_ms: 30
                    },
                    target: Some(Percentiles {
                        p50_ms: 30,
                        p95_ms: 90
                    }),
                    voice: None
                },
            ]
        );
        chain.stop();
    }

    #[test]
    fn forced_cut_is_translated_with_delays_from_the_cut() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        feed.push(&vec![
            1.0;
            crate::utterance::CUT_SPAN_SAMPLES + 2 * FRAME_SAMPLES
        ]);
        assert_eq!(rig.next_call().samples, crate::utterance::CUT_SPAN_SAMPLES);
        rig.clock.set(50);
        rig.answer(Reply::Text("cut source"));
        assert_eq!(rig.next_translation(), "Vi->En:cut source");
        rig.clock.set(120);
        rig.answer_translation(TranslationReply::Ok("cut english"));
        until("forced cut translation", || {
            !translation_events(&sink).is_empty()
        });
        let caption = &sink.captions()[0];
        assert_eq!(
            translation_events(&sink)[0],
            Translation {
                line_id: caption.line_id,
                source_text: "cut source".into(),
                source_delay_ms: 50,
                outcome: TranslationOutcome::Done {
                    text: "cut english".into(),
                    delay_ms: 120
                }
            }
        );
        chain.stop();
    }

    #[test]
    fn failed_translation_is_retried_once() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        recognize(&rig, &feed, 1.0, "one");
        assert_eq!(rig.next_translation(), "Vi->En:one");
        rig.answer_translation(TranslationReply::Err);
        assert_eq!(rig.next_translation(), "Vi->En:one");
        rig.answer_translation(TranslationReply::Err);
        until("failed line", || translation_events(&sink).len() == 1);
        assert_eq!(
            translation_events(&sink)[0].outcome,
            TranslationOutcome::Failed
        );
        recognize(&rig, &feed, 2.0, "two");
        assert_eq!(rig.next_translation(), "Vi->En:two");
        rig.answer_translation(TranslationReply::Err);
        assert_eq!(rig.next_translation(), "Vi->En:two");
        rig.answer_translation(TranslationReply::Ok("two-en"));
        until("second result", || translation_events(&sink).len() == 2);
        recognize(&rig, &feed, 3.0, "three");
        assert_eq!(rig.next_translation(), "Vi->En:three");
        rig.answer_translation(TranslationReply::Ok("three-en"));
        until("third result", || translation_events(&sink).len() == 3);
        assert_eq!(rig.translator_count.load(Ordering::SeqCst), 5);
        assert_eq!(
            translation_events(&sink)
                .iter()
                .map(|v| &v.outcome)
                .collect::<Vec<_>>(),
            [
                &TranslationOutcome::Failed,
                &TranslationOutcome::Done {
                    text: "two-en".into(),
                    delay_ms: 0
                },
                &TranslationOutcome::Done {
                    text: "three-en".into(),
                    delay_ms: 0
                }
            ]
        );
        chain.stop();
    }

    #[test]
    fn translator_panic_reports_stopped_once() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        recognize(&rig, &feed, 1.0, "one");
        assert_eq!(rig.next_translation(), "Vi->En:one");
        rig.answer_translation(TranslationReply::Panic);
        recognize(&rig, &feed, 2.0, "two");
        until_captions(&sink, 2);
        until("failed translation", || {
            translation_events(&sink).len() == 2
        });
        let events = sink.all();
        let stopped = events
            .iter()
            .position(|e| *e == Sent::TranslationStopped)
            .unwrap();
        let first_line = sink.captions()[0].line_id;
        let failed = events.iter().position(|e| matches!(e, Sent::Translation(Translation { line_id, outcome: TranslationOutcome::Failed, .. }) if *line_id == first_line)).unwrap();
        assert!(stopped < failed);
        assert_eq!(
            events
                .iter()
                .filter(|e| **e == Sent::TranslationStopped)
                .count(),
            1
        );
        assert!(!events.iter().any(|e| matches!(e, Sent::Ended(_))));
        assert_eq!(
            translation_events(&sink)
                .iter()
                .map(|t| t.line_id)
                .collect::<Vec<_>>(),
            sink.captions()
                .iter()
                .map(|c| c.line_id)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            translation_events(&sink)
                .iter()
                .map(|t| &t.outcome)
                .collect::<Vec<_>>(),
            [&TranslationOutcome::Failed, &TranslationOutcome::Failed]
        );
        assert_eq!(rig.translator_count.load(Ordering::SeqCst), 1);
        assert!(rig.engines.is_broken());
        chain.stop();
        let (next, next_feed, next_sink) = rig.session();
        recognize(&rig, &next_feed, 3.0, "three");
        until("next session failed result", || {
            translation_events(&next_sink).len() == 1
        });
        assert_eq!(
            translation_events(&next_sink)[0].outcome,
            TranslationOutcome::Failed
        );
        assert_eq!(rig.translator_count.load(Ordering::SeqCst), 1);
        assert_eq!(
            next_sink
                .all()
                .iter()
                .filter(|e| **e == Sent::TranslationStopped)
                .count(),
            1
        );
        assert_eq!(next_sink.captions().len(), 1);
        next.stop();
    }

    #[test]
    fn empty_translation_reports_empty() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        recognize(&rig, &feed, 1.0, "one");
        assert_eq!(rig.next_translation(), "Vi->En:one");
        rig.answer_translation(TranslationReply::Ok("   "));
        until("empty result", || !translation_events(&sink).is_empty());
        assert_eq!(
            translation_events(&sink)[0].outcome,
            TranslationOutcome::Empty
        );
        assert_eq!(
            sink.all()
                .iter()
                .filter(|e| matches!(
                    e,
                    Sent::Latency(Latency {
                        target: Some(_),
                        ..
                    })
                ))
                .count(),
            0
        );
        chain.stop();
    }

    #[test]
    fn stop_drops_waiting_translations() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        recognize(&rig, &feed, 1.0, "one");
        assert_eq!(rig.next_translation(), "Vi->En:one");
        recognize(&rig, &feed, 2.0, "two");
        recognize(&rig, &feed, 3.0, "three");
        until_captions(&sink, 3);
        let chain = Arc::new(chain);
        let (done, stopped) = channel();
        let stopper = Arc::clone(&chain);
        thread::spawn(move || {
            stopper.stop();
            let _ = done.send(());
        });
        assert!(
            stopped.recv_timeout(WAIT).is_ok(),
            "stop waited for held translator"
        );
        let events_at_stop = sink.all();
        rig.answer_translation(TranslationReply::Ok("one-en"));
        rig.wait_translation_finished();
        assert_eq!(rig.translator_count.load(Ordering::SeqCst), 1);
        assert_eq!(sink.all(), events_at_stop, "a sink event followed stop");
    }

    #[test]
    fn a_chain_that_ends_by_itself_drops_waiting_translations() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        recognize(&rig, &feed, 1.0, "one");
        assert_eq!(rig.next_translation(), "Vi->En:one");
        recognize(&rig, &feed, 2.0, "two");
        recognize(&rig, &feed, 3.0, "three");
        until_captions(&sink, 3);
        feed.fail();
        rig.clock.set(CAPTURE_CHECK_MS);
        until("source-lost end", || {
            sink.all().contains(&Sent::Ended(ChainEnd::SourceLost))
        });
        let events_at_end = sink.all();
        rig.answer_translation(TranslationReply::Ok("one-en"));
        rig.wait_translation_finished();
        assert_eq!(rig.translator_count.load(Ordering::SeqCst), 1);
        assert_eq!(sink.all(), events_at_end, "a sink event followed self-end");
        drop(chain);
    }

    #[test]
    fn held_translator_keeps_captions_and_order() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        recognize(&rig, &feed, 1.0, "one");
        assert_eq!(rig.next_translation(), "Vi->En:one");
        recognize(&rig, &feed, 2.0, "two");
        recognize(&rig, &feed, 3.0, "three");
        until_captions(&sink, 3);
        assert!(!sink.all().iter().any(|e| matches!(e, Sent::Translation(_))));
        let captions = sink.captions();
        for (n, text) in [(1, "one-en"), (2, "two-en"), (3, "three-en")] {
            rig.answer_translation(TranslationReply::Ok(text));
            until("translation in sequence", || {
                translation_events(&sink).len() == n
            });
            if n < 3 {
                assert_eq!(
                    rig.next_translation(),
                    format!("Vi->En:{}", ["one", "two", "three"][n])
                );
            }
        }
        let results = translation_events(&sink);
        assert_eq!(
            results.iter().map(|t| t.line_id).collect::<Vec<_>>(),
            captions.iter().map(|c| c.line_id).collect::<Vec<_>>()
        );
        assert_eq!(
            results
                .iter()
                .map(|t| t.source_text.as_str())
                .collect::<Vec<_>>(),
            ["one", "two", "three"]
        );
        assert_eq!(rig.translator_count.load(Ordering::SeqCst), 3);
        chain.stop();
    }

    #[test]
    fn translator_call_does_not_hold_the_policy_lock() {
        let rig = Rig::new();
        let (chain, feed, _sink) = rig.session();
        recognize(&rig, &feed, 1.0, "one");
        assert_eq!(rig.next_translation(), "Vi->En:one");
        assert!(
            rig.engines.policy.try_write().is_ok(),
            "privacy policy lock is held during engine call"
        );
        rig.answer_translation(TranslationReply::Ok("one-en"));
        chain.stop();
    }

    #[test]
    fn engines_refuse_a_remote_translator() {
        use crate::mock::Mock;
        let result = Engines::new(
            Box::new(Mock::new(true)),
            Box::new(Mock::new(Recognition {
                text: "source".into(),
                detected: Language::Vi,
            })),
            Box::new(Mock::new(String::new()).remote("remote-translator")),
            Box::new(Mock::new(Vec::<f32>::new())),
            Arc::new(RwLock::new(PrivacyPolicy::local_only())),
        );
        assert!(
            matches!(result, Err(EngineError::Denied { .. })),
            "remote translator entered the chain"
        );
    }

    #[test]
    fn stop_sends_nothing_more_and_drops_waiting_spans() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        feed.push(&utterance(1.0, 10));
        feed.push(&utterance(2.0, 10));
        assert_eq!(rig.next_call().level, 1.0);
        until("one span waits", || chain.pending_spans() == 2);

        // The call is still held: stop returns without waiting for it.
        let chain = Arc::new(chain);
        let (done, stopped) = channel();
        let stopper = Arc::clone(&chain);
        thread::spawn(move || {
            stopper.stop();
            let _ = done.send(());
        });
        stopped.recv_timeout(WAIT).expect("stop waits for the call");
        until("the source is released", || feed.released());

        // A new session waits for the old call.
        let (next, next_feed, next_sink) = rig.session();
        next_feed.push(&utterance(3.0, 10));
        until("the new span waits", || next.pending_spans() == 1);
        assert!(rig.calls.try_recv().is_err());

        rig.answer(Reply::Text("muộn"));
        // The waiting span of the stopped session is never recognized: the next
        // call belongs to the new session.
        rig.answer_next(3.0, Reply::Text("mới"));
        next_sink.wait_for(2);
        next.stop();
        // The old thread has passed its chance to send.
        until("the old call is done", || chain.pending_spans() == 0);
        assert_eq!(sink.all(), [], "nothing follows a stop");
        assert_eq!(next_sink.captions()[0].text, "mới");
    }

    /// Stays inside each caption call until the test lets it go.
    struct HeldSink {
        entered: Sender<()>,
        release: Receiver<()>,
        /// Nothing released a call in time.
        gave_up: Arc<AtomicBool>,
    }

    impl ChainSink for HeldSink {
        fn caption(&mut self, _caption: Caption) {
            let _ = self.entered.send(());
            if self.release.recv_timeout(WAIT).is_err() {
                self.gave_up.store(true, Ordering::SeqCst);
            }
        }

        fn latency(&mut self, _latency: Latency) {}

        fn translation(&mut self, _translation: Translation) {}
        fn translation_stopped(&mut self) {}

        fn recognition_failed(&mut self) {}

        fn speech(&mut self, _line_id: u64, _ended_ms: u64, _samples: Vec<f32>) {}
        fn speech_failed(&mut self, _line_id: u64) {}
        fn voice_stopped(&mut self) {}

        fn ended(&mut self, _end: ChainEnd) {}
    }

    #[test]
    fn cancel_drops_waiting_spans_without_waiting_for_the_sink() {
        let rig = Rig::new();
        let feed = Feed::default();
        let (entered, in_sink) = channel();
        let (release, held) = channel();
        let gave_up = Arc::new(AtomicBool::new(false));
        let sink = HeldSink {
            entered,
            release: held,
            gave_up: Arc::clone(&gave_up),
        };
        let chain = LiveChain::start(
            feed.source(),
            Arc::clone(&rig.engines),
            Arc::clone(&rig.clock) as Arc<dyn Clock>,
            Box::new(sink),
        )
        .unwrap();
        feed.push(&utterance(1.0, 10));
        feed.push(&utterance(2.0, 10));
        assert_eq!(rig.next_call().level, 1.0);
        until("one span waits", || chain.pending_spans() == 2);
        rig.answer(Reply::Text("một"));
        in_sink.recv_timeout(WAIT).expect("the caption call");

        // The sink call is still held: cancel does not wait for it.
        chain.cancel();
        assert!(!gave_up.load(Ordering::SeqCst), "cancel did not wait");
        assert_eq!(chain.pending_spans(), 1, "only the span in its call");
        release.send(()).unwrap();
        until("the call is done", || chain.pending_spans() == 0);
        chain.stop();
        assert!(
            rig.calls.try_recv().is_err(),
            "the waiting span is not recognized"
        );
    }

    #[test]
    fn lost_source_ends_the_chain_at_the_next_check() {
        let rig = Rig::new();
        // The checks count from the start of the session: 1300, 1500, ...
        rig.clock.set(1_100);
        let (_chain, feed, sink) = rig.session();
        feed.settle(2);
        // A check that finds no failure.
        rig.clock.set(1_100 + CAPTURE_CHECK_MS);
        feed.settle(3);
        feed.fail();
        rig.clock.set(1_099 + 2 * CAPTURE_CHECK_MS);
        feed.settle(3);
        assert_eq!(sink.all(), [], "the check is not due yet");
        rig.clock.set(1_100 + 2 * CAPTURE_CHECK_MS);
        assert_eq!(sink.wait_for(1), [Sent::Ended(ChainEnd::SourceLost)]);
        until("the source is released", || feed.released());
        assert_eq!(CAPTURE_CHECK_MS, 200);
    }

    #[test]
    fn detector_error_ends_the_chain() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        feed.push(&utterance(1.0, 10));
        assert_eq!(rig.next_call().level, 1.0);
        *rig.detector.lock().unwrap() = Detector::Fail;
        feed.push(&vec![0.0; FRAME_SAMPLES]);
        assert_eq!(sink.wait_for(1), [Sent::Ended(ChainEnd::Failed)]);
        until("the source is released", || feed.released());
        // The held call returns after the end and sends nothing.
        rig.answer(Reply::Text("muộn"));
        until("the call is done", || chain.pending_spans() == 0);
        chain.stop();
        assert_eq!(sink.all(), [Sent::Ended(ChainEnd::Failed)]);
    }

    #[test]
    fn a_panic_after_stop_marks_the_engines_broken() {
        // The recognizer panics in a call that outlives its session.
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        feed.push(&utterance(1.0, 10));
        assert_eq!(rig.next_call().level, 1.0);
        chain.stop();
        assert!(!rig.engines.is_broken());
        rig.answer(Reply::Panic);
        until("the engines are broken", || rig.engines.is_broken());
        // Both threads have passed their chance to send.
        until("the old threads are done", || {
            Arc::strong_count(&chain.shared) == 1
        });
        assert_eq!(sink.all(), [], "nothing follows a stop");

        // The next session on these engines ends at its first span.
        let (_next, feed, later) = rig.session();
        feed.push(&utterance(2.0, 10));
        assert_eq!(later.wait_for(1), [Sent::Ended(ChainEnd::Failed)]);
        assert_eq!(rig.recognizer_calls.load(Ordering::SeqCst), 1);

        // After a detector panic, a session ends before its first frame.
        let rig = Rig::new();
        let (_chain, feed, sink) = rig.session();
        *rig.detector.lock().unwrap() = Detector::Panic;
        feed.push(&vec![0.0; FRAME_SAMPLES]);
        assert_eq!(sink.wait_for(1), [Sent::Ended(ChainEnd::Failed)]);
        assert!(rig.engines.is_broken());
        *rig.detector.lock().unwrap() = Detector::Work;
        let seen = rig.detector_calls.lock().unwrap().len();
        let (_next, _feed, later) = rig.session();
        assert_eq!(later.wait_for(1), [Sent::Ended(ChainEnd::Failed)]);
        assert_eq!(
            rig.detector_calls.lock().unwrap().len(),
            seen,
            "a broken detector is not called"
        );
    }

    #[test]
    fn a_panic_in_a_worker_ends_the_chain_not_the_process() {
        // The recognizer panics.
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        feed.push(&utterance(1.0, 10));
        rig.answer_next(1.0, Reply::Panic);
        assert_eq!(sink.wait_for(1), [Sent::Ended(ChainEnd::Failed)]);
        until("the source is released", || feed.released());
        until("no span waits", || chain.pending_spans() == 0);

        // The detector panics.
        let rig = Rig::new();
        let (_chain, feed, sink) = rig.session();
        *rig.detector.lock().unwrap() = Detector::Panic;
        feed.push(&vec![0.0; FRAME_SAMPLES]);
        assert_eq!(sink.wait_for(1), [Sent::Ended(ChainEnd::Failed)]);
        until("the source is released", || feed.released());
    }
}
