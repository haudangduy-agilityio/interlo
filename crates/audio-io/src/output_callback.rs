//! The headphone callback core: everything the sound card's callbacks do on the
//! headphone output, without any sound card (SL-03).
//!
//! CALLBACK SAFE (guardrail 8). `OutputCallback::fill` moves mono samples from
//! the ring into one interleaved block, on the first two channels. A frame with
//! no sample in the ring stays silent. `OutputFailure::report` takes the error
//! reports of the stream, which the library also sends from the audio thread.
//! Both bodies run inside `realtime::section`, so a debug build counts any
//! allocation or guarded lock taken there. Shared state is atomics only; nothing
//! here blocks, waits or logs.

use crate::realtime;
use crate::ring::RingConsumer;
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

#[derive(Debug, Default)]
struct Counters {
    taken: AtomicU64,
    silent: AtomicU64,
}

/// Reads the callback counters from the control side. Every frame of a block is
/// counted in exactly one of the two.
#[derive(Debug, Clone, Default)]
pub struct OutputCounters {
    inner: Arc<Counters>,
}

impl OutputCounters {
    /// Frames that carried a sample from the ring.
    pub fn frames_taken(&self) -> u64 {
        self.inner.taken.load(Ordering::Relaxed)
    }

    /// Frames played as silence because the ring was empty.
    pub fn silent_frames(&self) -> u64 {
        self.inner.silent.load(Ordering::Relaxed)
    }
}

/// Whether the output is gone. Cheap to clone.
#[derive(Debug, Clone, Default)]
pub struct OutputFailure {
    failed: Arc<AtomicBool>,
}

impl OutputFailure {
    /// Takes one error report of the stream. A lost device and a changed sample
    /// rate mark the output as failed for good. Every other report leaves it
    /// working: an overload only breaks the sound for a moment, and an output
    /// that stops taking samples is the caller's rule.
    pub fn report(&self, kind: cpal::ErrorKind) {
        realtime::section(|| {
            if matches!(
                kind,
                cpal::ErrorKind::DeviceNotAvailable | cpal::ErrorKind::StreamInvalidated
            ) {
                self.failed.store(true, Ordering::Relaxed);
            }
        });
    }

    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }
}

/// Fills the blocks that the sound card plays.
pub struct OutputCallback {
    ring: RingConsumer,
    channels: usize,
    counters: OutputCounters,
}

impl OutputCallback {
    /// A callback for an output of `channels` channels that reads `ring`.
    pub fn new(ring: RingConsumer, channels: NonZeroU16) -> Self {
        Self {
            ring,
            channels: usize::from(channels.get()),
            counters: OutputCounters::default(),
        }
    }

    /// The counter reader; take it before the callback moves to the audio thread.
    pub fn counters(&self) -> OutputCounters {
        self.counters.clone()
    }

    /// Fills one block of interleaved output.
    pub fn fill(&mut self, block: &mut [f32]) {
        realtime::section(|| self.process(block));
    }

    fn process(&mut self, block: &mut [f32]) {
        block.fill(0.0);
        let mut taken = 0;
        let mut silent = 0;
        for frame in block.chunks_exact_mut(self.channels) {
            let Some(sample) = self.ring.pop() else {
                silent += 1;
                continue;
            };
            for slot in frame.iter_mut().take(2) {
                *slot = sample;
            }
            taken += 1;
        }
        let counters = &self.counters.inner;
        counters.taken.fetch_add(taken, Ordering::Relaxed);
        counters.silent.fetch_add(silent, Ordering::Relaxed);
    }
}
