//! The test phrase of the Setup screen (TASK-289): one fixed English sentence,
//! spoken by the English voice alone on the default headphones.
//!
//! A play claims the test slot under the phase lock, so it never runs beside a
//! session. It loads the voice, makes the sound and reads the devices without a
//! lock. It opens the headphones while it holds the slot lock, so a Start that
//! takes the slot (`TestSlot::cut`) waits for the open and then closes that
//! output before its own session opens the headphones. A timer thread closes the
//! output after the phrase. A play that comes after the answered length closes
//! the old output itself, so the timer thread may run late. The output is closed
//! while the slot lock is held, so nobody finds the slot free while the test
//! output is still open. Lock order: phase, then the test slot.

use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use audio_io::{default_headphones, SENTENCE_SAMPLE_RATE};
use engine_host::live_chain::Clock;
use engine_host::registry::EngineRegistry;
use meeting_core::protocol::Language;
use model_store::PackCheck;
use playback::PlayerEvent;

use crate::ipc::{ErrorCode, IpcError, IpcResult, TestPhrase};
use crate::session::machine::Machine;
use crate::session::model_check::ModelCheck;
use crate::session::policy::{self, SharedPolicy};
use crate::session::voice::{self, PlayerReport, Voice};

/// The sentence, fixed in code (owner decision G1).
pub(super) const PHRASE: &str =
    "This is the Interlo test voice. If you can hear this, your headphones are ready.";
/// The name of the thread that closes the output after the phrase.
const END_THREAD: &str = "test-phrase-end";
/// How long the output stays open after the last sample of the phrase, so the
/// device plays what it has taken. Part of the answer's `durationMs`, so the
/// screen offers the next play only once the shell accepts it.
pub(super) const END_MARGIN: Duration = Duration::from_millis(500);

const MEETING_RUNNING: &str = "A meeting is running.";
const ALREADY_PLAYING: &str = "The test phrase is already playing.";
const FILE_FAILED: &str = "A model file failed its check.";
const VOICE_FAILED: &str = "The English voice could not be loaded.";
const NO_HEADPHONES: &str = "No headphones detected. Connect headphones, then press Re-check.";
const HEADPHONES_FAILED: &str = "The headphone output could not be opened.";
/// The `details` of a headphone refusal.
const HEADPHONES: &str = "headphones";
/// The line number of the phrase on its own player.
const LINE: u64 = 0;
/// The log code of a player thread that stopped.
const PLAYER_STOPPED: &str = "player stopped";

#[derive(Default)]
enum Slot {
    #[default]
    Empty,
    /// A play that holds no output yet.
    Loading(u64),
    /// Dropping the voice closes the output. `ends_ms` is the clock time when
    /// the answered length is over.
    Playing {
        play: u64,
        ends_ms: u64,
        _voice: Voice,
    },
}

#[derive(Default)]
struct State {
    slot: Slot,
    /// The number of the last play.
    last: u64,
}

/// The one test play of the app.
#[derive(Default, Clone)]
pub(super) struct TestSlot(Arc<Mutex<State>>);

impl TestSlot {
    /// Every change is one assignment, so a poisoned lock is still safe to use.
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Take the slot for a new play at clock time `now_ms`. The caller holds
    /// the phase lock and has seen no session. A play whose answered length is
    /// over gives way: its output closes here.
    pub(super) fn claim(&self, now_ms: u64) -> IpcResult<Claim> {
        let mut state = self.state();
        let free = match state.slot {
            Slot::Empty => true,
            Slot::Loading(_) => false,
            Slot::Playing { ends_ms, .. } => now_ms >= ends_ms,
        };
        if !free {
            return Err(IpcError::invalid_input(ALREADY_PLAYING));
        }
        state.last += 1;
        let play = state.last;
        state.slot = Slot::Loading(play);
        Ok(Claim {
            slot: self.clone(),
            play,
            armed: true,
        })
    }

    /// A Start takes the slot. The test output is closed when this returns.
    pub(super) fn cut(&self) {
        self.state().slot = Slot::Empty;
    }

    /// End play `play_id`, if it still holds the slot. Its output is closed
    /// before the slot is free.
    fn finish(&self, play_id: u64) {
        let mut state = self.state();
        let current = match &state.slot {
            Slot::Loading(id) | Slot::Playing { play: id, .. } => *id == play_id,
            Slot::Empty => false,
        };
        if current {
            state.slot = Slot::Empty;
        }
    }
}

/// A claimed slot. Dropped before the phrase sounds, it frees the slot, also
/// on a panic.
pub(super) struct Claim {
    slot: TestSlot,
    play: u64,
    /// False once the phrase sounds: the timer frees the slot then.
    armed: bool,
}

impl Drop for Claim {
    fn drop(&mut self) {
        if self.armed {
            self.slot.finish(self.play);
        }
    }
}

/// The player of the test. The answer has gone before the phrase sounds and the
/// timer ends the play, so a failure has no screen to go to: it goes to the log
/// as a fixed code, never with the phrase.
struct Logged;

impl PlayerReport for Logged {
    fn report(&self, event: PlayerEvent) {
        if let Some(code) = failure_code(&event) {
            log_failure(code);
        }
    }

    fn crashed(&self, _cut: Option<u64>) {
        log_failure(PLAYER_STOPPED);
    }
}

/// The log code of a player event that means the phrase was not heard whole.
pub(super) fn failure_code(event: &PlayerEvent) -> Option<&'static str> {
    match event {
        PlayerEvent::Started { .. } => None,
        PlayerEvent::NotSpoken { .. } => Some("not spoken"),
        PlayerEvent::OutputLost => Some("output lost"),
    }
}

fn log_failure(code: &str) {
    eprintln!("test phrase: {code}");
}

/// Waits on the timer thread until the play ends: `thread::sleep` in the app.
pub(super) type EndWait = Arc<dyn Fn(Duration) + Send + Sync>;

/// What a play reads and opens.
pub(super) struct Parts<'a> {
    pub machine: &'a dyn Machine,
    pub models: &'a ModelCheck,
    pub policy: &'a SharedPolicy,
    pub clock: &'a Arc<dyn Clock>,
    pub end_wait: &'a EndWait,
}

/// The refusal of a play during a session.
pub(super) fn meeting_running() -> IpcError {
    IpcError::new(ErrorCode::MeetingRunning, MEETING_RUNNING)
}

/// Speak the phrase for `claim`. Returns once the player has it. Refusal
/// order after the claim: the voice pack, the voice, the devices, the open.
pub(super) fn play(mut claim: Claim, parts: &Parts<'_>) -> IpcResult<TestPhrase> {
    let samples = make_phrase(parts.machine, parts.models, parts.policy)?;
    let devices = parts
        .machine
        .output_devices()
        .map_err(|_| no_headphones())?;
    let name = default_headphones(&devices).ok_or_else(no_headphones)?;
    let length = Duration::from_millis(sound_ms(samples.len())) + END_MARGIN;

    let mut state = claim.slot.state();
    if !matches!(state.slot, Slot::Loading(id) if id == claim.play) {
        // A Start took the slot while the voice loaded.
        return Err(meeting_running());
    }
    let headphones = parts
        .machine
        .open_headphones(name)
        .map_err(|_| headphones_failed())?;
    let speaker = voice::start(headphones, Arc::clone(parts.clock), Logged)
        .map_err(|_| headphones_failed())?;
    let ender = claim.slot.clone();
    let play_id = claim.play;
    let end_wait = Arc::clone(parts.end_wait);
    thread::Builder::new()
        .name(END_THREAD.to_string())
        .spawn(move || {
            end_wait(length);
            ender.finish(play_id);
        })
        .map_err(|_| headphones_failed())?;
    let now_ms = parts.clock.now_ms();
    speaker.speak(LINE, now_ms, samples);
    state.slot = Slot::Playing {
        play: play_id,
        ends_ms: now_ms.saturating_add(duration_ms(length)),
        _voice: speaker,
    };
    drop(state);
    claim.armed = false;
    Ok(TestPhrase {
        duration_ms: u32::try_from(duration_ms(length)).unwrap_or(u32::MAX),
    })
}

fn duration_ms(length: Duration) -> u64 {
    u64::try_from(length.as_millis()).unwrap_or(u64::MAX)
}

/// The sound of the phrase from the voice pack alone. The privacy policy
/// admits the voice when it enters its registry and again when it speaks.
fn make_phrase(
    machine: &dyn Machine,
    models: &ModelCheck,
    policy: &SharedPolicy,
) -> IpcResult<Vec<f32>> {
    if models.check_again("voice") != PackCheck::Ok {
        return Err(model_error(FILE_FAILED));
    }
    let folder = models.folder().ok_or_else(|| model_error(FILE_FAILED))?;
    // A voice that panics fails like one that cannot load.
    panic::catch_unwind(AssertUnwindSafe(|| speak(machine, folder, policy)))
        .ok()
        .flatten()
        .filter(|samples| !samples.is_empty())
        .ok_or_else(voice_failed)
}

fn speak(machine: &dyn Machine, folder: &Path, policy: &SharedPolicy) -> Option<Vec<f32>> {
    let mut registry = EngineRegistry::new();
    let engine = machine.voice(folder).ok()?;
    registry
        .set_synthesizer(engine, &policy::current(policy))
        .ok()?;
    registry
        .get_synthesizer(&policy::current(policy))
        .ok()?
        .synthesize(PHRASE, Language::En)
        .ok()
}

/// How long `samples` sound at the rate of the player.
fn sound_ms(samples: usize) -> u64 {
    (samples as u64 * 1_000).div_ceil(u64::from(SENTENCE_SAMPLE_RATE))
}

/// The refusal of a voice that cannot load or speak, also of a play that
/// panicked.
pub(crate) fn voice_failed() -> IpcError {
    model_error(VOICE_FAILED)
}

fn model_error(message: &str) -> IpcError {
    IpcError::new(ErrorCode::ModelError, message)
}

fn no_headphones() -> IpcError {
    IpcError::start_check_failed(NO_HEADPHONES, vec![HEADPHONES.to_string()])
}

fn headphones_failed() -> IpcError {
    IpcError::start_check_failed(HEADPHONES_FAILED, vec![HEADPHONES.to_string()])
}
