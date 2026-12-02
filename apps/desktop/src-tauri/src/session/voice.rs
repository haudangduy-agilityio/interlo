//! The voice of one session on the headphones.
//!
//! The engine hands a made sentence over on its own thread, which must not
//! wait: the sentence goes into a channel. The player thread moves playback on
//! every few milliseconds and reports what became of each line. A report can
//! take the chain gate and the phase lock, so the holder of the phase lock
//! closes the output and never joins that thread. A panic on the player thread,
//! also one inside a report, closes the output and is reported once.

use std::collections::BTreeSet;
use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use audio_io::{AudioOutput, ListeningOutput, OutputError};
use engine_host::live_chain::Clock;
use playback::{OutputCloser, PlayerEvent, VoicePlayer};

use crate::events::VoiceStatus;

/// The name of the player thread.
pub(super) const PLAYER_THREAD: &str = "live-player";
/// How often the player moves playback on.
pub(super) const TICK: Duration = Duration::from_millis(5);

/// How far the output got, in frames. Read after a panic of the player, which
/// reports no end of a sentence.
#[derive(Debug, Default)]
struct Progress {
    /// The frame that ends the sentence of the last write.
    sentence_end: AtomicU64,
    /// Frames the output had taken at the last reading.
    taken: AtomicU64,
}

/// The opened headphones, as the player takes them.
struct Output {
    headphones: Box<dyn ListeningOutput>,
    /// Frames the headphones accepted.
    accepted: u64,
    progress: Arc<Progress>,
}

impl Drop for Output {
    /// The headphones may have taken more since the last poll. This reading is
    /// made while they are still open, and it decides what a crash cut.
    fn drop(&mut self) {
        self.frames_taken();
    }
}

impl AudioOutput for Output {
    fn write_frames(&mut self, frames: &[f32]) -> Result<usize, OutputError> {
        // The player offers the whole rest of one sentence.
        let end = self.accepted + frames.len() as u64;
        self.progress.sentence_end.store(end, Ordering::Relaxed);
        let written = self.headphones.write_frames(frames)?;
        self.accepted += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> Result<(), OutputError> {
        self.headphones.flush()
    }
}

impl ListeningOutput for Output {
    fn sample_rate(&self) -> u32 {
        self.headphones.sample_rate()
    }

    fn frames_taken(&self) -> u64 {
        let taken = self.headphones.frames_taken();
        self.progress.taken.store(taken, Ordering::Relaxed);
        taken
    }

    fn silent_frames(&self) -> u64 {
        self.headphones.silent_frames()
    }

    fn failed(&self) -> bool {
        self.headphones.failed()
    }
}

/// A made sentence on its way to the player.
struct Sentence {
    line: u64,
    ended_ms: u64,
    samples: Vec<f32>,
}

/// Takes what the player reports. Called on the player thread.
pub(super) trait PlayerReport: Send + 'static {
    fn report(&self, event: PlayerEvent);

    /// The player panicked and its output is closed. `cut` is the line whose
    /// sentence had its first sound and not its end.
    fn crashed(&self, cut: Option<u64>);
}

/// What the screen was told about the voice of the lines that can still change.
/// A line moves on only once the screen was told, so a panic during that call
/// leaves the line to the report of the panic.
#[derive(Debug, Default)]
pub(super) struct Lines {
    /// Lines with an English text and no first sound.
    waiting: BTreeSet<u64>,
    /// The line of the last first sound. A lost output can still cut it.
    playing: Option<u64>,
    /// The output is gone: no line will sound.
    lost: bool,
    /// A warning said that the voice stopped.
    warned_stopped: bool,
}

impl Lines {
    /// The line has an English text. Gives what to tell the screen now.
    pub(super) fn translated(&mut self, line: u64) -> &'static [VoiceStatus] {
        if self.lost {
            &[VoiceStatus::Pending, VoiceStatus::NotSpoken]
        } else {
            self.waiting.insert(line);
            &[VoiceStatus::Pending]
        }
    }

    /// Runs `tell` and gives true when the first sound of the line is news.
    pub(super) fn started(&mut self, line: u64, tell: impl FnOnce()) -> bool {
        let news = self.waiting.contains(&line);
        if news {
            tell();
            self.waiting.remove(&line);
            self.playing = Some(line);
        }
        news
    }

    /// Runs `tell` when it is news that the line is not spoken.
    pub(super) fn not_spoken(&mut self, line: u64, tell: impl FnOnce()) {
        if self.waiting.contains(&line) || self.playing == Some(line) {
            tell();
            self.waiting.remove(&line);
            self.playing.take_if(|playing| *playing == line);
        }
    }

    /// The output is gone. Gives the lines that had no sound yet; each stays one
    /// of them until `not_spoken` takes it.
    pub(super) fn lose(&mut self) -> BTreeSet<u64> {
        self.lost = true;
        self.waiting.clone()
    }

    /// True at the first call: a session warns once that its voice stopped.
    pub(super) fn first_stop_warning(&mut self) -> bool {
        !std::mem::replace(&mut self.warned_stopped, true)
    }
}

/// The voice of the running session. Dropping it closes the output.
pub(super) struct Voice {
    sentences: Sender<Sentence>,
    output: OutputCloser<Output>,
    pub(super) lines: Lines,
}

impl Voice {
    /// Hand a made sentence to the player. Does not wait.
    pub(super) fn speak(&self, line: u64, ended_ms: u64, samples: Vec<f32>) {
        let sentence = Sentence {
            line,
            ended_ms,
            samples,
        };
        // The player thread outlives the sender unless it panicked.
        let _ = self.sentences.send(sentence);
    }
}

impl Drop for Voice {
    fn drop(&mut self) {
        // The output is gone when this returns, also while the player thread
        // still runs.
        self.output.close();
    }
}

/// Start the player thread on the opened headphones. `clock` is the clock of
/// the chain: the delay of a sentence counts from its end of speech.
pub(super) fn start(
    headphones: Box<dyn ListeningOutput>,
    clock: Arc<dyn Clock>,
    report: impl PlayerReport,
) -> io::Result<Voice> {
    let progress = Arc::new(Progress::default());
    let player = VoicePlayer::new(Output {
        headphones,
        accepted: 0,
        progress: Arc::clone(&progress),
    });
    let output = player.closer();
    let (sentences, made) = mpsc::channel();
    thread::Builder::new()
        .name(PLAYER_THREAD.to_string())
        .spawn(move || run(player, &made, clock.as_ref(), &report, &progress))?;
    Ok(Voice {
        sentences,
        output,
        lines: Lines::default(),
    })
}

/// A line with a first sound, and the frame that ends its sentence.
type Sounding = (u64, u64);

/// The player thread. A panic ends the voice of the session, not the app.
fn run(
    mut player: VoicePlayer<Output>,
    made: &Receiver<Sentence>,
    clock: &dyn Clock,
    report: &impl PlayerReport,
    progress: &Progress,
) {
    let mut sounding = None;
    let played = panic::catch_unwind(AssertUnwindSafe(|| {
        play(&mut player, made, clock, report, progress, &mut sounding);
    }));
    if played.is_err() {
        // First, so that nothing more sounds, whatever happens to the report.
        player.close();
        let taken = progress.taken.load(Ordering::Relaxed);
        let cut = sounding.filter(|&(_, end)| taken < end);
        report.crashed(cut.map(|(line, _)| line));
    }
}

/// Until the session drops its voice.
fn play(
    player: &mut VoicePlayer<Output>,
    made: &Receiver<Sentence>,
    clock: &dyn Clock,
    report: &impl PlayerReport,
    progress: &Progress,
    sounding: &mut Option<Sounding>,
) {
    loop {
        match made.recv_timeout(TICK) {
            Ok(sentence) => player.add(sentence.line, sentence.ended_ms, sentence.samples),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        // Read before the tick: the first sound that this tick reports is of
        // the sentence written last, while the tick may write the next one.
        let end = progress.sentence_end.load(Ordering::Relaxed);
        for event in player.tick(clock.now_ms()) {
            if let PlayerEvent::Started { line, .. } = event {
                *sounding = Some((line, end));
            }
            report.report(event);
        }
    }
}
