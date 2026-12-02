//! The voice player, tested with a fake output and a fake clock (SL-03).

use audio_io::{
    resample_sentence, AudioOutput, ListeningOutput, OutputError, SENTENCE_SAMPLE_RATE,
};
use playback::{speed_up, PlayerEvent, VoicePlayer, MAX_QUEUED_SEGMENTS, MAX_SPEED_FACTOR};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

type Player = VoicePlayer<FakeOutput>;

/// What a fake output device holds and saw.
struct Device {
    rate: u32,
    /// Room of the buffer between the player and the device.
    room: usize,
    /// Most frames one write takes.
    per_write: usize,
    buffered: VecDeque<f32>,
    /// Every sample the device took, in order.
    played: Vec<f32>,
    taken: u64,
    failed: bool,
    closed: bool,
}

/// The device as a test sees it. Shared, so the test reads it after the output
/// moved into the player.
#[derive(Clone)]
struct Card(Arc<Mutex<Device>>);

impl Card {
    /// A device at `rate` Hz whose buffer takes everything.
    fn new(rate: u32) -> Self {
        Self(Arc::new(Mutex::new(Device {
            rate,
            room: usize::MAX,
            per_write: usize::MAX,
            buffered: VecDeque::new(),
            played: Vec::new(),
            taken: 0,
            failed: false,
            closed: false,
        })))
    }

    fn device(&self) -> MutexGuard<'_, Device> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn output(&self) -> FakeOutput {
        FakeOutput(self.clone())
    }

    /// The device takes at most `frames` buffered frames; returns how many.
    fn take(&self, frames: usize) -> usize {
        let mut device = self.device();
        let count = frames.min(device.buffered.len());
        let samples: Vec<f32> = device.buffered.drain(..count).collect();
        device.played.extend(samples);
        device.taken += count as u64;
        count
    }

    fn take_all(&self) -> usize {
        self.take(usize::MAX)
    }

    /// Samples written and not yet taken.
    fn buffered(&self) -> Vec<f32> {
        self.device().buffered.iter().copied().collect()
    }

    /// Every sample the device took.
    fn played(&self) -> Vec<f32> {
        self.device().played.clone()
    }
}

struct FakeOutput(Card);

impl Drop for FakeOutput {
    fn drop(&mut self) {
        self.0.device().closed = true;
    }
}

impl AudioOutput for FakeOutput {
    fn write_frames(&mut self, frames: &[f32]) -> Result<usize, OutputError> {
        let mut device = self.0.device();
        let free = device.room.saturating_sub(device.buffered.len());
        let count = frames.len().min(free).min(device.per_write);
        if count == 0 && !frames.is_empty() {
            return Err(OutputError::Stalled);
        }
        device.buffered.extend(&frames[..count]);
        Ok(count)
    }

    fn flush(&mut self) -> Result<(), OutputError> {
        Ok(())
    }
}

impl ListeningOutput for FakeOutput {
    fn sample_rate(&self) -> u32 {
        self.0.device().rate
    }

    fn frames_taken(&self) -> u64 {
        self.0.device().taken
    }

    fn silent_frames(&self) -> u64 {
        0
    }

    fn failed(&self) -> bool {
        self.0.device().failed
    }
}

/// Made audio of `ms` milliseconds at 48 000 Hz: noise that differs by seed, so
/// a lost, doubled or moved sample shows. Quiet enough to stay below full scale
/// after any step.
fn voice(seed: u32, ms: usize) -> Vec<f32> {
    let mut state = seed.wrapping_mul(0x9e37_79b9) | 1;
    (0..ms * 48)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            0.5 * (state as f32 / u32::MAX as f32 - 0.5)
        })
        .collect()
}

#[track_caller]
fn assert_same(actual: &[f32], expected: &[f32]) {
    let difference = actual.iter().zip(expected).position(|(a, e)| a != e);
    assert!(
        actual.len() == expected.len() && difference.is_none(),
        "{} samples, expected {}; first different sample: {difference:?}",
        actual.len(),
        expected.len()
    );
}

/// The output audio of made audio that plays at speed 1.0.
#[track_caller]
fn at_speed_one(made: &[f32], rate: u32) -> Vec<f32> {
    match resample_sentence(made, rate) {
        Ok(audio) => audio,
        Err(error) => panic!("{error}"),
    }
}

/// The output audio of made audio that plays at the catching-up speed.
#[track_caller]
fn sped_up(made: &[f32], rate: u32) -> Vec<f32> {
    let faster = speed_up(made, SENTENCE_SAMPLE_RATE, MAX_SPEED_FACTOR);
    assert!(faster.len() < made.len(), "not sped up");
    at_speed_one(&faster, rate)
}

/// Ticks every 5 ms and lets the device take everything, until a tick leaves it
/// nothing to take.
#[track_caller]
fn play_out(player: &mut Player, card: &Card, from_ms: u64) -> Vec<PlayerEvent> {
    let mut events = Vec::new();
    for step in 0..10_000 {
        events.extend(player.tick(from_ms + step * 5));
        if card.take_all() == 0 {
            return events;
        }
    }
    panic!("the player never stopped writing");
}

#[test]
fn sentences_reach_the_output_in_order_whole_and_once() {
    let card = Card::new(44_100);
    card.device().room = 700;
    card.device().per_write = 256;
    let mut player = VoicePlayer::new(card.output());
    let sentences = [voice(1, 30), voice(2, 20), voice(3, 25)];
    for (line, made) in (1..).zip(&sentences) {
        player.add(line, 0, made.clone());
    }

    play_out(&mut player, &card, 0);

    let expected: Vec<f32> = sentences
        .iter()
        .flat_map(|made| at_speed_one(made, 44_100))
        .collect();
    assert_same(&card.played(), &expected);
}

/// Speaks one sentence on a device at `rate` and returns what it took.
fn spoken(made: &[f32], rate: u32) -> Vec<f32> {
    let card = Card::new(rate);
    let mut player = VoicePlayer::new(card.output());
    player.add(1, 0, made.to_vec());
    play_out(&mut player, &card, 0);
    card.played()
}

/// The largest absolute sample value.
fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0, |peak, s| peak.max(s.abs()))
}

fn divided(samples: &[f32], by: f32) -> Vec<f32> {
    samples.iter().map(|s| s / by).collect()
}

#[test]
fn a_sentence_above_full_scale_is_turned_down() {
    let mut made = voice(1, 20);
    made[100] = 2.5;

    let played = spoken(&made, 48_000);

    assert_same(&played, &divided(&made, 2.5));
    assert_eq!(peak(&played), 1.0);
}

#[test]
fn a_negative_peak_above_full_scale_is_turned_down() {
    let mut made = voice(1, 20);
    made[100] = -4.0;

    let played = spoken(&made, 48_000);

    assert_same(&played, &divided(&made, 4.0));
    assert_eq!(played[100], -1.0);
}

#[test]
fn a_sentence_at_full_scale_is_unchanged() {
    let quiet = voice(1, 20);
    assert_same(&spoken(&quiet, 48_000), &quiet);

    let mut made = voice(2, 20);
    made[100] = 1.0;
    made[200] = -1.0;
    assert_same(&spoken(&made, 48_000), &made);

    // The first value above full scale is already turned down.
    made[100] = 1.0 + f32::EPSILON;
    assert_same(&spoken(&made, 48_000), &divided(&made, 1.0 + f32::EPSILON));
}

#[test]
fn the_limit_applies_after_the_rate_conversion() {
    // A square wave at full scale: the rate conversion overshoots its edges.
    let made: Vec<f32> = (0..960)
        .map(|i| if i % 48 < 24 { 1.0 } else { -1.0 })
        .collect();
    let converted = at_speed_one(&made, 44_100);
    assert!(
        peak(&converted) > 1.01,
        "no overshoot: {}",
        peak(&converted)
    );

    let played = spoken(&made, 44_100);

    assert_same(&played, &divided(&converted, peak(&converted)));
    assert_eq!(peak(&played), 1.0);
}

fn started(line: u64, delay_ms: u64) -> PlayerEvent {
    PlayerEvent::Started { line, delay_ms }
}

#[test]
fn delay_counts_to_the_first_frame_taken() {
    let card = Card::new(48_000);
    let mut player = VoicePlayer::new(card.output());
    player.add(7, 1_000, voice(1, 20));

    // Written, but the device has taken nothing yet.
    assert_eq!(player.tick(1_200), []);
    assert_eq!(player.tick(1_300), []);
    card.take(1);

    assert_eq!(player.tick(1_450), [started(7, 450)]);
}

#[test]
fn delay_includes_the_queue_wait() {
    let card = Card::new(48_000);
    let mut player = VoicePlayer::new(card.output());
    player.add(1, 100, voice(1, 20));
    player.add(2, 200, voice(2, 20));
    player.tick(300);
    card.take(1);
    assert_eq!(player.tick(310), [started(1, 210)]);

    card.take_all();
    assert_eq!(player.tick(900), []);
    card.take(1);

    assert_eq!(player.tick(950), [started(2, 750)]);
}

#[test]
fn started_is_reported_once() {
    let card = Card::new(48_000);
    let mut player = VoicePlayer::new(card.output());
    player.add(1, 0, voice(1, 20));
    player.tick(0);
    card.take(10);
    assert_eq!(player.tick(5), [started(1, 5)]);
    for now_ms in [10, 15] {
        card.take(10);
        assert_eq!(player.tick(now_ms), []);
    }
    card.take_all();
    assert_eq!(player.tick(20), []);
    assert_eq!(player.tick(25), []);

    // A sentence taken whole between two ticks is reported too.
    player.add(2, 30, voice(2, 20));
    assert_eq!(player.tick(30), []);
    card.take_all();
    assert_eq!(player.tick(40), [started(2, 10)]);
    assert_eq!(player.tick(45), []);
}

#[test]
fn a_voice_stop_keeps_ready_sentences_playing() {
    let card = Card::new(48_000);
    let mut player = VoicePlayer::new(card.output());
    let sentences = [voice(1, 20), voice(2, 20), voice(3, 20)];
    for (line, made) in (1..).zip(&sentences) {
        player.add(line, 0, made.clone());
    }
    player.tick(0);
    card.take(100);

    // The voice engine stops here: the player gets no further sentence and no
    // other call than its ticks.
    let events = play_out(&mut player, &card, 5);

    // The first tick of `play_out` sees the first sentence; each later one is
    // seen one tick after its write.
    assert_eq!(events, [started(1, 5), started(2, 15), started(3, 20)]);
    assert_same(&card.played(), &sentences.concat());
}

fn not_spoken(line: u64) -> PlayerEvent {
    PlayerEvent::NotSpoken { line }
}

/// A player with three ready sentences of 20 ms (960 frames at 48 000 Hz).
fn three_sentences(card: &Card) -> Player {
    let mut player = VoicePlayer::new(card.output());
    for line in 1..=3 {
        player.add(u64::from(line), 0, voice(line, 20));
    }
    player
}

#[test]
fn a_failed_output_marks_playing_and_waiting_not_spoken() {
    let card = Card::new(48_000);
    let mut player = three_sentences(&card);
    player.tick(0);
    card.take(10);
    card.device().failed = true;

    // The first sound happened before the failure was seen, so it is reported.
    assert_eq!(
        player.tick(5),
        [
            started(1, 5),
            PlayerEvent::OutputLost,
            not_spoken(1),
            not_spoken(2),
            not_spoken(3),
        ]
    );
    assert!(card.device().closed, "the lost output stays open");
    assert_eq!(player.tick(10), []);
    assert_eq!(card.buffered().len(), 950, "written after the failure");

    // A sentence that the output took whole has ended and keeps its state.
    let card = Card::new(48_000);
    let mut player = three_sentences(&card);
    player.tick(0);
    card.take_all();
    card.device().failed = true;
    assert_eq!(
        player.tick(5),
        [
            started(1, 5),
            PlayerEvent::OutputLost,
            not_spoken(2),
            not_spoken(3),
        ]
    );

    // With nothing to speak the loss is reported alone.
    let card = Card::new(48_000);
    let mut player = VoicePlayer::new(card.output());
    card.device().failed = true;
    assert_eq!(player.tick(0), [PlayerEvent::OutputLost]);
}

#[test]
fn later_lines_are_not_spoken_after_a_loss() {
    let card = Card::new(48_000);
    let mut player = VoicePlayer::new(card.output());
    card.device().failed = true;
    assert_eq!(player.tick(0), [PlayerEvent::OutputLost]);

    // Nothing reconnects, also when the device says it works again.
    card.device().failed = false;
    player.add(4, 5, voice(4, 20));
    assert_eq!(player.tick(5), [not_spoken(4)]);
    player.add(5, 10, voice(5, 20));
    player.add(6, 10, voice(6, 20));
    assert_eq!(player.tick(10), [not_spoken(5), not_spoken(6)]);
    assert_eq!(player.tick(15), []);
    assert_eq!(card.buffered().len(), 0);
}

#[test]
fn a_line_repeated_after_a_loss_is_not_reported_again() {
    let card = Card::new(48_000);
    let mut player = VoicePlayer::new(card.output());
    player.add(1, 0, voice(1, 20));
    play_out(&mut player, &card, 0);
    player.add(2, 90, voice(2, 20));
    card.device().failed = true;
    assert_eq!(player.tick(100), [PlayerEvent::OutputLost, not_spoken(2)]);

    // A spoken line stays spoken, and a line the loss reported stays reported.
    player.add(1, 105, voice(1, 20));
    player.add(2, 105, voice(2, 20));
    assert_eq!(player.tick(105), []);

    // A new line that arrives again reads `Not spoken` once.
    player.add(3, 110, voice(3, 20));
    player.add(3, 110, voice(3, 20));
    assert_eq!(player.tick(110), [not_spoken(3)]);
    player.add(3, 115, voice(3, 20));
    assert_eq!(player.tick(115), []);
    assert_eq!(player.held_samples(), 0);
}

#[test]
fn an_output_that_takes_nothing_for_five_seconds_is_lost() {
    let card = Card::new(48_000);
    let mut player = three_sentences(&card);
    player.tick(0);
    card.take(100);
    assert_eq!(player.tick(1_000), [started(1, 1_000)]);

    assert_eq!(player.tick(5_999), []);
    assert_eq!(
        player.tick(6_000),
        [
            PlayerEvent::OutputLost,
            not_spoken(1),
            not_spoken(2),
            not_spoken(3),
        ]
    );
    assert!(card.device().closed, "the stalled output stays open");
}

#[test]
fn an_output_that_never_takes_a_first_sample_is_lost() {
    let card = Card::new(48_000);
    let mut player = VoicePlayer::new(card.output());
    player.add(1, 0, voice(1, 20));
    player.tick(200);

    assert_eq!(player.tick(5_199), []);
    assert_eq!(player.tick(5_200), [PlayerEvent::OutputLost, not_spoken(1)]);
}

/// A device whose buffer holds half of a 20 ms sentence, as a real output holds
/// less than most sentences: the rest is still to offer while nothing is taken.
fn half_sentence_buffer() -> (Card, Player) {
    let card = Card::new(48_000);
    card.device().room = 480;
    let mut player = VoicePlayer::new(card.output());
    player.add(1, 0, voice(1, 20));
    (card, player)
}

#[test]
fn a_full_output_that_never_takes_a_first_sample_is_lost() {
    let (card, mut player) = half_sentence_buffer();
    player.tick(200);
    assert_eq!(card.buffered().len(), 480);

    // Each of these ticks offers the rest again.
    assert_eq!(player.tick(2_700), []);
    assert_eq!(player.tick(5_199), []);
    assert_eq!(player.tick(5_200), [PlayerEvent::OutputLost, not_spoken(1)]);
    assert!(card.device().closed, "the stalled output stays open");
}

#[test]
fn a_full_output_that_stops_taking_samples_is_lost() {
    let (card, mut player) = half_sentence_buffer();
    player.tick(0);
    card.take(100);
    assert_eq!(player.tick(1_000), [started(1, 1_000)]);
    // That tick filled the buffer again, and 380 frames are still to offer.
    assert_eq!(card.buffered().len(), 480);

    assert_eq!(player.tick(3_500), []);
    assert_eq!(player.tick(5_999), []);
    assert_eq!(player.tick(6_000), [PlayerEvent::OutputLost, not_spoken(1)]);
    assert!(card.device().closed, "the stalled output stays open");
}

#[test]
fn no_count_runs_without_audio_to_take() {
    let card = Card::new(48_000);
    let mut player = VoicePlayer::new(card.output());
    assert_eq!(player.tick(0), []);
    assert_eq!(player.tick(60_000), []);

    player.add(1, 60_000, voice(1, 20));
    assert_eq!(player.tick(60_000), []);
    assert_eq!(player.tick(64_999), []);
    card.take_all();
    assert_eq!(player.tick(64_999), [started(1, 4_999)]);

    // Idle again, long after the last sample was taken.
    assert_eq!(player.tick(200_000), []);
    player.add(2, 200_000, voice(2, 20));
    assert_eq!(player.tick(200_000), []);
    assert_eq!(player.tick(204_999), []);
    assert_eq!(
        player.tick(205_000),
        [PlayerEvent::OutputLost, not_spoken(2)]
    );
}

#[test]
fn every_taken_sample_restarts_the_count() {
    let card = Card::new(48_000);
    let mut player = VoicePlayer::new(card.output());
    player.add(1, 0, voice(1, 20));
    player.tick(0);
    card.take(1);
    assert_eq!(player.tick(4_999), [started(1, 4_999)]);
    for now_ms in [9_998, 14_997] {
        card.take(1);
        assert_eq!(player.tick(now_ms), []);
    }
    // A late tick that sees one more sample is no loss.
    card.take(1);
    assert_eq!(player.tick(30_000), []);

    assert_eq!(player.tick(34_999), []);
    assert_eq!(
        player.tick(35_000),
        [PlayerEvent::OutputLost, not_spoken(1)]
    );
}

#[test]
fn a_closed_player_writes_and_reports_nothing() {
    let card = Card::new(48_000);
    card.device().room = 500;
    let mut player = three_sentences(&card);
    player.tick(0);
    card.take(100);

    player.close();

    assert!(card.device().closed, "the output is still open");
    // Not even the first sound that happened before the close.
    assert_eq!(player.tick(5), []);
    player.add(4, 5, voice(4, 20));
    assert_eq!(player.tick(10), []);
    assert_eq!(player.tick(60_000), []);
    assert_eq!(card.buffered().len(), 400, "written after the close");

    // A close after a loss silences the reports that were still to come.
    let card = Card::new(48_000);
    let mut player = VoicePlayer::new(card.output());
    card.device().failed = true;
    player.tick(0);
    player.add(4, 5, voice(4, 20));
    player.close();
    assert_eq!(player.tick(5), []);
}

#[test]
fn a_closer_closes_the_output_from_another_thread() {
    let card = Card::new(48_000);
    card.device().room = 500;
    let mut player = three_sentences(&card);
    player.tick(0);
    let closer = player.closer();

    std::thread::spawn(move || closer.close()).join().unwrap();

    assert!(card.device().closed, "the output is still open");
    card.take(100);
    assert_eq!(player.tick(5), []);
    player.add(4, 5, voice(4, 20));
    assert_eq!(player.tick(10), []);
    assert_eq!(card.buffered().len(), 400, "written after the close");

    // A close through the closer silences the reports that were still to come.
    let card = Card::new(48_000);
    let mut player = VoicePlayer::new(card.output());
    card.device().failed = true;
    player.tick(0);
    player.add(4, 5, voice(4, 20));
    player.closer().close();
    assert_eq!(player.tick(5), []);
}

#[test]
fn a_full_queue_marks_the_line_not_spoken() {
    let card = Card::new(48_000);
    let mut player = VoicePlayer::new(card.output());
    let full = MAX_QUEUED_SEGMENTS as u64;
    for line in 0..=full {
        player.add(line, 0, vec![0.1]);
    }

    // Only the refused line, and no report of a lost output.
    assert_eq!(player.tick(0), [not_spoken(full)]);
    assert_eq!(card.buffered().len(), 1, "the queued ones still play");
    assert_eq!(player.tick(5), []);
}

#[test]
fn a_sentence_without_output_audio_is_not_spoken() {
    let card = Card::new(48_000);
    let mut player = VoicePlayer::new(card.output());
    let second = voice(2, 20);
    player.add(1, 0, Vec::new());
    player.add(2, 0, second.clone());

    assert_eq!(player.tick(0), [not_spoken(1)]);
    assert_same(&card.buffered(), &second);

    // A device rate that the conversion refuses.
    let card = Card::new(4_000);
    let mut player = VoicePlayer::new(card.output());
    player.add(1, 0, voice(1, 20));
    assert_eq!(player.tick(0), [not_spoken(1)]);
    assert_eq!(player.tick(10_000), []);
    assert_eq!(card.buffered().len(), 0);
}

#[test]
fn a_line_added_twice_is_spoken_once() {
    let card = Card::new(48_000);
    let mut player = VoicePlayer::new(card.output());
    let (first, again, second) = (voice(1, 20), voice(2, 20), voice(3, 20));
    player.add(1, 0, first.clone());
    player.add(1, 0, again);
    player.add(2, 0, second.clone());

    let events = play_out(&mut player, &card, 0);

    assert_eq!(events, [started(1, 5), started(2, 10)]);
    assert_same(&card.played(), &[first, second].concat());
}

/// The three ways a running player stops before its sentences ended.
#[derive(Debug, Clone, Copy)]
enum Stop {
    Close,
    Closer,
    LostOutput,
}

const STOPS: [Stop; 3] = [Stop::Close, Stop::Closer, Stop::LostOutput];

/// Stops the player; where only a tick can notice it, ticks once at `now_ms`.
fn stop(player: &mut Player, card: &Card, how: Stop, now_ms: u64) {
    match how {
        Stop::Close => player.close(),
        Stop::Closer => {
            player.closer().close();
            player.tick(now_ms);
        }
        Stop::LostOutput => {
            card.device().failed = true;
            player.tick(now_ms);
        }
    }
}

#[test]
fn ended_and_cut_audio_is_dropped() {
    let card = Card::new(48_000);
    let mut player = VoicePlayer::new(card.output());
    player.add(1, 0, voice(1, 20));
    player.add(2, 0, voice(2, 20));
    assert_eq!(player.held_samples(), 1_920);

    player.tick(0);
    assert_eq!(player.held_samples(), 1_920);
    card.take_all();
    player.tick(5);
    assert_eq!(player.held_samples(), 960, "the ended sentence is kept");
    card.take_all();
    player.tick(10);
    assert_eq!(player.held_samples(), 0);

    for how in STOPS {
        let card = Card::new(48_000);
        let mut player = three_sentences(&card);
        player.tick(0);
        card.take(10);
        assert_eq!(player.held_samples(), 2_880);

        stop(&mut player, &card, how, 5);

        assert_eq!(player.held_samples(), 0, "{how:?}");
    }
}

#[test]
fn audio_of_a_sentence_that_will_not_be_spoken_is_dropped() {
    // Added after the output was lost.
    let card = Card::new(48_000);
    let mut player = VoicePlayer::new(card.output());
    card.device().failed = true;
    player.tick(0);
    player.add(1, 0, voice(1, 20));
    assert_eq!(player.held_samples(), 0, "after a loss");

    // Added after a close.
    let card = Card::new(48_000);
    let mut player = VoicePlayer::new(card.output());
    player.close();
    player.add(1, 0, voice(1, 20));
    assert_eq!(player.held_samples(), 0, "after a close");

    // Refused by the full queue.
    let card = Card::new(48_000);
    let mut player = VoicePlayer::new(card.output());
    let full = MAX_QUEUED_SEGMENTS as u64;
    for line in 0..full {
        player.add(line, 0, vec![0.1]);
    }
    player.add(full, 0, voice(1, 20));
    assert_eq!(player.held_samples(), MAX_QUEUED_SEGMENTS, "full queue");

    // The same line again.
    let card = Card::new(48_000);
    let mut player = VoicePlayer::new(card.output());
    player.add(1, 0, voice(1, 20));
    player.add(1, 0, voice(2, 20));
    assert_eq!(player.held_samples(), 960, "the same line again");

    // No output audio can be made.
    let card = Card::new(4_000);
    let mut player = VoicePlayer::new(card.output());
    player.add(1, 0, voice(1, 20));
    player.tick(0);
    assert_eq!(player.held_samples(), 0, "no output audio");
}

/// Ticks every 5 ms from 5 ms on, `ticks` times. The device takes nothing.
fn tick_while_playing(player: &mut Player, ticks: u64) {
    for tick in 1..=ticks {
        player.tick(tick * 5);
    }
}

/// Length of the sped-up version of made audio, which the player prepares.
fn prepared_len(made: &[f32]) -> usize {
    speed_up(made, SENTENCE_SAMPLE_RATE, MAX_SPEED_FACTOR).len()
}

/// Far more ticks than the preparation of any sentence of these tests needs.
const ENOUGH_TICKS: u64 = 100;

#[test]
fn the_next_sentence_is_prepared_before_it_is_due() {
    let card = Card::new(48_000);
    let mut player = VoicePlayer::new(card.output());
    let (first, second, third) = (voice(1, 100), voice(2, 1_000), voice(3, 100));
    for (line, made) in (1..).zip([&first, &second, &third]) {
        player.add(line, 0, made.clone());
    }
    player.tick(0);
    let unprepared = first.len() + second.len() + third.len();
    assert_eq!(
        player.held_samples(),
        unprepared,
        "no step in the tick that starts a sentence"
    );
    // Only the second sentence, the next one, gets a sped-up version.
    let prepared = unprepared + prepared_len(&second);

    // The first step also copies the input of the time stretch.
    card.take(1);
    player.tick(5);
    let mut held = player.held_samples();
    assert!(held > unprepared, "nothing is prepared");

    let mut ticks = 1;
    while player.held_samples() != prepared {
        ticks += 1;
        assert!(ticks <= ENOUGH_TICKS, "never prepared: {held} samples held");
        player.tick(ticks * 5);
        let after = player.held_samples();
        // A step makes at most 200 ms of audio.
        assert!(after.saturating_sub(held) <= 9_600, "{held} to {after}");
        held = after;
    }
    assert!(ticks >= 5, "prepared in {ticks} ticks");

    player.tick(1_000);
    assert_eq!(player.held_samples(), prepared);
    assert_same(&[card.played(), card.buffered()].concat(), &first);
}

/// A step can take longer than the lag that the reported delay allows, so none
/// runs between the write of a sentence and the tick that sees its first sound.
#[test]
fn no_step_runs_before_the_first_sound() {
    let card = Card::new(48_000);
    let mut player = VoicePlayer::new(card.output());
    let (first, second) = (voice(1, 100), voice(2, 1_000));
    player.add(1, 0, first.clone());
    player.add(2, 0, second.clone());
    player.tick(0);
    let unprepared = first.len() + second.len();

    // The first sentence is written, and the device has taken nothing of it.
    tick_while_playing(&mut player, ENOUGH_TICKS);
    assert_eq!(
        player.held_samples(),
        unprepared,
        "prepared before the first sound"
    );

    card.take(1);
    assert_eq!(player.tick(1_000), [started(1, 1_000)]);
    assert!(player.held_samples() > unprepared, "nothing is prepared");
}

/// How far the preparation of a sentence is when it becomes due.
#[derive(Debug, Clone, Copy)]
enum Prepared {
    Nothing,
    InPart,
    Whole,
}

/// The output audio of the second of three sentences, sped up because the third
/// one waits behind it.
fn second_sentence_due_with(prepared: Prepared) -> Vec<f32> {
    let card = Card::new(44_100);
    let mut player = VoicePlayer::new(card.output());
    let (first, second, third) = (voice(1, 100), voice(2, 300), voice(3, 2_100));
    for (line, made) in (1..).zip([&first, &second, &third]) {
        player.add(line, 0, made.clone());
    }
    player.tick(0);
    let unprepared = card.buffered().len() + second.len() + third.len();
    let whole = unprepared + prepared_len(&second);

    card.take(1);
    tick_while_playing(
        &mut player,
        match prepared {
            Prepared::Nothing => 0,
            Prepared::InPart => 1,
            Prepared::Whole => ENOUGH_TICKS,
        },
    );
    let held = player.held_samples();
    match prepared {
        Prepared::Nothing => assert_eq!(held, unprepared),
        Prepared::InPart => assert!(held > unprepared && held != whole, "{held}"),
        Prepared::Whole => assert_eq!(held, whole),
    }

    card.take_all();
    player.tick(1_000);
    card.buffered()
}

#[test]
fn early_and_late_preparation_give_the_same_samples() {
    let expected = sped_up(&voice(2, 300), 44_100);

    for prepared in [Prepared::Nothing, Prepared::InPart, Prepared::Whole] {
        let audio = second_sentence_due_with(prepared);
        assert_same(&audio, &expected);
    }
}

#[test]
fn a_prepared_sentence_due_at_speed_one_plays_unchanged() {
    let card = Card::new(48_000);
    let mut player = VoicePlayer::new(card.output());
    // Only 300 ms wait behind the first sentence: no catching up.
    let (first, second) = (voice(1, 100), voice(2, 300));
    player.add(1, 0, first.clone());
    player.add(2, 0, second.clone());
    player.tick(0);
    card.take(1);
    tick_while_playing(&mut player, ENOUGH_TICKS);
    assert_eq!(
        player.held_samples(),
        first.len() + second.len() + prepared_len(&second),
        "not prepared"
    );

    card.take_all();
    player.tick(1_000);

    assert_same(&card.buffered(), &second);
    assert_eq!(
        player.held_samples(),
        second.len(),
        "prepared audio is kept"
    );
}

#[test]
fn prepared_audio_is_dropped() {
    for how in STOPS {
        // A preparation in part, then a whole one.
        for ticks in [1, ENOUGH_TICKS] {
            let card = Card::new(48_000);
            let mut player = VoicePlayer::new(card.output());
            player.add(1, 0, voice(1, 100));
            player.add(2, 0, voice(2, 300));
            player.tick(0);
            card.take(1);
            tick_while_playing(&mut player, ticks);
            assert!(player.held_samples() > 400 * 48, "nothing is prepared");

            stop(&mut player, &card, how, 1_000);

            assert_eq!(player.held_samples(), 0, "{how:?} after {ticks} ticks");
        }
    }
}

#[test]
fn catching_up_speeds_sentences_until_none_waits() {
    let card = Card::new(44_100);
    let mut player = VoicePlayer::new(card.output());
    // 2 400 ms wait behind the first sentence; 2 100 ms behind the second and
    // 300 ms behind the third, where catching up still lasts.
    let sentences = [voice(1, 300), voice(2, 300), voice(3, 1_800), voice(4, 300)];
    for (line, made) in (1..).zip(&sentences) {
        player.add(line, 0, made.clone());
    }

    play_out(&mut player, &card, 0);

    let expected = [
        sped_up(&sentences[0], 44_100),
        sped_up(&sentences[1], 44_100),
        sped_up(&sentences[2], 44_100),
        at_speed_one(&sentences[3], 44_100),
    ]
    .concat();
    assert_same(&card.played(), &expected);
}

#[test]
fn a_sentence_keeps_its_speed_until_it_ends() {
    let card = Card::new(48_000);
    card.device().room = 1_000;
    let mut player = VoicePlayer::new(card.output());
    let first = voice(1, 300);
    player.add(1, 0, first.clone());
    player.tick(0);
    card.take(500);

    // Catching up starts while the first sentence plays.
    let (second, third) = (voice(2, 300), voice(3, 2_100));
    player.add(2, 0, second.clone());
    player.add(3, 0, third.clone());
    play_out(&mut player, &card, 5);

    let expected = [first, sped_up(&second, 48_000), third].concat();
    assert_same(&card.played(), &expected);
}

#[test]
fn a_partial_write_is_offered_again() {
    let card = Card::new(48_000);
    card.device().room = 300;
    card.device().per_write = 128;
    let mut player = VoicePlayer::new(card.output());
    let made = voice(1, 20);
    player.add(1, 0, made.clone());

    // The device is slower than the writes, so writes are cut short and, with a
    // full buffer, refused.
    for step in 0..40 {
        player.tick(step * 5);
        card.take(64);
    }
    card.take_all();

    assert_same(&card.played(), &made);
}

#[test]
fn the_next_sentence_waits_for_the_one_before() {
    let card = Card::new(48_000);
    let mut player = VoicePlayer::new(card.output());
    let (first, second) = (voice(1, 20), voice(2, 20));
    player.add(1, 0, first.clone());
    player.add(2, 0, second.clone());

    player.tick(0);
    player.tick(5);
    assert_same(&card.buffered(), &first);

    card.take(first.len() - 1);
    player.tick(10);
    assert_same(&card.buffered(), &first[first.len() - 1..]);

    card.take(1);
    player.tick(15);
    assert_same(&card.buffered(), &second);
}

#[test]
fn a_ready_sentence_starts_on_the_next_tick() {
    let card = Card::new(48_000);
    let mut player = VoicePlayer::new(card.output());
    assert!(player.tick(0).is_empty());

    let first = voice(1, 20);
    player.add(1, 0, first.clone());
    player.tick(5);

    assert_same(&card.buffered(), &first);

    // After an idle time the next one starts the same way.
    card.take_all();
    player.tick(10);
    player.tick(500);
    let second = voice(2, 20);
    player.add(2, 400, second.clone());
    player.tick(505);

    assert_same(&card.buffered(), &second);
}
