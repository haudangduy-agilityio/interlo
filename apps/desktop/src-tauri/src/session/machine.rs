//! What a session reads, loads and opens on this Mac. Tests pass their own.

use std::path::Path;
use std::time::Duration;

use audio_io::mic::SystemBackend;
use audio_io::{
    read_devices, DeviceInfo, DeviceListError, HeadphoneOpenError, HeadphoneOutput,
    ListeningOutput, MicCapture, MicConfig, SystemOutputBackend,
};
use engine_host::traits::{Recognizer, Synthesizer, Translator, Vad};
use engine_host::{EngineError, OnnxRecognizer, OnnxSynthesizer, OnnxTranslator, OnnxVad};

use crate::commands::setup::{SetupAnswer, SetupCheck};
use crate::session::capture::{self, Microphone, OpenFailed};

/// The engines that one load gives, before the privacy policy has seen them.
pub struct LoadedEngines {
    pub vad: Box<dyn Vad>,
    pub recognizer: Box<dyn Recognizer>,
    pub translator: Box<dyn Translator>,
    pub synthesizer: Box<dyn Synthesizer>,
}

/// The parts of the computer that a session uses.
pub trait Machine: Send + Sync {
    /// One setup check. `meeting_running` is asked when the microphone would be
    /// opened.
    fn setup(&self, meeting_running: &dyn Fn() -> bool) -> SetupAnswer;

    /// Wait until no microphone probe worker is alive, for at most `limit`.
    /// False when one still is: the microphone must not be opened then.
    fn probe_idle(&self, limit: Duration) -> bool;

    /// Load the speech engines from the model folder.
    fn engines(&self, folder: &Path) -> Result<LoadedEngines, EngineError>;

    /// Load the English voice alone from the model folder.
    fn voice(&self, folder: &Path) -> Result<Box<dyn Synthesizer>, EngineError>;

    /// The audio devices as the system lists them now. Opens no microphone.
    fn output_devices(&self) -> Result<Vec<DeviceInfo>, DeviceListError>;

    /// Open the microphone of `config` and start to capture.
    fn open_microphone(&self, config: MicConfig) -> Result<Microphone, OpenFailed>;

    /// Open the output device that has exactly this name as the headphones.
    fn open_headphones(&self, name: &str) -> Result<Box<dyn ListeningOutput>, HeadphoneOpenError>;
}

/// This computer.
#[derive(Default)]
pub struct ThisMac {
    setup: SetupCheck,
}

impl Machine for ThisMac {
    fn setup(&self, meeting_running: &dyn Fn() -> bool) -> SetupAnswer {
        self.setup.answer_system(meeting_running)
    }

    fn probe_idle(&self, limit: Duration) -> bool {
        self.setup.probe_idle(limit)
    }

    fn engines(&self, folder: &Path) -> Result<LoadedEngines, EngineError> {
        let speech = folder.join("asr");
        Ok(LoadedEngines {
            vad: Box::new(OnnxVad::open(&speech.join("vad/vad.onnx"))?),
            recognizer: Box::new(OnnxRecognizer::open(&speech)?),
            translator: Box::new(OnnxTranslator::open(&folder.join("translation"))?),
            synthesizer: Box::new(OnnxSynthesizer::open(&folder.join("voice"))?),
        })
    }

    fn voice(&self, folder: &Path) -> Result<Box<dyn Synthesizer>, EngineError> {
        Ok(Box::new(OnnxSynthesizer::open(&folder.join("voice"))?))
    }

    fn output_devices(&self) -> Result<Vec<DeviceInfo>, DeviceListError> {
        read_devices().map(|snapshot| snapshot.devices)
    }

    fn open_microphone(&self, config: MicConfig) -> Result<Microphone, OpenFailed> {
        capture::open(MicCapture::new(config, Box::new(SystemBackend::new())))
    }

    fn open_headphones(&self, name: &str) -> Result<Box<dyn ListeningOutput>, HeadphoneOpenError> {
        let output = HeadphoneOutput::open(name, &mut SystemOutputBackend::new())?;
        Ok(Box::new(output))
    }
}
