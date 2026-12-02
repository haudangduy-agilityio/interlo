//! The headphone output, tested without a sound card.

// Test helpers outside #[test] functions may unwrap and expect.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use audio_io::{
    default_headphones, ring_buffer, AudioOutput, DeviceInfo, DeviceKind, HeadphoneOpenError,
    HeadphoneOutput, ListeningOutput, OutputBackend, OutputBlockHandler, OutputCallback,
    OutputDeviceEntry, OutputError, OutputErrorHandler, OutputFormat, Transport,
};
use cpal::ErrorKind;
use std::num::NonZeroU16;
use std::path::Path;
use std::sync::{Arc, Mutex};

const STEREO_48K: OutputFormat = OutputFormat {
    sample_rate: 48_000,
    channels: 2,
};

/// What a fake sound card saw. Shared, so a test reads it after the card moved.
#[derive(Default)]
struct CardState {
    /// The device index and format of every opened stream.
    opened: Vec<(usize, OutputFormat)>,
    /// The handlers of the open stream; gone once the stream is closed.
    on_block: Option<OutputBlockHandler>,
    on_error: Option<OutputErrorHandler>,
    closed: bool,
}

/// The handle of a fake stream. Dropping it closes the stream.
struct FakeStream(Arc<Mutex<CardState>>);

impl Drop for FakeStream {
    fn drop(&mut self) {
        let mut state = self.0.lock().unwrap();
        state.on_block = None;
        state.on_error = None;
        state.closed = true;
    }
}

/// A sound card without hardware.
struct FakeCard {
    devices: Vec<(OutputDeviceEntry, OutputFormat)>,
    state: Arc<Mutex<CardState>>,
}

impl FakeCard {
    fn new(devices: Vec<(OutputDeviceEntry, OutputFormat)>) -> Self {
        Self {
            devices,
            state: Arc::default(),
        }
    }
}

fn output(name: &str, format: OutputFormat) -> (OutputDeviceEntry, OutputFormat) {
    let entry = OutputDeviceEntry {
        name: name.to_string(),
        is_output: true,
    };
    (entry, format)
}

fn input_only(name: &str) -> (OutputDeviceEntry, OutputFormat) {
    let entry = OutputDeviceEntry {
        name: name.to_string(),
        is_output: false,
    };
    (entry, STEREO_48K)
}

impl OutputBackend for FakeCard {
    fn devices(&mut self) -> Result<Vec<OutputDeviceEntry>, HeadphoneOpenError> {
        Ok(self
            .devices
            .iter()
            .map(|(entry, _)| entry.clone())
            .collect())
    }

    fn format_of(&mut self, device: usize) -> Result<OutputFormat, HeadphoneOpenError> {
        Ok(self.devices[device].1)
    }

    fn open(
        &mut self,
        device: usize,
        format: OutputFormat,
        on_block: OutputBlockHandler,
        on_error: OutputErrorHandler,
    ) -> Result<Box<dyn Send>, HeadphoneOpenError> {
        let mut state = self.state.lock().unwrap();
        state.opened.push((device, format));
        state.on_block = Some(on_block);
        state.on_error = Some(on_error);
        state.closed = false;
        Ok(Box::new(FakeStream(Arc::clone(&self.state))))
    }
}

fn output_device(name: &str, kind: DeviceKind, is_default_output: bool) -> DeviceInfo {
    DeviceInfo {
        id: format!("id of {name}"),
        name: name.to_string(),
        kind,
        input_channels: 0,
        output_channels: 2,
        transport: Transport::default(),
        is_default_input: false,
        is_default_output,
    }
}

#[test]
fn default_headphones_are_chosen() {
    let devices = [
        output_device("Spare headphones", DeviceKind::Headphones, false),
        output_device("Desk headphones", DeviceKind::Headphones, true),
    ];

    assert_eq!(default_headphones(&devices), Some("Desk headphones"));
}

#[test]
fn other_default_outputs_are_refused() {
    for kind in [
        DeviceKind::BuiltInSpeakers,
        DeviceKind::VirtualInput2ch,
        DeviceKind::VirtualOutput16ch,
        DeviceKind::Other,
    ] {
        let devices = [
            output_device("Spare headphones", DeviceKind::Headphones, false),
            output_device("Default output", kind, true),
        ];

        assert_eq!(default_headphones(&devices), None, "{kind:?}");
    }
    // A combined device and a virtual device with a channel count that names no
    // route, as the device list reports them: neither the headphones inside nor
    // the name makes one of them headphones.
    for (name, transport, channels) in [
        ("Combined headphones", Transport::Other, 4),
        ("Virtual headphones", Transport::Virtual, 6),
    ] {
        let devices = [
            output_device("Spare headphones", DeviceKind::Headphones, false),
            output_device(name, DeviceKind::Other, true)
                .with_transport(transport)
                .with_channels(0, channels),
        ];

        assert_eq!(default_headphones(&devices), None, "{name}");
    }
    let no_default = [output_device(
        "Spare headphones",
        DeviceKind::Headphones,
        false,
    )];
    assert_eq!(default_headphones(&no_default), None);
    assert_eq!(default_headphones(&[]), None);
}

#[test]
fn the_output_backend_never_asks_for_the_default_output() {
    // The default output handle follows the system default, so after an unplug
    // it would play the voice on the speakers.
    let sources = ["src/headphone_output.rs", "src/output_callback.rs"].map(|relative| {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(relative);
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {path:?}: {e}"))
    });

    assert!(
        sources[0].contains(".devices()"),
        "the scanned backend does not list the devices"
    );
    for source in &sources {
        assert!(!source.contains("default_output_device"));
    }
}

#[test]
fn opens_the_named_enumerated_device() {
    let chosen = OutputFormat {
        sample_rate: 44_100,
        channels: 6,
    };
    // A headset can be listed twice under one name: its microphone and its
    // headphones.
    let mut card = FakeCard::new(vec![
        input_only("Desk headphones"),
        output("Desk speakers", STEREO_48K),
        output("Desk headphones", chosen),
    ]);

    let opened = HeadphoneOutput::open("Desk headphones", &mut card);

    assert_eq!(opened.err(), None);
    assert_eq!(card.state.lock().unwrap().opened, [(2, chosen)]);
}

#[test]
fn a_missing_or_repeated_name_is_refused() {
    use HeadphoneOpenError::{DeviceNotFound, NameNotUnique};
    let listed = vec![
        input_only("Desk microphone"),
        output("Desk headphones", STEREO_48K),
        output("Twin headphones", STEREO_48K),
        output("Twin headphones", STEREO_48K),
        // A device whose name could not be read is listed with an empty name.
        output("", STEREO_48K),
    ];
    for (name, refusal) in [
        ("Gone headphones", DeviceNotFound),
        ("desk headphones", DeviceNotFound),
        ("Desk", DeviceNotFound),
        ("Desk microphone", DeviceNotFound),
        ("", DeviceNotFound),
        ("Twin headphones", NameNotUnique),
    ] {
        let mut card = FakeCard::new(listed.clone());

        let opened = HeadphoneOutput::open(name, &mut card);

        assert_eq!(opened.err(), Some(refusal), "{name:?}");
        assert_eq!(card.state.lock().unwrap().opened, [], "{name:?}");
    }
}

/// A card with one output, "Desk headphones", and the output opened on it.
fn open_output(format: OutputFormat) -> (HeadphoneOutput, Arc<Mutex<CardState>>) {
    let mut card = FakeCard::new(vec![output("Desk headphones", format)]);
    let state = Arc::clone(&card.state);
    let opened = HeadphoneOutput::open("Desk headphones", &mut card);
    (opened.expect("the fake output opens"), state)
}

#[test]
fn drop_closes_the_stream() {
    let (output, card) = open_output(STEREO_48K);
    assert!(
        !card.lock().unwrap().closed,
        "the stream closed while the output is held"
    );

    drop(output);

    let card = card.lock().unwrap();
    assert!(card.closed, "the stream stayed open after the drop");
    assert!(card.on_block.is_none(), "the callback outlived the stream");
}

/// A value no test sample has: it marks a slot the callback did not write.
const UNWRITTEN: f32 = 9.0;

#[test]
fn mono_reaches_two_channels() {
    for (channels, expected) in [
        (1, vec![0.25, -0.5]),
        (2, vec![0.25, 0.25, -0.5, -0.5]),
        (4, vec![0.25, 0.25, 0.0, 0.0, -0.5, -0.5, 0.0, 0.0]),
    ] {
        let (mut producer, consumer) = ring_buffer(8);
        producer.push_slice(&[0.25, -0.5]);
        let channel_count = NonZeroU16::new(channels).unwrap();
        let mut callback = OutputCallback::new(consumer, channel_count);
        let mut block = vec![UNWRITTEN; expected.len()];

        callback.fill(&mut block);

        assert_eq!(block, expected, "{channels} channels");
    }
}

#[test]
fn an_empty_ring_gives_counted_silence() {
    let (mut producer, consumer) = ring_buffer(8);
    let mut callback = OutputCallback::new(consumer, NonZeroU16::new(2).unwrap());
    let counters = callback.counters();
    let mut block = [UNWRITTEN; 6];

    callback.fill(&mut block);

    assert_eq!(block, [0.0; 6]);
    assert_eq!((counters.frames_taken(), counters.silent_frames()), (0, 3));

    // One sample for a block of three frames.
    producer.push_slice(&[0.5]);
    let mut block = [UNWRITTEN; 6];

    callback.fill(&mut block);

    assert_eq!(block, [0.5, 0.5, 0.0, 0.0, 0.0, 0.0]);
    assert_eq!((counters.frames_taken(), counters.silent_frames()), (1, 5));
}

/// Lets the fake stereo card take one block of `frames` frames and returns what
/// it played on the first channel.
fn play(card: &Mutex<CardState>, frames: usize) -> Vec<f32> {
    let mut block = vec![UNWRITTEN; frames * 2];
    let mut state = card.lock().unwrap();
    let on_block = state.on_block.as_mut().expect("the stream is open");
    on_block(&mut block);
    block.iter().copied().step_by(2).collect()
}

#[test]
fn write_takes_what_fits_and_stalls_when_full() {
    let (mut output, card) = open_output(OutputFormat {
        sample_rate: 16_000,
        channels: 2,
    });
    // Ten seconds of a ramp, far more than the output holds.
    let sentence: Vec<f32> = (0..160_000).map(|i| i as f32).collect();
    assert_eq!(output.sample_rate(), 16_000);

    let first = output.write_frames(&sentence).unwrap();

    // Room for 100 ms at least, so that a late refill does not break the voice.
    assert!((1_600..sentence.len()).contains(&first), "{first}");
    assert_eq!(
        output.write_frames(&sentence[first..]),
        Err(OutputError::Stalled)
    );
    assert_eq!(output.write_frames(&[]), Ok(0));
    assert_eq!(output.frames_taken(), 0);

    let mut played = play(&card, 100);

    assert_eq!(output.write_frames(&sentence[first..]), Ok(100));
    assert_eq!(output.flush(), Ok(()));
    played.extend(play(&card, first));
    // Every sample once and in order: none lost by the full output or the flush.
    assert_eq!(played, sentence[..first + 100]);
    assert_eq!(output.frames_taken(), (first + 100) as u64);
    assert_eq!(output.silent_frames(), 0);

    play(&card, 10);

    assert_eq!(output.frames_taken(), (first + 100) as u64);
    assert_eq!(output.silent_frames(), 10);
}

#[test]
fn a_format_without_channels_is_refused() {
    let silent_format = OutputFormat {
        sample_rate: 48_000,
        channels: 0,
    };
    let mut card = FakeCard::new(vec![output("Desk headphones", silent_format)]);

    let opened = HeadphoneOutput::open("Desk headphones", &mut card);

    assert_eq!(opened.err(), Some(HeadphoneOpenError::OpenFailed));
    assert_eq!(card.state.lock().unwrap().opened, []);
}

/// The fake card reports `kind` on its open stream.
fn report(card: &Mutex<CardState>, kind: ErrorKind) {
    let state = card.lock().unwrap();
    let on_error = state.on_error.as_ref().expect("the stream is open");
    on_error(kind);
}

#[test]
fn lost_device_and_rate_change_mark_the_output_failed() {
    // What the library reports for a lost device and for a changed sample rate.
    for kind in [ErrorKind::DeviceNotAvailable, ErrorKind::StreamInvalidated] {
        let (output, card) = open_output(STEREO_48K);
        assert!(!output.failed(), "{kind:?}: failed before any report");

        report(&card, kind);

        assert!(output.failed(), "{kind:?}");
        report(&card, ErrorKind::Xrun);
        assert!(output.failed(), "{kind:?}: a later report cleared the mark");
    }
    // An overload and every other report leave the output working. An output
    // that stops taking samples is the caller's rule.
    for kind in [
        ErrorKind::Xrun,
        ErrorKind::DeviceChanged,
        ErrorKind::RealtimeDenied,
        ErrorKind::BackendError,
        ErrorKind::Other,
        ErrorKind::DeviceBusy,
        ErrorKind::HostUnavailable,
        ErrorKind::InvalidInput,
        ErrorKind::PermissionDenied,
        ErrorKind::ResourceExhausted,
        ErrorKind::UnsupportedConfig,
        ErrorKind::UnsupportedOperation,
    ] {
        let (output, card) = open_output(STEREO_48K);

        report(&card, kind);

        assert!(!output.failed(), "{kind:?}");
    }
}
