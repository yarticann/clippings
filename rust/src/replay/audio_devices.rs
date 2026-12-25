use wasapi::{DeviceEnumerator, DeviceState, Direction, initialize_mta};

use super::audio_capture::CaptureKind;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AudioEndpointInfo {
    pub device_id: String,
    pub name: String,
    pub kind: CaptureKind,
    pub is_default: bool,
}

pub fn default_playback_endpoint() -> Result<AudioEndpointInfo, String> {
    initialize_mta()
        .ok()
        .map_err(|error| format!("COM MTA initialization: {error}"))?;
    let enumerator = DeviceEnumerator::new()
        .map_err(|error| format!("create WASAPI device enumerator: {error}"))?;
    let device = enumerator
        .get_default_device(Direction::Render)
        .map_err(|error| format!("get default playback endpoint: {error}"))?;
    Ok(AudioEndpointInfo {
        device_id: device
            .get_id()
            .map_err(|error| format!("read default playback endpoint ID: {error}"))?,
        name: device
            .get_friendlyname()
            .map_err(|error| format!("read default playback endpoint name: {error}"))?,
        kind: CaptureKind::PlaybackLoopback,
        is_default: true,
    })
}

pub fn enumerate_audio_endpoints(kind: CaptureKind) -> Result<Vec<AudioEndpointInfo>, String> {
    initialize_mta()
        .ok()
        .map_err(|error| format!("COM MTA initialization: {error}"))?;
    let direction = match kind {
        CaptureKind::PlaybackLoopback => Direction::Render,
        CaptureKind::Microphone => Direction::Capture,
    };
    let enumerator = DeviceEnumerator::new()
        .map_err(|error| format!("create WASAPI device enumerator: {error}"))?;
    let default_id = enumerator
        .get_default_device(direction)
        .and_then(|device| device.get_id())
        .ok();
    let collection = enumerator
        .get_device_collection(direction)
        .map_err(|error| format!("enumerate audio endpoints: {error}"))?;
    let count = collection
        .get_nbr_devices()
        .map_err(|error| format!("count audio endpoints: {error}"))?;
    let mut endpoints = Vec::with_capacity(count as usize);
    for index in 0..count {
        let device = collection
            .get_device_at_index(index)
            .map_err(|error| format!("read audio endpoint {index}: {error}"))?;
        if device
            .get_state()
            .map_err(|error| format!("read audio endpoint state {index}: {error}"))?
            != DeviceState::Active
        {
            continue;
        }
        let device_id = device
            .get_id()
            .map_err(|error| format!("read audio endpoint ID: {error}"))?;
        endpoints.push(AudioEndpointInfo {
            is_default: default_id.as_ref() == Some(&device_id),
            device_id,
            name: device
                .get_friendlyname()
                .map_err(|error| format!("read audio endpoint name: {error}"))?,
            kind,
        });
    }
    Ok(endpoints)
}
