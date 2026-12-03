//! The one session of the app: its refusals, its start, its stop and its end.
//!
//! Slow work (the setup check, the load, opening the microphone and the
//! headphones) runs without a lock. Before the session runs, the start asks
//! whether it still is the current one. Every event of a session goes out under
//! the phase lock and only while that session is current, so no event of it
//! follows its stop. Lock order: chain gate, then phase, then policy, capture or
//! voice output. `LiveChain::stop` and `LiveChain::record_voice` wait for the
//! gate, so they run without the phase lock.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::thread;
use std::time::Duration;

use audio_io::{default_headphones, ListeningOutput};
use engine_host::live_chain::{
    Caption, ChainEnd, ChainSink, Clock, Engines, Latency, LiveChain, MonotonicClock, Translation,
    TranslationOutcome,
};
use meeting_core::policy::PrivacyPolicy;
use meeting_core::protocol::SessionStatus;
use playback::PlayerEvent;

use crate::commands::meeting::{parse_mode, setup_refusal_message};
use crate::commands::setup::SetupAnswer;
use crate::commands::start_checks::{failed_checks, refusal, DeviceFacts};
use crate::events::{
    BannerEvent, BannerKind, LatencyEvent, LatencyTarget, LatencyVoice, RunState, SessionSink,
    VoiceEvent, VoiceStatus,
};
use crate::ipc::{
    ErrorCode, IpcError, IpcResult, MeetingHandle, MeetingMode, SetMuteArgs, SetupStatus,
    StartMeetingArgs, TestPhrase,
};
use crate::session::capture::{mic_config, Capture, Microphone};
use crate::session::engines::EngineCache;
use crate::session::feed::{line_name, wire_ms, CaptionFeed, Ordered, SharedStore, StoreLog};
use crate::session::machine::Machine;
use crate::session::model_check::ModelCheck;
use crate::session::policy::{self, SharedPolicy};
use crate::session::test_phrase::{self, EndWait, Parts, TestSlot};
use crate::session::voice::{self, Lines, PlayerReport, Voice};

const MIC_FAILED: &str = "The microphone could not be opened.";
/// How long a start waits for a microphone probe worker that an earlier check
/// abandoned, before it gives up (starting value; the worker drops its stream
/// at its next 20 ms poll).
const PROBE_IDLE_LIMIT: Duration = Duration::from_millis(2000);
const HEADPHONES_FAILED: &str = "The headphone output could not be opened.";
const HEADPHONES_LOST: &str = "Headphones disconnected. The English voice stopped. \
                               Reconnect them, press Stop, then Start.";
const VOICE_STOPPED: &str = "English voice stopped. Captions and translation keep running.";
const SENTENCE_FAILED: &str = "One sentence could not be recognized.";
const SOURCE_LOST: &str = "Microphone disconnected. Your outgoing direction is stopped. \
                           Reconnect it, then press Start.";
const PROCESSING_STOPPED: &str = "Speech processing stopped. Press Start to try again.";

/// Where the session is. The id is the meeting id of the accepted start.
#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Starting {
        id: String,
    },
    Running {
        id: String,
        /// Shared only for a call that has to run without the phase lock.
        chain: Arc<LiveChain>,
        capture: Box<dyn Capture>,
        voice: Voice,
        /// The same feed as the one of the session's `Forward`.
        feed: Arc<CaptionFeed>,
    },
}

impl Phase {
    fn is_starting(&self, wanted: &str) -> bool {
        matches!(self, Self::Starting { id } if id == wanted)
    }

    fn is_running(&self, wanted: &str) -> bool {
        matches!(self, Self::Running { id, .. } if id == wanted)
    }
}

struct Shared {
    machine: Box<dyn Machine>,
    models: ModelCheck,
    engines: EngineCache,
    policy: SharedPolicy,
    clock: Arc<dyn Clock>,
    /// Where the journal of a meeting is written; none when no database opened.
    store: SharedStore,
    phase: Mutex<Phase>,
    /// The number of the load of the main page. It only grows.
    page: AtomicU32,
    /// The start requests whose command has not read its page: their number in
    /// the upper half, the page of the first of them in the lower half.
    waiting: AtomicU64,
    /// The test phrase of the Setup screen. Taken only after the phase lock.
    test: TestSlot,
    end_wait: EndWait,
}

impl Shared {
    /// Every change of the phase is one assignment, so a panic elsewhere cannot
    /// leave it half-written: a poisoned lock is still safe to use.
    fn phase(&self) -> MutexGuard<'_, Phase> {
        self.phase.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One setup check with the checked model rows. A session that is running
    /// keeps the check from opening the microphone, and so does one that is
    /// starting, except for the check of that start itself (`own`).
    fn setup(&self, own: bool) -> SetupAnswer {
        let busy = || match *self.phase() {
            Phase::Running { .. } => true,
            Phase::Starting { .. } => !own,
            Phase::Idle => false,
        };
        let mut answer = self.machine.setup(&busy);
        self.models.apply(&mut answer.status);
        answer
    }

    fn release(&self, phase: &mut Phase) {
        *phase = Phase::Idle;
        policy::record(&self.policy, SessionStatus::Idle);
    }

    /// The chain of session `id` ended by itself. Runs inside a call of its
    /// sink, so the chain is cancelled here and never stopped.
    fn end(&self, id: &str, end: ChainEnd, events: &dyn SessionSink) {
        let mut phase = self.phase();
        if !phase.is_running(id) {
            return;
        }
        if let Phase::Running {
            chain,
            mut capture,
            voice,
            feed,
            ..
        } = std::mem::take(&mut *phase)
        {
            // Queued captions go out before `idle`, and none follows it.
            feed.flush(events);
            feed.close();
            // Closes the output: nothing of this session sounds from here on.
            drop(voice);
            capture.stop();
            // The player thread may hold the chain for a moment, so dropping
            // this handle is not enough to end it.
            chain.cancel();
        }
        if end == ChainEnd::Failed {
            self.engines.forget();
        }
        self.release(&mut phase);
        events.emit_status(RunState::Idle);
        events.emit_banner(BannerEvent {
            kind: BannerKind::Error,
            message: match end {
                ChainEnd::SourceLost => SOURCE_LOST,
                ChainEnd::Failed => PROCESSING_STOPPED,
            }
            .to_string(),
        });
    }
}

/// An accepted start that does not run yet. Dropped while its session is still
/// starting (a panic), it releases the session.
struct Reservation<'a> {
    shared: &'a Arc<Shared>,
    id: String,
    events: Arc<dyn SessionSink>,
    /// `starting` went out, so `idle` has to follow.
    announced: bool,
}

impl Reservation<'_> {
    /// `NO_MEETING` once a stop has cancelled this start.
    fn check(&self) -> IpcResult<()> {
        if self.shared.phase().is_starting(&self.id) {
            Ok(())
        } else {
            Err(IpcError::no_meeting())
        }
    }

    /// Send `starting`.
    fn announce(&mut self) -> IpcResult<()> {
        let phase = self.shared.phase();
        if !phase.is_starting(&self.id) {
            return Err(IpcError::no_meeting());
        }
        self.events.emit_status(RunState::Starting);
        self.announced = true;
        Ok(())
    }

    /// Release the session and give the answer of the start: `error`, or
    /// `NO_MEETING` when a stop came first.
    fn refuse(&self, error: IpcError) -> IpcError {
        let mut phase = self.shared.phase();
        if !phase.is_starting(&self.id) {
            return IpcError::no_meeting();
        }
        self.shared.release(&mut phase);
        if self.announced {
            self.events.emit_status(RunState::Idle);
        }
        error
    }

    /// Start the chain on the open microphone and the voice on the open
    /// headphones, and report `running`.
    fn run(
        &self,
        mut microphone: Microphone,
        headphones: Box<dyn ListeningOutput>,
        engines: Arc<Engines>,
    ) -> IpcResult<MeetingHandle> {
        // The first events of the chain and of the player wait for this lock,
        // so `running` is sent before them.
        let mut phase = self.shared.phase();
        if !phase.is_starting(&self.id) {
            drop(phase);
            microphone.capture.stop();
            return Err(IpcError::no_meeting());
        }
        let feed = Arc::new(CaptionFeed::new(
            &self.id,
            Box::new(StoreLog::new(self.shared.store.clone())),
            Arc::new(MonotonicClock::default()),
        ));
        let sink = Forward {
            shared: Arc::downgrade(self.shared),
            id: self.id.clone(),
            events: Arc::clone(&self.events),
            feed: Arc::clone(&feed),
        };
        let clock = Arc::clone(&self.shared.clock);
        let report = sink.clone();
        let flusher = sink.clone();
        let chain = LiveChain::start(
            microphone.source,
            engines,
            Arc::clone(&clock),
            Box::new(sink),
        );
        let running = chain.ok().and_then(|chain| {
            let voice = voice::start(headphones, clock, report).ok()?;
            flusher.spawn_flusher().ok()?;
            Some((Arc::new(chain), voice))
        });
        match running {
            Some((chain, voice)) => {
                *phase = Phase::Running {
                    id: self.id.clone(),
                    chain,
                    capture: microphone.capture,
                    voice,
                    feed,
                };
                policy::record(&self.shared.policy, SessionStatus::Running);
                self.events.emit_status(RunState::Running);
                Ok(MeetingHandle {
                    meeting_id: self.id.clone(),
                })
            }
            None => {
                drop(phase);
                feed.close();
                microphone.capture.stop();
                // The chain, the voice and the flusher only fail when a thread cannot start.
                Err(self.refuse(start_failed(PROCESSING_STOPPED)))
            }
        }
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        // After `refuse`, `run` or a stop, this changes nothing.
        self.refuse(IpcError::no_meeting());
    }
}

/// Passes what the chain and the player of one session produce to the webview.
#[derive(Clone)]
struct Forward {
    shared: Weak<Shared>,
    id: String,
    events: Arc<dyn SessionSink>,
    feed: Arc<CaptionFeed>,
}

impl Forward {
    /// Run `act` under the phase lock while this session is the running one.
    /// Every event that `act` sends through `events` except a caption leaves
    /// after the captions that wait in the feed. Says whether `act` ran.
    fn while_running(
        &self,
        act: impl FnOnce(&Arc<LiveChain>, &mut Voice, &dyn SessionSink),
    ) -> bool {
        let Some(shared) = self.shared.upgrade() else {
            return false;
        };
        let mut phase = shared.phase();
        if let Phase::Running {
            id, chain, voice, ..
        } = &mut *phase
        {
            if *id == self.id {
                let ordered = Ordered::new(&self.feed, self.events.as_ref());
                act(chain, voice, &ordered);
                return true;
            }
        }
        false
    }

    /// Run `send` while this session is the running one.
    fn while_current(&self, send: impl FnOnce(&dyn SessionSink)) -> bool {
        self.while_running(|_, _, events| send(events))
    }

    /// The thread that sends a batch when its window ends. It leaves when the
    /// feed closes or the session is no longer the running one.
    fn spawn_flusher(self) -> std::io::Result<()> {
        thread::Builder::new()
            .name("caption-flush".to_string())
            .spawn(move || {
                while self.feed.wait_due() {
                    let sent = self.while_current(|_| {
                        self.feed.flush_due(self.events.as_ref());
                    });
                    if !sent {
                        break;
                    }
                }
            })
            .map(drop)
    }

    fn warn(events: &dyn SessionSink, message: &str) {
        events.emit_banner(BannerEvent {
            kind: BannerKind::Warning,
            message: message.to_string(),
        });
    }

    /// The engine and the player can both stop: a session warns of it once.
    fn warn_voice_stopped(lines: &mut Lines, events: &dyn SessionSink) {
        if lines.first_stop_warning() {
            Self::warn(events, VOICE_STOPPED);
        }
    }

    fn tell_not_spoken(lines: &mut Lines, line: u64, events: &dyn SessionSink) {
        lines.not_spoken(line, || {
            events.emit_voice(voice_event(line, VoiceStatus::NotSpoken, None));
        });
    }

    /// The first sound of a line.
    fn started(&self, line: u64, delay_ms: u64) {
        let mut heard = None;
        self.while_running(|chain, voice, events| {
            let tell = || {
                events.emit_voice(voice_event(line, VoiceStatus::Started, Some(delay_ms)));
            };
            if voice.lines.started(line, tell) {
                heard = Some(Arc::clone(chain));
            }
        });
        // Without the phase lock: this call waits for the chain gate, and a sink
        // call that holds the gate takes the phase lock.
        if let Some(chain) = heard {
            chain.record_voice(delay_ms);
        }
    }

    fn not_spoken(&self, line: u64) {
        self.while_running(|_, voice, events| {
            Self::tell_not_spoken(&mut voice.lines, line, events);
        });
    }

    /// The player closed a lost output. Nothing opens another one.
    fn output_lost(&self) {
        self.while_running(|chain, voice, events| {
            chain.voice_off();
            // The chain reports a line only when it next looks at it, which can
            // be after a running voice call.
            for line in voice.lines.lose() {
                Self::tell_not_spoken(&mut voice.lines, line, events);
            }
            Self::warn(events, HEADPHONES_LOST);
        });
    }
}

impl PlayerReport for Forward {
    fn report(&self, event: PlayerEvent) {
        match event {
            PlayerEvent::Started { line, delay_ms } => self.started(line, delay_ms),
            PlayerEvent::NotSpoken { line } => self.not_spoken(line),
            PlayerEvent::OutputLost => self.output_lost(),
        }
    }

    /// Nothing opens another output, as after a lost one.
    fn crashed(&self, cut: Option<u64>) {
        self.while_running(|chain, voice, events| {
            chain.voice_off();
            let mut unheard = voice.lines.lose();
            unheard.extend(cut);
            for line in unheard {
                Self::tell_not_spoken(&mut voice.lines, line, events);
            }
            Self::warn_voice_stopped(&mut voice.lines, events);
        });
    }
}

impl ChainSink for Forward {
    fn caption(&mut self, caption: Caption) {
        self.while_current(|_| self.feed.caption(&caption, self.events.as_ref()));
    }

    fn latency(&mut self, latency: Latency) {
        self.while_current(|events| {
            events.emit_latency(LatencyEvent {
                p50_ms: wire_ms(latency.source.p50_ms),
                p95_ms: wire_ms(latency.source.p95_ms),
                target: latency.target.map(|target| LatencyTarget {
                    p50_ms: wire_ms(target.p50_ms),
                    p95_ms: wire_ms(target.p95_ms),
                }),
                voice: latency.voice.map(|voice| LatencyVoice {
                    p50_ms: wire_ms(voice.p50_ms),
                    p95_ms: wire_ms(voice.p95_ms),
                }),
            });
        });
    }

    fn translation(&mut self, translation: Translation) {
        self.while_running(|_, voice, events| {
            self.feed.translation(&translation, self.events.as_ref());
            // Under the same lock, and `events` sends the queued captions first,
            // so the English text of a line is on the screen before its voice
            // state.
            if matches!(translation.outcome, TranslationOutcome::Done { .. }) {
                for &state in voice.lines.translated(translation.line_id) {
                    events.emit_voice(voice_event(translation.line_id, state, None));
                }
            }
        });
    }

    fn translation_stopped(&mut self) {
        self.while_current(|events| {
            Self::warn(
                events,
                "Translation stopped. Captions keep running in Vietnamese.",
            );
        });
    }

    fn recognition_failed(&mut self) {
        self.while_current(|events| Self::warn(events, SENTENCE_FAILED));
    }

    fn speech(&mut self, line_id: u64, ended_ms: u64, samples: Vec<f32>) {
        self.while_running(|_, voice, _| voice.speak(line_id, ended_ms, samples));
    }

    fn speech_failed(&mut self, line_id: u64) {
        self.not_spoken(line_id);
    }

    fn voice_stopped(&mut self) {
        self.while_running(|_, voice, events| {
            Self::warn_voice_stopped(&mut voice.lines, events);
        });
    }

    fn ended(&mut self, end: ChainEnd) {
        if let Some(shared) = self.shared.upgrade() {
            shared.end(&self.id, end, self.events.as_ref());
        }
    }
}

/// The number of one load of the main page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageId(u32);

/// One request in the count of waiting start requests.
const ONE_WAITING: u64 = 1 << 32;

/// Managed state of the app: the one session and what it reads.
pub struct Session {
    shared: Arc<Shared>,
}

impl Session {
    pub fn new(
        machine: Box<dyn Machine>,
        models: ModelCheck,
        policy: SharedPolicy,
        clock: Arc<dyn Clock>,
        store: SharedStore,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                machine,
                models,
                engines: EngineCache::default(),
                policy,
                clock,
                store,
                phase: Mutex::default(),
                page: AtomicU32::new(0),
                waiting: AtomicU64::new(0),
                test: TestSlot::default(),
                end_wait: Arc::new(thread::sleep),
            }),
        }
    }

    /// A session whose test phrase ends when `end_wait` returns.
    #[cfg(test)]
    pub(crate) fn with_end_wait(mut self, end_wait: EndWait) -> Self {
        Arc::get_mut(&mut self.shared)
            .expect("a new session is not shared yet")
            .end_wait = end_wait;
        self
    }

    /// True from an accepted Start until the session ends.
    pub fn is_active(&self) -> bool {
        !matches!(*self.shared.phase(), Phase::Idle)
    }

    /// The setup status of this machine, with the model rows of the model check.
    /// Blocks while the launch check or the device probe runs.
    pub fn check_setup(&self) -> SetupStatus {
        self.shared.setup(false).status
    }

    /// The privacy policy as it is now.
    pub fn privacy_policy(&self) -> PrivacyPolicy {
        policy::current(&self.shared.policy)
    }

    /// A start request reached the app: it belongs to the page that is loaded
    /// now, or, while an older request waits, to the page of that one. Runs
    /// where commands arrive, so it takes no lock.
    pub fn start_requested(&self) {
        let loaded = u64::from(self.shared.page.load(Ordering::SeqCst));
        // The closure always gives a value, so the update cannot fail.
        let _ = self
            .shared
            .waiting
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |waiting| {
                Some(if waiting < ONE_WAITING {
                    ONE_WAITING | loaded
                } else {
                    waiting + ONE_WAITING
                })
            });
    }

    /// The command of one waiting request reads its page: the page of the first
    /// waiting request. Commands may read in any order, since the answer is
    /// never newer than the page of a request that waits.
    pub fn take_requested_page(&self) -> PageId {
        let before = self
            .shared
            .waiting
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |waiting| {
                waiting.checked_sub(ONE_WAITING)
            })
            // Without a waiting request the count stays zero.
            .unwrap_or_else(|unchanged| unchanged);
        // The lower half is the page.
        PageId((before % ONE_WAITING) as u32)
    }

    /// A new main page begins to load: the session of the page before it ends,
    /// and a start of that page is refused when it comes to take the session.
    pub fn page_replaced(&self, events: &dyn SessionSink) {
        // Counted before the stop takes the lock: the stop ends a session that
        // was taken first, and a later reservation reads the new number.
        self.shared.page.fetch_add(1, Ordering::SeqCst);
        // Without a session there is nothing to end.
        let _ = self.stop(events);
    }

    /// Start a session for a request of `page`. Blocks until it runs, is refused
    /// or fails. Refusal order: mode, a replaced page, a session that exists,
    /// setup, start checks. `starting` is sent only for a start that passed them
    /// all.
    pub fn start(
        &self,
        args: &StartMeetingArgs,
        meeting_id: String,
        events: Arc<dyn SessionSink>,
        page: PageId,
    ) -> IpcResult<MeetingHandle> {
        if matches!(
            parse_mode(&args.mode)?,
            MeetingMode::Off | MeetingMode::Listen
        ) {
            return Err(IpcError::not_implemented("This mode"));
        }
        let mut start = self.reserve(meeting_id, events, page)?;

        let mut answer = self.shared.setup(true);
        if answer.waited {
            // The answer of a check that skipped the microphone is too old.
            answer = self.shared.setup(true);
        }
        start.check()?;
        if !answer.status.can_start {
            return Err(start.refuse(IpcError::new(
                ErrorCode::SetupIncomplete,
                setup_refusal_message(&answer.status),
            )));
        }
        if let Some(error) = refusal(&failed_checks(args, &DeviceFacts(&answer.devices))) {
            return Err(start.refuse(error));
        }
        start.announce()?;

        let shared = &self.shared;
        let engines = shared
            .engines
            .load(&shared.models, shared.machine.as_ref(), &shared.policy)
            .map_err(|why| start.refuse(start_failed(why.message())))?;
        start.check()?;
        // A worker of an abandoned check may still hold the microphone. This
        // wait holds no lock, so `stop_meeting` is answered while it runs.
        if !shared.machine.probe_idle(PROBE_IDLE_LIMIT) {
            return Err(start.refuse(start_failed(MIC_FAILED)));
        }
        start.check()?;
        let mut microphone = mic_config(&answer.devices)
            .and_then(|config| shared.machine.open_microphone(config).ok())
            .ok_or_else(|| start.refuse(start_failed(MIC_FAILED)))?;
        // The output that the start checks saw, even if the default changed.
        let headphones = default_headphones(&answer.devices)
            .and_then(|name| shared.machine.open_headphones(name).ok());
        let Some(headphones) = headphones else {
            microphone.capture.stop();
            return Err(start.refuse(start_failed(HEADPHONES_FAILED)));
        };
        start.run(microphone, headphones, engines)
    }

    /// Take the one session for a new start of the page that is loaded now.
    fn reserve(
        &self,
        id: String,
        events: Arc<dyn SessionSink>,
        page: PageId,
    ) -> IpcResult<Reservation<'_>> {
        let mut phase = self.shared.phase();
        if page != PageId(self.shared.page.load(Ordering::SeqCst)) {
            // The page that asked is gone, as after a stop.
            return Err(IpcError::no_meeting());
        }
        if !matches!(*phase, Phase::Idle) {
            return Err(IpcError::meeting_running());
        }
        // The test output closes before this session opens the headphones.
        self.shared.test.cut();
        *phase = Phase::Starting { id: id.clone() };
        policy::record(&self.shared.policy, SessionStatus::Preparing);
        drop(phase);
        Ok(Reservation {
            shared: &self.shared,
            id,
            events,
            announced: false,
        })
    }

    /// End the session. Does not wait for a running engine call or load.
    pub fn stop(&self, events: &dyn SessionSink) -> IpcResult<MeetingHandle> {
        let mut phase = self.shared.phase();
        let (meeting_id, chain) = match std::mem::take(&mut *phase) {
            Phase::Idle => return Err(IpcError::no_meeting()),
            Phase::Starting { id } => (id, None),
            Phase::Running {
                id,
                chain,
                mut capture,
                voice,
                feed,
            } => {
                policy::record(&self.shared.policy, SessionStatus::Stopping);
                // Queued captions go out before `idle`, and none follows it.
                feed.flush(events);
                feed.close();
                // First, so that no waiting speech is recognized while the
                // microphone closes.
                chain.cancel();
                // The output is closed before this call returns.
                drop(voice);
                capture.stop();
                (id, Some(chain))
            }
        };
        self.shared.release(&mut phase);
        events.emit_status(RunState::Idle);
        drop(phase);
        if let Some(chain) = chain {
            chain.stop();
        }
        Ok(MeetingHandle { meeting_id })
    }

    /// Speak the test phrase on the default headphones. Returns once it sounds.
    /// Refused while a session exists or another play runs.
    pub fn play_test(&self) -> IpcResult<TestPhrase> {
        let shared = &self.shared;
        let claim = {
            let phase = shared.phase();
            if !matches!(*phase, Phase::Idle) {
                return Err(test_phrase::meeting_running());
            }
            shared.test.claim(shared.clock.now_ms())?
        };
        let parts = Parts {
            machine: shared.machine.as_ref(),
            models: &shared.models,
            policy: &shared.policy,
            clock: &shared.clock,
            end_wait: &shared.end_wait,
        };
        test_phrase::play(claim, &parts)
    }

    /// Muting has no audio path yet: a running meeting answers
    /// `NOT_IMPLEMENTED`, never `Ok`.
    pub fn mute(&self, _args: &SetMuteArgs) -> IpcResult<()> {
        if matches!(*self.shared.phase(), Phase::Running { .. }) {
            Err(IpcError::not_implemented("Muting"))
        } else {
            Err(IpcError::no_meeting())
        }
    }
}

/// The answer of a start whose task panicked.
#[cfg(not(feature = "demo-data"))]
pub(crate) fn start_panicked() -> IpcError {
    start_failed(PROCESSING_STOPPED)
}

fn start_failed(message: &str) -> IpcError {
    IpcError::new(ErrorCode::StartFailed, message)
}

fn voice_event(line: u64, status: VoiceStatus, delay_ms: Option<u64>) -> VoiceEvent {
    VoiceEvent {
        line_id: line_name(line),
        status,
        delay_ms: delay_ms.map(wire_ms),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::TargetStatus;
    use crate::session::testing::{
        memory_store, until, ReleaseOnDrop, Rig, VoiceScript, SENTENCE_SAMPLES,
    };
    use std::thread;

    /// A feed that no session holds: it writes no journal.
    fn idle_feed(id: &str) -> Arc<CaptionFeed> {
        Arc::new(CaptionFeed::new(
            id,
            Box::new(StoreLog::new(None)),
            Arc::new(MonotonicClock::default()),
        ))
    }

    #[test]
    fn an_event_goes_out_only_while_its_session_runs() {
        let rig = Rig::new();
        let warn = |id: &str| {
            let mut sink = Forward {
                shared: Arc::downgrade(&rig.session.shared),
                id: id.to_string(),
                events: Arc::new(rig.events.clone()),
                feed: idle_feed(id),
            };
            sink.recognition_failed();
        };
        let warnings = || rig.events.banners().len();

        warn("m1");
        assert_eq!(warnings(), 0, "without a session");
        rig.fake.load_gate.hold();
        thread::scope(|scope| {
            let held = scope.spawn(|| rig.start());
            rig.fake.load_gate.wait_for_arrival(1);
            warn("m1");
            assert_eq!(warnings(), 0, "while its session is starting");
            rig.fake.load_gate.release();
            held.join().unwrap().unwrap();
        });
        warn("another");
        assert_eq!(warnings(), 0, "of another session");
        warn("m1");
        assert_eq!(warnings(), 1, "of the running session");
    }

    #[test]
    fn stop_sends_the_queued_captions_before_idle_and_nothing_follows() {
        let rig = Rig::new();
        rig.start().unwrap();
        let feed = match &*rig.session.shared.phase() {
            Phase::Running { feed, .. } => Arc::clone(feed),
            _ => panic!("the session does not run"),
        };
        // Queued in a window of 50 ms: only the stop can send it before `idle`.
        feed.caption(
            &Caption {
                line_id: 9_001,
                text: "queued".to_string(),
                delay_ms: 0,
            },
            &rig.events,
        );
        assert!(rig.events.captions().is_empty());
        rig.stop().unwrap();

        let kinds: Vec<&str> = rig
            .events
            .all()
            .iter()
            .map(|sent| match sent {
                crate::session::testing::Sent::Caption(_) => "caption",
                crate::session::testing::Sent::Status(RunState::Idle) => "idle",
                _ => "other",
            })
            .collect();
        let caption = kinds.iter().position(|k| *k == "caption").unwrap();
        let idle = kinds.iter().position(|k| *k == "idle").unwrap();
        assert!(caption < idle, "{kinds:?}");
        assert_eq!(
            kinds.last(),
            Some(&"idle"),
            "nothing follows the stop: {kinds:?}"
        );

        let mut old = Forward {
            shared: Arc::downgrade(&rig.session.shared),
            id: "m1".to_string(),
            events: Arc::new(rig.events.clone()),
            feed,
        };
        let before = rig.events.all();
        old.caption(Caption {
            line_id: 9_002,
            text: "late".to_string(),
            delay_ms: 0,
        });
        thread::sleep(Duration::from_millis(120));
        assert_eq!(rig.events.all(), before);
    }

    #[test]
    fn a_chain_result_after_stop_writes_no_journal_row() {
        let store = memory_store();
        let rig = Rig::with_store(Some(Arc::clone(&store)));
        rig.start().unwrap();
        let feed = match &*rig.session.shared.phase() {
            Phase::Running { feed, .. } => Arc::clone(feed),
            _ => panic!("the session does not run"),
        };
        let mut old = Forward {
            shared: Arc::downgrade(&rig.session.shared),
            id: "m1".to_string(),
            events: Arc::new(rig.events.clone()),
            feed,
        };
        let line = |line_id| Caption {
            line_id,
            text: "một câu".to_string(),
            delay_ms: 0,
        };
        let rows = || store.lock().unwrap().journal().load("m1").unwrap().len();
        old.caption(line(9_001));
        assert_eq!(rows(), 1, "a running session journals its line");
        rig.stop().unwrap();
        let before = rig.events.all();

        old.caption(line(9_002));
        // The line is known and has no translation yet: only the stop rules it out.
        old.translation(Translation {
            line_id: 9_001,
            source_text: "một câu".to_string(),
            source_delay_ms: 0,
            outcome: TranslationOutcome::Failed,
        });

        assert_eq!(rows(), 1, "no row after the stop");
        assert_eq!(rig.events.all(), before, "and no event");
    }

    /// The lines with an English text, in the order they got it.
    fn english_lines(rig: &Rig) -> Vec<String> {
        rig.events
            .captions()
            .into_iter()
            .filter(|caption| caption.target_status == TargetStatus::Done)
            .map(|caption| caption.line_id)
            .collect()
    }

    #[test]
    fn a_late_voice_result_never_reaches_the_next_session() {
        let rig = Rig::new();
        let _release = ReleaseOnDrop(&rig.fake.voice.hold);
        rig.fake.voice.script.lock().unwrap().extend([
            VoiceScript::Sound(vec![0.9; SENTENCE_SAMPLES]),
            VoiceScript::Sound(vec![0.1; SENTENCE_SAMPLES]),
        ]);
        rig.fake.voice.hold.hold();
        let english = |microphone: usize| {
            rig.fake.feed(microphone).utterance();
            until("the English line", || {
                english_lines(&rig).len() > microphone
            });
            english_lines(&rig).remove(microphone)
        };
        rig.start().unwrap();
        let old_line = english(0);
        rig.fake.voice.hold.wait_for_arrival(1);
        rig.stop().unwrap();
        rig.start().unwrap();
        let new_line = english(1);
        // The old call returns, then the call of the new session runs.
        rig.fake.voice.hold.release();
        let output = rig.fake.headphones(1);
        until("the new voice", || {
            output.written().len() >= SENTENCE_SAMPLES
        });
        assert_eq!(output.written(), vec![0.1; SENTENCE_SAMPLES]);
        assert!(rig.fake.headphones(0).written().is_empty());
        assert_eq!(
            rig.events.voice_of(&old_line),
            [(VoiceStatus::Pending, None)]
        );

        // The chain drops a late result by itself. The shell refuses it too.
        let mut old = Forward {
            shared: Arc::downgrade(&rig.session.shared),
            id: "m1".to_string(),
            events: Arc::new(rig.events.clone()),
            feed: idle_feed("m1"),
        };
        let line: u64 = new_line.strip_prefix("line-").unwrap().parse().unwrap();
        let before = rig.events.all();
        old.speech(line + 1_000, 0, vec![0.9; SENTENCE_SAMPLES]);
        old.speech_failed(line);
        old.voice_stopped();
        old.translation(Translation {
            line_id: line + 1_001,
            source_text: "text".to_string(),
            source_delay_ms: 0,
            outcome: TranslationOutcome::Done {
                text: "late".to_string(),
                delay_ms: 0,
            },
        });
        assert_eq!(rig.events.all(), before);
        // A sound that got through would follow the sentence that plays.
        output.take_all();
        let seen = output.looks();
        until("the player ticks", || output.looks() >= seen + 3);
        assert_eq!(output.written(), vec![0.1; SENTENCE_SAMPLES]);
    }
}
