//! The headphone output: opens one output device by its name and plays the mono
//! frames that the caller writes (SL-03).
//!
//! CONTROL SIDE. This file opens and closes the stream, so it may allocate. The
//! sound card sits behind the `OutputBackend` trait so tests use a fake; the real
//! backend over the audio I/O library is `SystemOutputBackend`.
//!
//! The device always comes from the device list. The library has a second handle
//! that follows the output the system selects, and it would move the voice to
//! the speakers after an unplug, so this file never asks for it.

use crate::output::{AudioOutput, ListeningOutput, OutputError};
use crate::output_callback::{OutputCallback, OutputCounters, OutputFailure};
use crate::resample::{MAX_RATE, MIN_RATE};
use crate::ring::{ring_buffer, RingProducer};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::num::NonZeroU16;

/// Audio the output holds ahead of the device, in ms (starting value). The ring
/// rounds the room up to a power of two.
const OUTPUT_RING_MS: u32 = 100;

/// One device as a backend lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputDeviceEntry {
    pub name: String,
    /// False for a device that cannot play, for example a microphone.
    pub is_output: bool,
}

/// The stream format of a device. Samples are f32, interleaved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

/// Called by the backend for every block to fill, on the audio thread.
pub type OutputBlockHandler = Box<dyn FnMut(&mut [f32]) + Send + 'static>;
/// Called by the backend for every error report of the stream, also on the audio
/// thread.
pub type OutputErrorHandler = Box<dyn Fn(cpal::ErrorKind) + Send + Sync + 'static>;

/// Why the headphone output could not be opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HeadphoneOpenError {
    #[error("no output device has this name")]
    DeviceNotFound,
    #[error("two or more output devices share this name")]
    NameNotUnique,
    #[error("the output device cannot be opened")]
    OpenFailed,
}

/// The sound card, as `HeadphoneOutput` needs it.
pub trait OutputBackend {
    /// Lists the devices, the ones that cannot play included.
    fn devices(&mut self) -> Result<Vec<OutputDeviceEntry>, HeadphoneOpenError>;

    /// The stream format `open` will use for the device at `device`.
    fn format_of(&mut self, device: usize) -> Result<OutputFormat, HeadphoneOpenError>;

    /// Opens and starts a stream with exactly `format` (the value `format_of`
    /// returned). The returned handle owns the stream; dropping it stops the
    /// stream and drops `on_block` before the drop returns.
    fn open(
        &mut self,
        device: usize,
        format: OutputFormat,
        on_block: OutputBlockHandler,
        on_error: OutputErrorHandler,
    ) -> Result<Box<dyn Send>, HeadphoneOpenError>;
}

/// An open stream on the headphones. Dropping it closes the stream.
pub struct HeadphoneOutput {
    sample_rate: u32,
    ring: RingProducer,
    counters: OutputCounters,
    failure: OutputFailure,
    /// Held only to be dropped: the handle owns the stream.
    _stream: Box<dyn Send>,
}

impl HeadphoneOutput {
    /// Opens the output device that has exactly this name.
    pub fn open(name: &str, backend: &mut dyn OutputBackend) -> Result<Self, HeadphoneOpenError> {
        let devices = backend.devices()?;
        let device = only_output_named(&devices, name)?;
        let format = backend.format_of(device)?;
        // The rate sizes the ring, and a sentence has to be converted to it.
        if !(MIN_RATE..=MAX_RATE).contains(&format.sample_rate) {
            return Err(HeadphoneOpenError::OpenFailed);
        }
        let channels = NonZeroU16::new(format.channels).ok_or(HeadphoneOpenError::OpenFailed)?;
        let ring_frames = format.sample_rate.saturating_mul(OUTPUT_RING_MS) / 1000;
        let (ring, consumer) = ring_buffer(ring_frames as usize);
        let mut callback = OutputCallback::new(consumer, channels);
        let counters = callback.counters();
        // Made before the open, so a report that arrives during it is kept.
        let failure = OutputFailure::default();
        let reports = failure.clone();
        let stream = backend.open(
            device,
            format,
            Box::new(move |block| callback.fill(block)),
            Box::new(move |kind| reports.report(kind)),
        )?;
        Ok(Self {
            sample_rate: format.sample_rate,
            ring,
            counters,
            failure,
            _stream: stream,
        })
    }
}

impl AudioOutput for HeadphoneOutput {
    fn write_frames(&mut self, frames: &[f32]) -> Result<usize, OutputError> {
        // The room is read first: the ring drops what does not fit, and a frame
        // that is not taken here must stay with the caller.
        let taken = frames.len().min(self.ring.free());
        if taken == 0 && !frames.is_empty() {
            return Err(OutputError::Stalled);
        }
        self.ring.push_slice(&frames[..taken]);
        Ok(taken)
    }

    /// Does nothing: the callback already owns every written frame and plays it.
    /// A flush neither waits for the device nor discards; dropping the output
    /// cuts the sound.
    fn flush(&mut self) -> Result<(), OutputError> {
        Ok(())
    }
}

impl ListeningOutput for HeadphoneOutput {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn frames_taken(&self) -> u64 {
        self.counters.frames_taken()
    }

    fn silent_frames(&self) -> u64 {
        self.counters.silent_frames()
    }

    fn failed(&self) -> bool {
        self.failure.failed()
    }
}

/// The index of the one output device that has exactly this name. No match and
/// two or more matches are both refused. An empty name matches nothing: a device
/// whose name could not be read has an empty name.
fn only_output_named(
    devices: &[OutputDeviceEntry],
    name: &str,
) -> Result<usize, HeadphoneOpenError> {
    let mut matches = devices
        .iter()
        .enumerate()
        .filter(|(_, d)| d.is_output && !name.is_empty() && d.name == name)
        .map(|(index, _)| index);
    let first = matches.next().ok_or(HeadphoneOpenError::DeviceNotFound)?;
    if matches.next().is_some() {
        return Err(HeadphoneOpenError::NameNotUnique);
    }
    Ok(first)
}

/// The real sound card, through the audio I/O library. Uses each device's
/// default output configuration; the samples are f32.
pub struct SystemOutputBackend {
    host: cpal::Host,
    /// The devices of the last `devices` call, so an index stays valid.
    listed: Vec<cpal::Device>,
}

impl SystemOutputBackend {
    pub fn new() -> Self {
        Self {
            host: cpal::default_host(),
            listed: Vec::new(),
        }
    }

    fn device(&self, index: usize) -> Result<&cpal::Device, HeadphoneOpenError> {
        self.listed
            .get(index)
            .ok_or(HeadphoneOpenError::DeviceNotFound)
    }
}

impl Default for SystemOutputBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl OutputBackend for SystemOutputBackend {
    fn devices(&mut self) -> Result<Vec<OutputDeviceEntry>, HeadphoneOpenError> {
        let listed: Vec<cpal::Device> = self
            .host
            .devices()
            .map_err(|_| HeadphoneOpenError::OpenFailed)?
            .collect();
        let entries = listed
            .iter()
            .map(|d| OutputDeviceEntry {
                name: d
                    .description()
                    .map(|description| description.name().to_string())
                    .unwrap_or_default(),
                is_output: d.supports_output(),
            })
            .collect();
        self.listed = listed;
        Ok(entries)
    }

    fn format_of(&mut self, device: usize) -> Result<OutputFormat, HeadphoneOpenError> {
        let config = self
            .device(device)?
            .default_output_config()
            .map_err(|_| HeadphoneOpenError::OpenFailed)?;
        Ok(OutputFormat {
            sample_rate: config.sample_rate(),
            channels: config.channels(),
        })
    }

    fn open(
        &mut self,
        device: usize,
        format: OutputFormat,
        mut on_block: OutputBlockHandler,
        on_error: OutputErrorHandler,
    ) -> Result<Box<dyn Send>, HeadphoneOpenError> {
        let config = cpal::StreamConfig {
            channels: format.channels,
            sample_rate: format.sample_rate,
            buffer_size: cpal::BufferSize::Default,
        };
        let stream = self
            .device(device)?
            .build_output_stream(
                config,
                move |data: &mut [f32], _: &cpal::OutputCallbackInfo| on_block(data),
                move |error: cpal::Error| on_error(error.kind()),
                None,
            )
            .map_err(|_| HeadphoneOpenError::OpenFailed)?;
        stream.play().map_err(|_| HeadphoneOpenError::OpenFailed)?;
        Ok(Box::new(stream))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resample::resample_sentence;

    /// A card with one output at one rate. It counts the opened streams.
    struct RateCard {
        sample_rate: u32,
        opened: usize,
    }

    impl OutputBackend for RateCard {
        fn devices(&mut self) -> Result<Vec<OutputDeviceEntry>, HeadphoneOpenError> {
            Ok(vec![OutputDeviceEntry {
                name: "Desk headphones".to_string(),
                is_output: true,
            }])
        }

        fn format_of(&mut self, _: usize) -> Result<OutputFormat, HeadphoneOpenError> {
            Ok(OutputFormat {
                sample_rate: self.sample_rate,
                channels: 2,
            })
        }

        fn open(
            &mut self,
            _: usize,
            _: OutputFormat,
            _: OutputBlockHandler,
            _: OutputErrorHandler,
        ) -> Result<Box<dyn Send>, HeadphoneOpenError> {
            self.opened += 1;
            Ok(Box::new(()))
        }
    }

    #[test]
    fn an_output_with_an_unsupported_rate_is_refused() {
        for (sample_rate, supported) in [
            (7_999, false),
            (8_000, true),
            (768_000, true),
            (768_001, false),
            (0, false),
            (u32::MAX, false),
        ] {
            let mut card = RateCard {
                sample_rate,
                opened: 0,
            };

            let opened = HeadphoneOutput::open("Desk headphones", &mut card);

            let refusal = (!supported).then_some(HeadphoneOpenError::OpenFailed);
            assert_eq!(opened.err(), refusal, "{sample_rate} Hz");
            assert_eq!(card.opened, usize::from(supported), "{sample_rate} Hz");
            // An opened output is one that a sentence can be converted for.
            let converts = resample_sentence(&[0.0; 480], sample_rate).is_ok();
            assert_eq!(converts, supported, "{sample_rate} Hz");
        }
    }
}
