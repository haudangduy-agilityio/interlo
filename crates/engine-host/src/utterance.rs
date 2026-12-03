//! Span rules: which samples of the stream go to one recognition call.
//!
//! The builder holds no clock and calls no engine. Positions count samples from
//! the start of the stream, as the speech events do.

use crate::speech_events::{SpeechEvent, FRAME_SAMPLES};
use crate::speech_features::MIN_SPAN_SAMPLES;

/// Samples before the start of speech that a span also holds: 192 ms at 16 kHz.
/// Starting value: M1-26 may tune it.
pub const LEAD_IN_SAMPLES: usize = 3_072;
/// A span that reaches this length is cut, at this length or at a quiet place
/// shortly before it: 15 s at 16 kHz, under the most that the recognizer takes.
/// Starting value.
pub const CUT_SPAN_SAMPLES: usize = 240_000;
/// The part at the end of a full span that is searched for a quiet place to
/// cut: 2 s at 16 kHz. Starting value.
const QUIET_LOOK_BACK_SAMPLES: usize = 32_000;
/// The frame of that search: 30 ms at 16 kHz. Starting value.
const QUIET_FRAME_SAMPLES: usize = 480;
/// A frame is quiet when its RMS is below this level, with samples from -1.0 to
/// 1.0. Starting value, not measured on a real microphone.
const QUIET_RMS: f32 = 0.01;

/// The samples of one piece of speech.
#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    pub samples: Vec<f32>,
    /// True when the length limit cut the span, not an end of speech.
    pub forced: bool,
}

/// The most frames that the detector may read after a start before it reports
/// it: about 1 s.
const START_MARGIN_FRAMES: usize = 32;
/// Samples kept while no span is open: the lead-in and the start margin.
const HISTORY_SAMPLES: usize = LEAD_IN_SAMPLES + START_MARGIN_FRAMES * FRAME_SAMPLES;

/// Builds spans from the frames of one stream and the events of its detector.
#[derive(Debug, Default)]
pub struct SpanBuilder {
    /// The newest samples of the stream, from position `held_from` on.
    held: Vec<f32>,
    held_from: u64,
    /// Where the open span begins.
    open_from: Option<u64>,
    /// Where the last span ended; a new span never begins before it.
    last_end: u64,
}

impl SpanBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add one frame and the event that this frame confirmed. Returns the spans
    /// that are complete now, in order.
    pub fn push(&mut self, frame: &[f32], event: Option<SpeechEvent>) -> Vec<Span> {
        self.held.extend_from_slice(frame);
        let position = self.held_from + self.held.len() as u64;
        let mut spans = Vec::new();
        match event {
            Some(SpeechEvent::Start { at_sample }) if self.open_from.is_none() => {
                let from = at_sample
                    .saturating_sub(LEAD_IN_SAMPLES as u64)
                    .max(self.last_end)
                    .max(self.held_from);
                self.open_from = Some(from.min(position));
            }
            Some(SpeechEvent::End { at_sample }) => {
                if let Some(from) = self.open_from.take() {
                    let end = at_sample.min(position);
                    let from = self.cut_full_spans(from, end, &mut spans);
                    if end > from {
                        self.close(from, end, false, &mut spans);
                    }
                }
            }
            _ => {}
        }
        if let Some(from) = self.open_from {
            self.open_from = Some(self.cut_full_spans(from, position, &mut spans));
        }
        self.drop_old_samples(position);
        spans
    }

    /// Cut every full length between `from` and `to`. Returns where the rest
    /// begins.
    fn cut_full_spans(&mut self, mut from: u64, to: u64, spans: &mut Vec<Span>) -> u64 {
        while to.saturating_sub(from) >= CUT_SPAN_SAMPLES as u64 {
            let end = from + CUT_SPAN_SAMPLES as u64;
            let cut = self.quiet_cut(end).unwrap_or(end);
            self.close(from, cut, true, spans);
            from = cut;
        }
        from
    }

    /// Where to cut a full span that ends at `end`: the middle of the quiet
    /// stretch that holds the quietest frame of its last
    /// `QUIET_LOOK_BACK_SAMPLES`. `None` when no frame there is quiet.
    fn quiet_cut(&self, end: u64) -> Option<u64> {
        let window_start = end - QUIET_LOOK_BACK_SAMPLES as u64;
        let first = (window_start - self.held_from) as usize;
        let window = &self.held[first..first + QUIET_LOOK_BACK_SAMPLES];
        // Whole frames only: the samples after the last one are not searched.
        let (frames, _) = window.as_chunks::<QUIET_FRAME_SAMPLES>();
        let is_quiet = |level: f32| level < QUIET_RMS;
        // Latest frame first: `min_by` keeps the first of two equal frames.
        let (quietest, _) = frames
            .iter()
            .map(|frame| rms(frame))
            .enumerate()
            .rev()
            .filter(|(_, level)| is_quiet(*level))
            .min_by(|(_, a), (_, b)| a.total_cmp(b))?;
        let earlier = frames[..quietest]
            .iter()
            .rev()
            .take_while(|frame| is_quiet(rms(*frame)))
            .count();
        let later = frames[quietest..]
            .iter()
            .take_while(|frame| is_quiet(rms(*frame)))
            .count();
        let stretch_start = (quietest - earlier) * QUIET_FRAME_SAMPLES;
        let stretch_length = (earlier + later) * QUIET_FRAME_SAMPLES;
        Some(window_start + (stretch_start + stretch_length / 2) as u64)
    }

    /// End the span `from..end` and keep it when it is long enough.
    fn close(&mut self, from: u64, end: u64, forced: bool, spans: &mut Vec<Span>) {
        self.last_end = end;
        let first = (from - self.held_from) as usize;
        let length = (end - from) as usize;
        if length >= MIN_SPAN_SAMPLES {
            spans.push(Span {
                samples: self.held[first..first + length].to_vec(),
                forced,
            });
        }
    }

    fn drop_old_samples(&mut self, position: u64) {
        let keep_from = self
            .open_from
            .unwrap_or_else(|| position.saturating_sub(HISTORY_SAMPLES as u64))
            .max(self.held_from);
        self.held.drain(..(keep_from - self.held_from) as usize);
        self.held_from = keep_from;
    }
}

fn rms(frame: &[f32]) -> f32 {
    (frame.iter().map(|sample| sample * sample).sum::<f32>() / frame.len() as f32).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stream where every sample holds its own position, so a test can tell
    /// which samples a span holds.
    #[derive(Default)]
    struct Stream {
        builder: SpanBuilder,
        position: u64,
    }

    impl Stream {
        /// Push whole frames until the position reaches `position`; the last
        /// frame carries `event`.
        fn until(&mut self, position: u64, event: Option<SpeechEvent>) -> Vec<Span> {
            let mut spans = Vec::new();
            while self.position < position {
                let frame: Vec<f32> = (self.position..self.position + FRAME_SAMPLES as u64)
                    .map(|at| at as f32)
                    .collect();
                self.position += FRAME_SAMPLES as u64;
                let event = event.filter(|_| self.position >= position);
                spans.extend(self.builder.push(&frame, event));
            }
            spans
        }

        fn start(&mut self, at_sample: u64, reported_at: u64) -> Vec<Span> {
            self.until(reported_at, Some(SpeechEvent::Start { at_sample }))
        }

        fn end(&mut self, at_sample: u64, reported_at: u64) -> Vec<Span> {
            self.until(reported_at, Some(SpeechEvent::End { at_sample }))
        }
    }

    /// First sample, last sample and length of a span.
    fn range(span: &Span) -> (f32, f32, usize) {
        (
            span.samples[0],
            span.samples[span.samples.len() - 1],
            span.samples.len(),
        )
    }

    fn lengths(spans: &[Span]) -> Vec<usize> {
        spans.iter().map(|s| s.samples.len()).collect()
    }

    #[test]
    fn span_has_a_lead_in_and_ends_at_the_end_event() {
        let mut stream = Stream::default();
        assert_eq!(stream.start(16_000, 17_536), []);
        let spans = stream.end(48_000, 52_096);
        assert_eq!(spans.len(), 1);
        assert_eq!(range(&spans[0]), (12_928.0, 47_999.0, 35_072));
        assert!(!spans[0].forced);

        // A start near the start of the stream: the span begins at sample 0.
        let mut stream = Stream::default();
        stream.start(1_024, 2_560);
        let spans = stream.end(16_000, 20_480);
        assert_eq!(range(&spans[0]), (0.0, 15_999.0, 16_000));

        // The lead-in never reaches into the span before.
        let mut stream = Stream::default();
        stream.start(0, 1_536);
        assert_eq!(
            range(&stream.end(12_000, 12_288)[0]),
            (0.0, 11_999.0, 12_000)
        );
        stream.start(13_000, 14_848);
        let spans = stream.end(20_000, 24_576);
        assert_eq!(range(&spans[0]), (12_000.0, 19_999.0, 8_000));
    }

    #[test]
    fn a_late_start_still_has_its_whole_lead_in() {
        // A long silence first: the builder must still hold the lead-in.
        let mut stream = Stream::default();
        stream.until(320_000, None);
        stream.start(320_000, 321_536);
        let spans = stream.end(340_000, 344_064);
        assert_eq!(range(&spans[0]), (316_928.0, 339_999.0, 23_072));

        // A start that is reported about 1 s after it happened.
        let mut stream = Stream::default();
        stream.until(320_000, None);
        stream.start(320_000, 336_384);
        let spans = stream.end(360_000, 364_000);
        assert_eq!(range(&spans[0]), (316_928.0, 359_999.0, 43_072));
    }

    #[test]
    fn long_speech_is_cut_at_fifteen_seconds() {
        let mut stream = Stream::default();
        stream.start(0, 1_536);
        let spans = stream.end(500_000, 500_224);
        assert_eq!(lengths(&spans), [240_000, 240_000, 20_000]);
        assert_eq!(range(&spans[0]), (0.0, 239_999.0, 240_000));
        assert_eq!(range(&spans[1]), (240_000.0, 479_999.0, 240_000));
        assert_eq!(range(&spans[2]), (480_000.0, 499_999.0, 20_000));
        assert_eq!(
            spans.iter().map(|s| s.forced).collect::<Vec<_>>(),
            [true, true, false]
        );
        // Nothing is open after the end report.
        assert_eq!(stream.until(800_000, None), []);

        // The cut happens as soon as the span is full, without an end report.
        let mut stream = Stream::default();
        stream.start(0, 1_536);
        assert_eq!(stream.until(239_616, None), []);
        assert_eq!(lengths(&stream.until(240_128, None)), [240_000]);

        // Exactly 240000 samples of speech give one span.
        for reported_at in [240_000, 244_224] {
            let mut stream = Stream::default();
            let mut spans = stream.start(0, 1_536);
            spans.extend(stream.end(240_000, reported_at));
            spans.extend(stream.until(300_000, None));
            assert_eq!(lengths(&spans), [240_000], "reported at {reported_at}");
        }

        // An end report before the start of the open span sends nothing.
        let mut stream = Stream::default();
        stream.start(0, 1_536);
        assert_eq!(lengths(&stream.until(242_176, None)), [240_000]);
        assert_eq!(stream.end(238_080, 242_688), []);
        assert_eq!(stream.until(600_000, None), []);
    }

    #[test]
    fn span_under_the_minimum_is_dropped() {
        let mut stream = Stream::default();
        stream.start(0, 1_536);
        assert_eq!(stream.end(1_599, 2_048), []);

        let mut stream = Stream::default();
        stream.start(0, 1_536);
        assert_eq!(lengths(&stream.end(1_600, 2_048)), [1_600]);
    }

    /// A sample level that no frame holding it counts as quiet.
    const LOUD: f32 = 0.5;

    /// A stream whose sample at position `p` is `signal(p)`, with a speech start
    /// at sample 0, so a test can put silences where it wants them.
    struct Signal<F> {
        builder: SpanBuilder,
        position: u64,
        signal: F,
    }

    impl<F: Fn(u64) -> f32> Signal<F> {
        fn new(signal: F) -> Self {
            let mut stream = Self {
                builder: SpanBuilder::new(),
                position: 0,
                signal,
            };
            let start = SpeechEvent::Start { at_sample: 0 };
            assert_eq!(stream.until(FRAME_SAMPLES as u64, Some(start)), []);
            stream
        }

        /// As `Stream::until`.
        fn until(&mut self, position: u64, event: Option<SpeechEvent>) -> Vec<Span> {
            let mut spans = Vec::new();
            while self.position < position {
                let frame: Vec<f32> = (self.position..self.position + FRAME_SAMPLES as u64)
                    .map(&self.signal)
                    .collect();
                self.position += FRAME_SAMPLES as u64;
                let event = event.filter(|_| self.position >= position);
                spans.extend(self.builder.push(&frame, event));
            }
            spans
        }
    }

    /// Loud everywhere, except the `(from, end, level)` stretches.
    fn loud_except(silences: &[(u64, u64, f32)]) -> impl Fn(u64) -> f32 + '_ {
        move |at| {
            silences
                .iter()
                .find(|(from, end, _)| (*from..*end).contains(&at))
                .map_or(LOUD, |(_, _, level)| *level)
        }
    }

    /// The first span that a 20 s clip gives when its length reaches the limit.
    fn first_cut(silences: &[(u64, u64, f32)]) -> Span {
        let mut stream = Signal::new(loud_except(silences));
        let mut spans = stream.until(240_128, None);
        assert_eq!(spans.len(), 1);
        spans.remove(0)
    }

    #[test]
    fn quiet_cut_lands_in_the_middle_of_a_pause_in_the_window() {
        let silences = [(224_000, 228_800, 0.0)];
        let mut stream = Signal::new(loud_except(&silences));
        let end = SpeechEvent::End { at_sample: 320_000 };
        let spans = stream.until(320_000, Some(end));

        assert_eq!(lengths(&spans), [226_480, 93_520]);
        assert_eq!(
            spans.iter().map(|s| s.forced).collect::<Vec<_>>(),
            [true, false]
        );
        let rest: Vec<f32> = (226_480..320_000).map(loud_except(&silences)).collect();
        assert_eq!(spans[1].samples, rest);
    }

    #[test]
    fn no_quiet_frame_keeps_the_exact_cut() {
        let span = first_cut(&[]);
        assert_eq!(span.samples.len(), 240_000);
        assert!(span.forced);
    }

    #[test]
    fn quiet_cut_happens_when_the_span_is_full() {
        let silences = [(224_000, 228_800, 0.0)];
        let mut stream = Signal::new(loud_except(&silences));
        assert_eq!(stream.until(239_616, None), []);
        assert_eq!(lengths(&stream.until(240_128, None)), [226_480]);
    }

    #[test]
    fn a_silence_just_before_the_window_is_ignored() {
        let span = first_cut(&[(207_520, 208_000, 0.0)]);
        assert_eq!(span.samples.len(), 240_000);
        assert!(span.forced);
    }

    #[test]
    fn a_frame_at_the_start_of_the_window_counts() {
        let span = first_cut(&[(208_000, 208_480, 0.0)]);
        assert_eq!(span.samples.len(), 208_240);
    }

    #[test]
    fn the_last_320_samples_of_the_window_are_not_a_frame() {
        let span = first_cut(&[(239_680, 240_000, 0.0)]);
        assert_eq!(span.samples.len(), 240_000);
    }

    #[test]
    fn a_frame_is_quiet_at_rms_0_0099() {
        let span = first_cut(&[(224_000, 228_800, 0.0099)]);
        assert_eq!(span.samples.len(), 226_480);
    }

    #[test]
    fn a_frame_is_not_quiet_at_rms_0_0101() {
        let span = first_cut(&[(224_000, 228_800, 0.0101)]);
        assert_eq!(span.samples.len(), 240_000);
    }

    #[test]
    fn the_search_stops_at_the_end_of_the_span() {
        // The push that fills the second span also holds samples after its end.
        let silences = [(479_680, 480_160, 0.0)];
        let mut stream = Signal::new(loud_except(&silences));
        assert_eq!(lengths(&stream.until(480_256, None)), [240_000, 240_000]);
    }

    #[test]
    fn a_tail_under_the_minimum_after_a_quiet_cut_is_dropped() {
        // An accepted loss: the speech ends 688 samples after the cut.
        let silences = [(239_200, 239_680, 0.0)];
        let mut stream = Signal::new(loud_except(&silences));
        let end = SpeechEvent::End { at_sample: 240_128 };
        assert_eq!(lengths(&stream.until(240_128, Some(end))), [239_440]);
        assert_eq!(stream.until(260_096, None), []);
    }

    #[test]
    fn a_frame_at_the_quiet_level_is_not_quiet() {
        // One such sample in a silent frame gives an RMS of exactly `QUIET_RMS`.
        let spike = f32::from_bits(0x3e60_58df);
        let mut frame = [0.0; QUIET_FRAME_SAMPLES];
        frame[0] = spike;
        assert_eq!(rms(&frame), QUIET_RMS);

        let span = first_cut(&[(224_320, 224_321, spike), (224_321, 224_800, 0.0)]);
        assert_eq!(span.samples.len(), 240_000);
    }

    #[test]
    fn the_deepest_silence_wins() {
        let span = first_cut(&[(216_000, 220_800, 0.005), (228_000, 232_800, 0.0)]);
        assert_eq!(span.samples.len(), 230_320);
        // Also when the deeper silence comes first.
        let span = first_cut(&[(216_000, 220_800, 0.0), (228_000, 232_800, 0.005)]);
        assert_eq!(span.samples.len(), 218_320);
    }

    #[test]
    fn with_equal_depth_the_later_silence_wins() {
        let span = first_cut(&[(216_000, 220_800, 0.0), (228_000, 232_800, 0.0)]);
        assert_eq!(span.samples.len(), 230_320);
    }

    #[test]
    fn the_cut_is_in_the_middle_of_an_odd_stretch() {
        let span = first_cut(&[(224_320, 227_680, 0.0)]);
        assert_eq!(span.samples.len(), 226_000);
    }

    /// Length of the 60 s clip of one long monologue.
    const MONOLOGUE_SAMPLES: u64 = 960_000;

    /// A sample of that clip: 200 ms silences every 4 s from 2 s on. No two
    /// samples are equal, so a test can tell which samples a span holds.
    fn monologue(at: u64) -> f32 {
        let silent = at
            .checked_sub(32_000)
            .is_some_and(|since| since % 64_000 < 3_200 && since / 64_000 < 15);
        if silent {
            (at as f64 * 0.000_000_001) as f32
        } else {
            (0.5 + at as f64 * 0.000_000_5) as f32
        }
    }

    fn monologue_spans() -> Vec<Span> {
        let end = SpeechEvent::End {
            at_sample: MONOLOGUE_SAMPLES,
        };
        Signal::new(monologue).until(MONOLOGUE_SAMPLES, Some(end))
    }

    #[test]
    fn quiet_cut_loses_and_repeats_no_sample() {
        let mut next = 0_u64;
        for span in monologue_spans() {
            let to = next + span.samples.len() as u64;
            let clip: Vec<f32> = (next..to).map(monologue).collect();
            assert!(span.samples == clip, "the span from sample {next} differs");
            next = to;
        }
        assert_eq!(next, MONOLOGUE_SAMPLES);
    }

    #[test]
    fn sixty_second_monologue_cut_counts() {
        let spans = monologue_spans();
        assert_eq!(
            lengths(&spans),
            [225_760, 240_000, 208_720, 240_000, 45_520]
        );
        assert_eq!(
            spans.iter().map(|s| s.forced).collect::<Vec<_>>(),
            [true, true, true, true, false]
        );
        let quiet = spans
            .iter()
            .filter(|s| s.forced && s.samples.len() < CUT_SPAN_SAMPLES)
            .count();
        let exact = spans
            .iter()
            .filter(|s| s.forced && s.samples.len() == CUT_SPAN_SAMPLES)
            .count();
        eprintln!("60 s monologue: {quiet} quiet cuts, {exact} exact cuts");
        assert_eq!((quiet, exact), (2, 2));
    }
}
