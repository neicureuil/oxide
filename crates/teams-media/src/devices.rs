//! Microphones and speakers of the platform audio device module (CoreAudio, WASAPI, PulseAudio/ALSA).
use libwebrtc::peer_connection_factory::PeerConnectionFactory;
use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;

/// A device the user picked: matched by its platform id, else by name (ids can change across reboots).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceChoice {
    /// CoreAudio `AudioDeviceID`, WASAPI endpoint id, PulseAudio name.
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDevice {
    pub id: String,
    pub name: String,
    /// A microphone, else a speaker.
    pub input: bool,
}

/// Microphones and speakers, defaults excluded; opens the audio device briefly, so not per frame.
pub fn audio_devices() -> Vec<AudioDevice> {
    let factory = PeerConnectionFactory::default();
    if !factory.acquire_platform_adm() {
        return Vec::new();
    }
    let devices = list(&factory);
    factory.release_platform_adm();
    devices
}

pub(crate) fn list(factory: &PeerConnectionFactory) -> Vec<AudioDevice> {
    all(factory)
        .into_iter()
        .filter(|d| !is_system_alias(d))
        .collect()
}

/// Every device the module reports, the system default's alias included.
fn all(factory: &PeerConnectionFactory) -> Vec<AudioDevice> {
    let mut devices = Vec::new();
    for i in 0..factory.recording_devices().max(0) as u16 {
        devices.push(AudioDevice {
            id: factory.recording_device_guid(i),
            name: factory.recording_device_name(i),
            input: true,
        });
    }
    for i in 0..factory.playout_devices().max(0) as u16 {
        devices.push(AudioDevice {
            id: factory.playout_device_guid(i),
            name: factory.playout_device_name(i),
            input: false,
        });
    }
    devices
}

/// The system default's alias at index 0 (id "default" on macOS), which `None` stands for.
fn is_system_alias(device: &AudioDevice) -> bool {
    device.id == "default" || device.name.starts_with("default (")
}

/// Selects the chosen microphone and speaker, else the system default's alias when listed (macOS).
pub(crate) fn apply(
    factory: &PeerConnectionFactory,
    microphone: Option<&DeviceChoice>,
    speaker: Option<&DeviceChoice>,
) {
    let devices = all(factory);
    let find = |choice: Option<&DeviceChoice>, input: bool| {
        let kind = |alias: bool| {
            devices
                .iter()
                .filter(move |d| d.input == input && is_system_alias(d) == alias)
        };
        choice
            .and_then(|choice| {
                kind(false)
                    .find(|d| d.id == choice.id)
                    .or_else(|| kind(false).find(|d| d.name == choice.name))
            })
            .or_else(|| kind(true).next())
            .map(|d| d.id.clone())
    };
    if let Some(id) = find(microphone, true) {
        let ok = factory.set_recording_device_by_guid(&id);
        log::info!("microphone {id}: {ok}");
    }
    if let Some(id) = find(speaker, false) {
        let ok = factory.set_playout_device_by_guid(&id);
        log::info!("speaker {id}: {ok}");
    }
}
