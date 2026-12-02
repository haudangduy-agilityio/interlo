//! The voice player: speaks the sentences of the playback queue on a listening
//! output (SL-03).
//!
//! CONTROL SIDE ONLY. The player has no thread and no clock: one caller thread
//! adds sentences and calls `tick` every few milliseconds with its own time. A
//! sentence starts once the output took the whole sentence before it. Its
//! output audio is the speed that the queue gives then, the rate of the device
//! and the level limit, in this order. From the first sound of a sentence on,
//! each tick that it plays prepares one step of the speed-up of the next one.

use crate::queue::{Direction, PlaybackQueue, Segment, MAX_SPEED_FACTOR};
use crate::speed_up::SpeedUpJob;
use audio_io::{resample_sentence, ListeningOutput, SENTENCE_SAMPLE_RATE};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The output is lost when it takes no sample for this long while it has audio
/// to take.
const STALLED_OUTPUT_MS: u64 = 5_000;
/// Blocks of sped-up audio, 15 ms each, that one tick prepares ahead (starting
/// value). The step has to stay far below the audio the output holds ahead of
/// the device.
const AHEAD_BLOCKS_PER_TICK: usize = 8;

/// What the player reports from one tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayerEvent {
    /// The output took the first sample of the line. `delay_ms` counts from
    /// the end of speech of the line to the tick that saw it.
    Started { line: u64, delay_ms: u64 },
    /// The line will not be spoken, or a lost output cut its voice.
    NotSpoken { line: u64 },
    /// The output is gone. Reported once; the player has closed it.
    OutputLost,
}

/// A sentence behind the playing one.
struct Waiting {
    line: u64,
    ended_ms: u64,
    made: Vec<f32>,
    /// The sped-up version, prepared while the sentence before plays.
    ahead: Option<SpeedUpJob>,
}

/// The sentence the output is taking.
struct Playing {
    segment_id: String,
    line: u64,
    ended_ms: u64,
    audio: Vec<f32>,
    /// Frames of the audio that the output accepted.
    accepted: usize,
    /// Frames the output had taken when this sentence became due.
    first_frame: u64,
    /// Whether the output took a frame of it.
    started: bool,
    /// Frames the output had taken at the last tick that saw one more, and the
    /// time of that tick.
    taken: u64,
    taken_ms: u64,
}

/// The output as the player and its closer share it. The lock is held only
/// around calls to the output, so a close never waits for the work on a
/// sentence.
type SharedSlot<O> = Arc<Mutex<Slot<O>>>;

enum Slot<O> {
    Open(O),
    /// The player gave the output up as gone.
    Lost,
    Closed,
}

/// What one tick reads from the open output.
struct Seen {
    taken: u64,
    failed: bool,
    rate: u32,
}

/// Closes the output of a player from another thread.
pub struct OutputCloser<O> {
    slot: SharedSlot<O>,
}

impl<O> OutputCloser<O> {
    /// The output is dropped before this returns, so nothing more reaches it.
    /// The player reports nothing from then on and drops its sentences at its
    /// next tick. A tick that runs at the same time can still return events,
    /// which the caller has to discard.
    pub fn close(&self) {
        // The old value drops while the lock is held, so a second close waits
        // for the first.
        *lock(&self.slot) = Slot::Closed;
    }
}

/// Speaks the added sentences on one output.
pub struct VoicePlayer<O: ListeningOutput> {
    slot: SharedSlot<O>,
    queue: PlaybackQueue,
    /// The sentences behind the playing one, in queue order.
    waiting: VecDeque<Waiting>,
    playing: Option<Playing>,
    /// Lines to report as not spoken at the next tick.
    refused: Vec<u64>,
}

impl<O: ListeningOutput> VoicePlayer<O> {
    /// The player must be the only writer of `output`.
    pub fn new(output: O) -> Self {
        Self {
            slot: Arc::new(Mutex::new(Slot::Open(output))),
            queue: PlaybackQueue::new(),
            waiting: VecDeque::new(),
            playing: None,
            refused: Vec::new(),
        }
    }

    /// A handle that closes the output while another thread owns the player.
    pub fn closer(&self) -> OutputCloser<O> {
        OutputCloser {
            slot: Arc::clone(&self.slot),
        }
    }

    /// Closes the output and drops every sentence.
    pub fn close(&mut self) {
        self.closer().close();
        self.discard();
    }

    /// Voice audio samples the player holds now: made, prepared and output
    /// audio.
    pub fn held_samples(&self) -> usize {
        let playing = self.playing.as_ref().map_or(0, |p| p.audio.len());
        let waiting: usize = self
            .waiting
            .iter()
            .map(|w| w.made.len() + w.ahead.as_ref().map_or(0, SpeedUpJob::held_samples))
            .sum();
        playing + waiting
    }

    /// Adds the made audio of a line, mono at `SENTENCE_SAMPLE_RATE`. Lines
    /// are spoken in the order of these calls, each one once. `ended_ms` is the
    /// end of speech of the line on the clock of `tick`. A closed player
    /// ignores the call.
    pub fn add(&mut self, line: u64, ended_ms: u64, samples: Vec<f32>) {
        let lost = match *lock(&self.slot) {
            Slot::Open(_) => false,
            Slot::Lost => true,
            Slot::Closed => return,
        };
        let segment = Segment {
            segment_id: line.to_string(),
            direction: Direction::Outgoing,
            samples_len_ms: length_ms(&samples),
        };
        match self.queue.enqueue(segment) {
            Ok(true) if lost => self.refused.push(line),
            Ok(true) => self.waiting.push_back(Waiting {
                line,
                ended_ms,
                made: samples,
                ahead: None,
            }),
            // The line is queued or was spoken: it is spoken once.
            Ok(false) => {}
            Err(_) => self.refused.push(line),
        }
    }

    /// Moves playback on and returns what happened, in order. Nothing of the
    /// player happens between two calls.
    pub fn tick(&mut self, now_ms: u64) -> Vec<PlayerEvent> {
        let mut events: Vec<_> = self.refused.drain(..).map(not_spoken).collect();
        if let Some(seen) = self.look() {
            self.speak(now_ms, &seen, &mut events);
        }
        // A close can come from another thread at any time, also during this
        // tick.
        if matches!(*lock(&self.slot), Slot::Closed) {
            self.discard();
            events.clear();
        }
        events
    }

    /// `None` once the output is lost or closed.
    fn look(&self) -> Option<Seen> {
        match &*lock(&self.slot) {
            Slot::Open(output) => Some(Seen {
                taken: output.frames_taken(),
                failed: output.failed(),
                rate: output.sample_rate(),
            }),
            Slot::Lost | Slot::Closed => None,
        }
    }

    fn speak(&mut self, now_ms: u64, seen: &Seen, events: &mut Vec<PlayerEvent>) {
        // First what the device took, so a sentence that ended before the loss
        // was seen stays spoken.
        self.follow(now_ms, seen.taken, events);
        if seen.failed || self.is_stalled(now_ms) {
            self.lose(events);
            return;
        }
        if self.playing.is_none() {
            self.start_next(now_ms, seen, events);
            self.write();
        } else {
            self.write();
            self.prepare_ahead();
        }
    }

    /// One step of the speed-up of the next sentence. It does not touch the
    /// output, so a close never waits for it. No step runs before the first
    /// sound of the playing sentence: a step can take longer than the lag that
    /// the reported delay allows.
    fn prepare_ahead(&mut self) {
        if !self.playing.as_ref().is_some_and(|playing| playing.started) {
            return;
        }
        let Some(next) = self.waiting.front_mut() else {
            return;
        };
        if next.ahead.is_none() {
            next.ahead = SpeedUpJob::new(&next.made, SENTENCE_SAMPLE_RATE, MAX_SPEED_FACTOR);
        }
        if let Some(job) = next.ahead.as_mut() {
            job.advance(AHEAD_BLOCKS_PER_TICK);
        }
    }

    fn discard(&mut self) {
        self.playing = None;
        self.waiting.clear();
        self.refused.clear();
    }

    /// Closes the output and gives up the playing sentence and all waiting
    /// ones.
    fn lose(&mut self, events: &mut Vec<PlayerEvent>) {
        {
            let mut slot = lock(&self.slot);
            if matches!(*slot, Slot::Open(_)) {
                *slot = Slot::Lost;
            }
        }
        events.push(PlayerEvent::OutputLost);
        let playing = self.playing.take().map(|playing| playing.line);
        let waiting = self.waiting.drain(..).map(|waiting| waiting.line);
        events.extend(playing.into_iter().chain(waiting).map(not_spoken));
    }

    /// Reports the first sound of the playing sentence, and ends the sentence
    /// once the output took its last frame.
    fn follow(&mut self, now_ms: u64, taken: u64, events: &mut Vec<PlayerEvent>) {
        let Some(playing) = self.playing.as_mut() else {
            return;
        };
        if taken > playing.taken {
            playing.taken = taken;
            playing.taken_ms = now_ms;
        }
        if !playing.started && taken > playing.first_frame {
            playing.started = true;
            events.push(PlayerEvent::Started {
                line: playing.line,
                delay_ms: now_ms.saturating_sub(playing.ended_ms),
            });
        }
        if taken >= playing.first_frame + playing.audio.len() as u64 {
            if let Some(ended) = self.playing.take() {
                self.mark_played(&ended.segment_id);
            }
        }
    }

    fn is_stalled(&self, now_ms: u64) -> bool {
        self.playing
            .as_ref()
            .is_some_and(|playing| now_ms.saturating_sub(playing.taken_ms) >= STALLED_OUTPUT_MS)
    }

    /// Makes the next sentence that has output audio the playing one. A
    /// sentence without it is not spoken.
    fn start_next(&mut self, now_ms: u64, seen: &Seen, events: &mut Vec<PlayerEvent>) {
        while let Some((segment_id, next)) = self.take_next() {
            let speed = self.queue.current_speed();
            let audio = output_audio(next.made, next.ahead, speed, seen.rate);
            if audio.is_empty() {
                self.mark_played(&segment_id);
                events.push(not_spoken(next.line));
                continue;
            }
            self.playing = Some(Playing {
                segment_id,
                line: next.line,
                ended_ms: next.ended_ms,
                audio,
                accepted: 0,
                first_frame: seen.taken,
                started: false,
                taken: seen.taken,
                taken_ms: now_ms,
            });
            return;
        }
    }

    /// The queue id and the audio of the sentence that is next in order.
    fn take_next(&mut self) -> Option<(String, Waiting)> {
        let segment_id = self.queue.peek_next()?.segment_id.clone();
        Some((segment_id, self.waiting.pop_front()?))
    }

    /// Takes the sentence off the front of the queue.
    fn mark_played(&mut self, segment_id: &str) {
        let marked = self.queue.mark_played(segment_id);
        debug_assert!(marked.is_ok(), "only the front sentence leaves the queue");
    }

    /// Offers the rest of the playing sentence. An output that is full or
    /// refuses the write is asked again at the next tick.
    fn write(&mut self) {
        let Some(playing) = self.playing.as_mut() else {
            return;
        };
        let rest = &playing.audio[playing.accepted..];
        if rest.is_empty() {
            return;
        }
        if let Slot::Open(output) = &mut *lock(&self.slot) {
            playing.accepted += output.write_frames(rest).unwrap_or(0);
        }
    }
}

/// The output audio of a sentence: the speed, then the rate of the device,
/// then the level limit. Empty when there is no sound or the rate is refused.
/// `ahead` is the version at `MAX_SPEED_FACTOR`, the one speed above 1.0 that
/// the queue gives; at speed 1.0 it is dropped.
fn output_audio(made: Vec<f32>, ahead: Option<SpeedUpJob>, speed: f32, rate: u32) -> Vec<f32> {
    let sped = if speed > 1.0 {
        ahead
            .or_else(|| SpeedUpJob::new(&made, SENTENCE_SAMPLE_RATE, speed))
            .and_then(SpeedUpJob::finish)
    } else {
        None
    };
    let mut audio = resample_sentence(sped.as_deref().unwrap_or(&made), rate).unwrap_or_default();
    limit_level(&mut audio);
    audio
}

/// Turns the whole sentence down when a sample is above full scale, so that the
/// largest one is at full scale.
fn limit_level(audio: &mut [f32]) {
    let peak = audio.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()));
    if peak > 1.0 {
        // A division, so the peak itself lands exactly on full scale.
        audio.iter_mut().for_each(|s| *s /= peak);
    }
}

fn lock<O>(slot: &Mutex<Slot<O>>) -> MutexGuard<'_, Slot<O>> {
    slot.lock().unwrap_or_else(PoisonError::into_inner)
}

fn not_spoken(line: u64) -> PlayerEvent {
    PlayerEvent::NotSpoken { line }
}

/// Length of made audio in ms, rounded up, so a short rest still counts as
/// waiting audio.
fn length_ms(made: &[f32]) -> u32 {
    let ms = (made.len() as u64 * 1_000).div_ceil(u64::from(SENTENCE_SAMPLE_RATE));
    u32::try_from(ms).unwrap_or(u32::MAX)
}
