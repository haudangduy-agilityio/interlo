//! Resampling contract and the converters behind it.
//!
//! Which side of the audio callback (guardrail 8):
//!
//! - `Resampler::process_into` is CALLBACK SAFE. It writes into a scratch
//!   slice that the caller sized before the stream started (`max_output_len`),
//!   so it never allocates. An implementation must not lock, log or block
//!   either.
//! - `Resampler::process` is CONTROL SIDE ONLY. It grows a `Vec`, which can
//!   allocate, so it belongs to file import, tests and set-up code, never to
//!   the callback.
//! - `resample_sentence` is CONTROL SIDE ONLY too: it converts one whole
//!   sentence for an output.
//! - `PassthroughResampler` and `RateConverter` implement both; the same holds
//!   for every converter added later. `RateConverter` turns any input rate into
//!   `TARGET_SAMPLE_RATE` with everything allocated in `new`.
//! - The ring buffer in `ring.rs` is callback safe on both ends.

use rubato::Resampler as _;

/// Sample rate the recognition pipeline consumes.
pub const TARGET_SAMPLE_RATE: u32 = 16_000;

/// The scratch slice given to `Resampler::process_into` is too short for the
/// output of this block. Nothing was written: a block is never cut short.
/// Plain data, so the callback can return it without allocating.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("scratch buffer holds {capacity} samples; this block needs {needed}")]
pub struct ScratchTooSmall {
    pub needed: usize,
    pub capacity: usize,
}

/// Converts a block of mono f32 samples.
pub trait Resampler {
    /// Most samples one call can produce for `input_len` input samples. The
    /// caller sizes its scratch buffer with this before the stream starts.
    fn max_output_len(&self, input_len: usize) -> usize;

    /// Callback-safe conversion: writes the output to the start of `out` and
    /// returns how many samples were written. Never allocates. When `out` is
    /// shorter than `max_output_len(input.len())` it writes nothing and
    /// returns `ScratchTooSmall`, so a caller counts the failure instead of
    /// playing a cut block.
    fn process_into(&mut self, input: &[f32], out: &mut [f32]) -> Result<usize, ScratchTooSmall>;

    /// Control-side conversion: appends to `out`, growing it when needed (this
    /// can allocate, so never call it from an audio callback).
    fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let start = out.len();
        out.resize(start + self.max_output_len(input.len()), 0.0);
        match self.process_into(input, &mut out[start..]) {
            Ok(written) => out.truncate(start + written),
            // Cannot happen: the slice was sized by `max_output_len`.
            Err(_) => out.truncate(start),
        }
    }
}

/// Copies samples unchanged. Valid when the input already runs at
/// `TARGET_SAMPLE_RATE`.
#[derive(Debug, Clone, Copy, Default)]
pub struct PassthroughResampler;

impl Resampler for PassthroughResampler {
    fn max_output_len(&self, input_len: usize) -> usize {
        input_len
    }

    fn process_into(&mut self, input: &[f32], out: &mut [f32]) -> Result<usize, ScratchTooSmall> {
        let needed = self.max_output_len(input.len());
        let capacity = out.len();
        let Some(dst) = out.get_mut(..needed) else {
            return Err(ScratchTooSmall { needed, capacity });
        };
        dst.copy_from_slice(input);
        Ok(needed)
    }
}

/// Lowest and highest sound-card rate a converter accepts (Hz). A rate far
/// outside this range would size the buffers by an absurd factor.
pub(crate) const MIN_RATE: u32 = 8_000;
pub(crate) const MAX_RATE: u32 = 768_000;

/// A sample rate the converter cannot be built for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("sample rate {0} Hz is not supported")]
pub struct UnsupportedRate(pub u32);

/// Converts mono f32 from any input rate to `TARGET_SAMPLE_RATE`.
///
/// CALLBACK SAFE: everything is allocated in `new`; `process_into` copies,
/// accumulates and runs the FFT converter without allocating. The input block
/// may have any length: samples that do not fill the converter's fixed input
/// chunk wait in an accumulator for the next call. At the target rate the
/// samples pass through unchanged. The converter adds a fixed delay of about
/// 10 ms.
pub struct RateConverter {
    kind: ConverterKind,
}

enum ConverterKind {
    Pass,
    Fft(Box<FftState>),
}

struct FftState {
    fft: rubato::Fft<f32>,
    /// Input samples waiting for a full chunk.
    pending: Box<[f32]>,
    pending_len: usize,
    chunk_in: usize,
    out_max: usize,
}

impl RateConverter {
    pub fn new(rate_in: u32) -> Result<Self, UnsupportedRate> {
        if rate_in == TARGET_SAMPLE_RATE {
            return Ok(Self {
                kind: ConverterKind::Pass,
            });
        }
        if !(MIN_RATE..=MAX_RATE).contains(&rate_in) {
            return Err(UnsupportedRate(rate_in));
        }
        let rate = usize::try_from(rate_in).map_err(|_| UnsupportedRate(rate_in))?;
        // 10 ms of input per chunk; the converter rounds it to a size that fits
        // the rate pair.
        let hint = (rate / 100).max(1);
        let fft = rubato::Fft::<f32>::new(
            rate,
            TARGET_SAMPLE_RATE as usize,
            hint,
            1,
            rubato::FixedSync::Input,
        )
        .map_err(|_| UnsupportedRate(rate_in))?;
        let chunk_in = fft.input_frames_next();
        let out_max = fft.output_frames_max();
        let pending = vec![0.0; fft.input_frames_max().max(chunk_in)].into_boxed_slice();
        Ok(Self {
            kind: ConverterKind::Fft(Box::new(FftState {
                fft,
                pending,
                pending_len: 0,
                chunk_in,
                out_max,
            })),
        })
    }
}

impl Resampler for RateConverter {
    fn max_output_len(&self, input_len: usize) -> usize {
        match &self.kind {
            ConverterKind::Pass => input_len,
            // Worst case: the accumulator already holds `chunk_in - 1` samples.
            ConverterKind::Fft(s) => input_len.div_ceil(s.chunk_in) * s.out_max,
        }
    }

    fn process_into(&mut self, input: &[f32], out: &mut [f32]) -> Result<usize, ScratchTooSmall> {
        let needed = self.max_output_len(input.len());
        let capacity = out.len();
        if capacity < needed {
            return Err(ScratchTooSmall { needed, capacity });
        }
        let s = match &mut self.kind {
            ConverterKind::Pass => {
                out[..needed].copy_from_slice(input);
                return Ok(needed);
            }
            ConverterKind::Fft(s) => s,
        };
        let mut consumed = 0;
        let mut written = 0;
        while consumed < input.len() {
            let take = (s.chunk_in - s.pending_len).min(input.len() - consumed);
            s.pending[s.pending_len..s.pending_len + take]
                .copy_from_slice(&input[consumed..consumed + take]);
            s.pending_len += take;
            consumed += take;
            if s.pending_len < s.chunk_in {
                continue;
            }
            s.pending_len = 0;
            let free = out.len() - written;
            // The scratch size was checked above, so the views and the conversion
            // cannot fail; a failure would drop one chunk without a count.
            let (Ok(src), Ok(mut dst)) = (
                rubato::audioadapter_buffers::direct::InterleavedSlice::new(
                    &s.pending[..s.chunk_in],
                    1,
                    s.chunk_in,
                ),
                rubato::audioadapter_buffers::direct::InterleavedSlice::new_mut(
                    &mut out[written..],
                    1,
                    free,
                ),
            ) else {
                debug_assert!(out.len() >= written, "converter views disagree with sizes");
                continue;
            };
            let converted = s.fft.process_into_buffer(&src, &mut dst, None);
            debug_assert!(converted.is_ok(), "converter refused a full chunk");
            if let Ok((_, produced)) = converted {
                written += produced;
            }
        }
        Ok(written)
    }
}

/// Rate of the made audio of a sentence (Hz).
pub const SENTENCE_SAMPLE_RATE: u32 = 48_000;

/// Converts a whole sentence, mono at `SENTENCE_SAMPLE_RATE`, to `rate_out`.
/// The result starts with the first sample of the sentence and ends with its
/// last one: the converter delay is cut off and the tail is pushed out. Its
/// length is the input length at the new rate, rounded up.
///
/// CONTROL SIDE ONLY: it allocates.
pub fn resample_sentence(sentence: &[f32], rate_out: u32) -> Result<Vec<f32>, UnsupportedRate> {
    let unsupported = UnsupportedRate(rate_out);
    if !(MIN_RATE..=MAX_RATE).contains(&rate_out) {
        return Err(unsupported);
    }
    if rate_out == SENTENCE_SAMPLE_RATE {
        return Ok(sentence.to_vec());
    }
    let mut fft = rubato::Fft::<f32>::new(
        SENTENCE_SAMPLE_RATE as usize,
        rate_out as usize,
        // 10 ms of input per chunk, rounded by the converter to fit the rates.
        SENTENCE_SAMPLE_RATE as usize / 100,
        1,
        rubato::FixedSync::Input,
    )
    .map_err(|_| unsupported)?;
    let input =
        rubato::audioadapter_buffers::direct::InterleavedSlice::new(sentence, 1, sentence.len())
            .map_err(|_| unsupported)?;
    let converted = fft
        .process_all(&input, sentence.len(), None)
        .map_err(|_| unsupported)?;
    Ok(converted.take_data())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    /// Counts allocations made by the current thread only, so tests that run
    /// in parallel do not disturb each other.
    struct CountingAlloc;

    thread_local! {
        static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
    }

    // SAFETY: every call is forwarded unchanged to the system allocator; the
    // only addition is a thread-local counter, which does not allocate. The
    // test `process_into_does_not_allocate` covers this allocator.
    #[allow(unsafe_code)]
    unsafe impl GlobalAlloc for CountingAlloc {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let _ = ALLOCATIONS.try_with(|n| n.set(n.get() + 1));
            System.alloc(layout)
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            System.dealloc(ptr, layout);
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            let _ = ALLOCATIONS.try_with(|n| n.set(n.get() + 1));
            System.realloc(ptr, layout, new_size)
        }
    }

    #[global_allocator]
    static GLOBAL: CountingAlloc = CountingAlloc;

    fn allocations_during<T>(f: impl FnOnce() -> T) -> (T, usize) {
        let before = ALLOCATIONS.with(Cell::get);
        let out = f();
        (out, ALLOCATIONS.with(Cell::get) - before)
    }

    #[test]
    fn rate_converter_rejects_rates_outside_the_range() {
        for rate in [0u32, 7_999, 768_001] {
            assert!(RateConverter::new(rate).is_err(), "{rate} Hz");
        }
        assert!(RateConverter::new(8_000).is_ok());
        assert!(RateConverter::new(768_000).is_ok());
    }

    #[test]
    fn rate_converter_holds_a_short_block_until_a_chunk_is_full() {
        let mut c = RateConverter::new(48_000).unwrap();
        let mut out = vec![0.0f32; c.max_output_len(4_096)];
        // Fewer samples than one chunk: nothing comes out yet.
        assert_eq!(c.process_into(&[0.1; 10], &mut out), Ok(0));
        // Enough to complete the chunk (480 samples at 48 kHz) gives 160 at 16 kHz.
        let produced = c.process_into(&[0.1; 470], &mut out).unwrap();
        assert_eq!(produced, 160);
    }

    /// A 440 Hz tone of `len` samples at `rate`, faded over 2 ms at both ends
    /// of a sentence of `seconds`.
    fn faded_tone(rate: u32, len: usize, seconds: f64) -> Vec<f32> {
        (0..len)
            .map(|i| {
                let t = i as f64 / f64::from(rate);
                let edge = (t / 0.002).min((seconds - t) / 0.002).clamp(0.0, 1.0);
                (0.5 * edge * (std::f64::consts::TAU * 440.0 * t).sin()) as f32
            })
            .collect()
    }

    #[test]
    fn sentence_resample_keeps_both_ends_and_length() {
        // One second and 7 samples: no multiple of a converter chunk.
        const LEN: usize = 48_007;
        let seconds = LEN as f64 / 48_000.0;
        let sentence = faded_tone(48_000, LEN, seconds);
        for (rate, len) in [
            (48_000, 48_007),
            (44_100, 44_107),
            (24_000, 24_004),
            (16_000, 16_003),
        ] {
            let converted = resample_sentence(&sentence, rate).unwrap();

            assert_eq!(converted.len(), len, "{rate} Hz");
            // The same tone at the new rate, sample by sample: nothing shifted,
            // nothing lost at the start or the end.
            let ideal = faded_tone(rate, len, seconds);
            let worst = converted
                .iter()
                .zip(&ideal)
                .map(|(got, want)| (got - want).abs())
                .enumerate()
                .fold((0, 0.0f32), |a, b| if b.1 > a.1 { b } else { a });
            assert!(
                worst.1 < 0.02,
                "{rate} Hz: {} at sample {}",
                worst.1,
                worst.0
            );
            assert_eq!(resample_sentence(&[], rate), Ok(Vec::new()), "{rate} Hz");
        }
        for rate in [0, 7_999, 768_001] {
            assert_eq!(
                resample_sentence(&sentence, rate),
                Err(UnsupportedRate(rate))
            );
        }
    }

    #[test]
    fn target_rate_is_16k() {
        assert_eq!(TARGET_SAMPLE_RATE, 16_000);
    }

    #[test]
    fn passthrough_appends_input() {
        let mut r = PassthroughResampler;
        let mut out = vec![0.5];
        r.process(&[1.0, 2.0], &mut out);
        assert_eq!(out, vec![0.5, 1.0, 2.0]);
    }

    #[test]
    fn process_into_writes_the_block_to_the_start_of_the_scratch() {
        let mut r = PassthroughResampler;
        let mut scratch = [9.0; 4];
        assert_eq!(r.process_into(&[1.0, 2.0], &mut scratch), Ok(2));
        assert_eq!(scratch, [1.0, 2.0, 9.0, 9.0]);
    }

    #[test]
    fn process_into_refuses_a_scratch_that_is_too_short_and_writes_nothing() {
        let mut r = PassthroughResampler;
        let mut scratch = [9.0; 1];
        assert_eq!(
            r.process_into(&[1.0, 2.0], &mut scratch),
            Err(ScratchTooSmall {
                needed: 2,
                capacity: 1
            })
        );
        assert_eq!(scratch, [9.0], "no partial block");
        // The boundary: exactly `max_output_len` samples is enough.
        let mut exact = [0.0; 2];
        assert_eq!(r.process_into(&[1.0, 2.0], &mut exact), Ok(2));
    }

    #[test]
    fn process_into_does_not_allocate() {
        let mut r = PassthroughResampler;
        let input = vec![0.25f32; 480];
        let mut scratch = vec![0.0f32; r.max_output_len(input.len())];
        // Warm-up call so lazy one-time set-up is not counted.
        r.process_into(&input, &mut scratch).unwrap();

        let (result, allocations) = allocations_during(|| {
            let mut last = Ok(0);
            for _ in 0..100 {
                last = r.process_into(&input, &mut scratch);
            }
            last
        });

        assert_eq!(result, Ok(480));
        assert_eq!(allocations, 0, "the callback-safe path allocated");
    }

    #[test]
    fn the_counting_allocator_sees_the_vec_path_grow() {
        // Guards the test above: if the counter were broken it would read 0
        // here too, and the no-allocation result would prove nothing.
        let mut r = PassthroughResampler;
        let input = vec![0.25f32; 480];
        let mut out = Vec::new();
        let ((), allocations) = allocations_during(|| r.process(&input, &mut out));
        assert!(allocations > 0, "the counter did not see an allocation");
    }
}
