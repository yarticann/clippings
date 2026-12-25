//! Independent microphone preview. No video, replay, mixer or AAC is started.
use crate::replay::audio_capture::{CaptureEndpoint, CaptureKind, CaptureMessage, CaptureWorker};
use crate::replay::audio_devices::default_playback_endpoint;
use crate::replay::audio_monitor::AudioMonitor;
use crate::settings::AudioSettings;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const RETRY: Duration = Duration::from_secs(5);
const WAIT: Duration = Duration::from_millis(100);

pub struct MicrophoneMonitor {
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<String>>,
    thread: Option<JoinHandle<()>>,
}

fn route(settings: &AudioSettings, default: Option<&str>) -> Result<String, String> {
    let output = settings
        .monitor_output_device_id
        .as_deref()
        .or(default)
        .ok_or("No monitor output is available")?;
    if settings
        .playback_devices
        .iter()
        .filter(|d| d.enabled)
        .any(|d| {
            let id = if d.device_id.is_empty() {
                default
            } else {
                Some(d.device_id.as_str())
            };
            id == Some(output)
        })
    {
        return Err("Monitor output is also captured as desktop audio. Select a different output or disable that playback source.".into());
    }
    Ok(output.to_owned())
}

fn set_status(status: &Mutex<String>, value: impl Into<String>) {
    if let Ok(mut current) = status.lock() {
        *current = value.into();
    }
}

fn wait_retry(stop: &AtomicBool) {
    let until = Instant::now() + RETRY;
    while !stop.load(Ordering::Acquire) && Instant::now() < until {
        thread::sleep(WAIT);
    }
}

impl MicrophoneMonitor {
    pub fn start(settings: AudioSettings) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new("Starting microphone monitoring…".into()));
        let thread_stop = Arc::clone(&stop);
        let thread_status = Arc::clone(&status);
        let thread = thread::Builder::new()
            .name("clippings-mic-preview".into())
            .spawn(move || run(settings, &thread_stop, &thread_status))
            .map_err(|e| format!("Could not start microphone monitoring: {e}"))?;
        Ok(Self {
            stop,
            status,
            thread: Some(thread),
        })
    }

    pub fn status(&self) -> String {
        self.status
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| "Monitor status unavailable".into())
    }
}

impl Drop for MicrophoneMonitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(settings: AudioSettings, stop: &AtomicBool, status: &Mutex<String>) {
    let primary = settings.microphone_device_id.as_deref();
    if primary.is_none() && settings.fallback_microphone_device_id.is_none() {
        set_status(status, "Select a microphone to monitor.");
        return;
    }
    while !stop.load(Ordering::Acquire) {
        let default = default_playback_endpoint().ok().map(|d| d.device_id);
        let output = match route(&settings, default.as_deref()) {
            Ok(output) => output,
            Err(error) => {
                set_status(status, error);
                wait_retry(stop);
                continue;
            }
        };
        let monitor = match AudioMonitor::start(output) {
            Ok(monitor) => monitor,
            Err(error) => {
                set_status(
                    status,
                    format!("Monitor output unavailable: {error}. Retrying."),
                );
                wait_retry(stop);
                continue;
            }
        };
        // The fallback is explicit in Settings. Probe primary again after five seconds.
        let mut fallback = primary.is_none();
        while !stop.load(Ordering::Acquire) {
            let (id, volume) = if fallback {
                let Some(id) = settings.fallback_microphone_device_id.as_deref() else {
                    break;
                };
                (id, settings.fallback_microphone_volume_percent)
            } else {
                (
                    primary.unwrap_or_default(),
                    settings.microphone_volume_percent,
                )
            };
            let endpoint = CaptureEndpoint {
                device_id: id.into(),
                stream_id: 1,
                kind: CaptureKind::Microphone,
            };
            let capture = match CaptureWorker::spawn(endpoint) {
                Ok(capture) => capture,
                Err(error) => {
                    set_status(status, format!("Monitor microphone unavailable: {error}"));
                    break;
                }
            };
            let started = Instant::now();
            let mut input_failed = false;
            let mut output_failed = false;
            while !stop.load(Ordering::Acquire) {
                if fallback && primary.is_some() && started.elapsed() >= RETRY {
                    break;
                }
                match capture.recv_timeout(WAIT) {
                    Ok(CaptureMessage::Started { .. }) => set_status(
                        status,
                        if fallback {
                            "Monitoring fallback microphone"
                        } else {
                            "Monitoring main microphone"
                        },
                    ),
                    Ok(CaptureMessage::Block(mut block)) => {
                        let gain = volume.min(200) as f32 / 100.0;
                        for sample in &mut block.samples {
                            *sample = if sample.is_finite() {
                                (*sample * gain).clamp(-1.0, 1.0)
                            } else {
                                0.0
                            };
                        }
                        if let Err(error) = monitor.submit(block.samples) {
                            if error != "monitor queue is full" {
                                set_status(status, format!("Monitor output disconnected: {error}"));
                                output_failed = true;
                                break;
                            }
                        }
                    }
                    Ok(CaptureMessage::Failed { error, .. }) => {
                        set_status(status, format!("Monitor microphone unavailable: {error}"));
                        input_failed = true;
                        break;
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => {
                        input_failed = true;
                        break;
                    }
                }
            }
            drop(capture);
            if output_failed || stop.load(Ordering::Acquire) {
                break;
            }
            if input_failed && !fallback && settings.fallback_microphone_device_id.is_some() {
                fallback = true;
            } else if fallback && !input_failed {
                fallback = false;
            } else {
                break;
            }
        }
        drop(monitor);
        wait_retry(stop);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::PlaybackDeviceSetting;
    #[test]
    fn monitor_can_start_and_stop_without_capture_or_devices() {
        let monitor = MicrophoneMonitor::start(AudioSettings::default()).unwrap();
        let start = Instant::now();
        drop(monitor);
        assert!(start.elapsed() < Duration::from_secs(2));
    }
    #[test]
    fn monitor_route_rejects_explicit_and_default_loopback() {
        let mut s = AudioSettings::default();
        assert!(route(&s, Some("default")).is_err());
        s.monitor_output_device_id = Some("headphones".into());
        assert_eq!(route(&s, Some("default")).unwrap(), "headphones");
        s.playback_devices.push(PlaybackDeviceSetting {
            device_id: "headphones".into(),
            enabled: true,
            volume_percent: 100,
        });
        assert!(route(&s, Some("default")).is_err());
    }
}
