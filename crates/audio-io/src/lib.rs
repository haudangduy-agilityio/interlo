//! audio-io owns audio devices, the device list and setup report, the
//! readiness probe, capture, playback output, resampling and ring buffers.
//!
//! Must never allocate, lock or log in the real-time callback, and must
//! never block capture when a consumer is slow.

pub mod capture;
pub mod device_list;
pub mod devices;
pub mod error;
pub mod headphone_output;
pub mod mic;
pub mod mic_callback;
pub mod output;
pub mod output_callback;
pub mod probe;
pub mod realtime;
pub mod resample;
pub mod ring;
pub mod setup_report;
pub mod topology;

pub use capture::{capture_plan, CaptureError, CaptureMethod, CaptureSource};
pub use device_list::{read_devices, DeviceListError, DeviceSnapshot};
pub use devices::{DeviceInfo, DeviceKind, Transport};
pub use error::AudioIoError;
pub use headphone_output::{
    HeadphoneOpenError, HeadphoneOutput, OutputBackend, OutputBlockHandler, OutputDeviceEntry,
    OutputErrorHandler, OutputFormat, SystemOutputBackend,
};
pub use mic::{select_input, MicBackend, MicCapture, MicConfig};
pub use mic_callback::{
    InputLevel, MicCallback, MicCounters, MicSetupError, MicStats, MAX_CHUNK_FRAMES,
};
pub use output::{
    check_listening_device, default_headphones, AudioOutput, ListeningOutput, OutputError,
};
pub use output_callback::{OutputCallback, OutputCounters, OutputFailure};
pub use probe::{
    probe_setup, read_system_macos_version, ProbeEnv, ProbeGate, ProbeOutcome, SystemEnv,
};
pub use resample::{
    resample_sentence, RateConverter, Resampler, UnsupportedRate, SENTENCE_SAMPLE_RATE,
    TARGET_SAMPLE_RATE,
};
pub use ring::{ring_buffer, RingConsumer, RingProducer};
pub use setup_report::{
    build_report, mic_permission_from_error, microphone, InputOpenError, MicPermission, ModelState,
    SetupFacts, SetupFix, SetupItem, SetupItemId, SetupReport, SetupState, SetupWarning,
};
pub use topology::{
    plan_topology, AudioPlan, AudioRole, ChosenDevices, MeetingMode, ProblemClass, RoutingProblem,
    TopologyError, TopologyFacts,
};
