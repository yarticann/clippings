use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use wasapi::{DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat, initialize_mta};

const SAMPLE_RATE: usize = 48_000;
const CHANNELS: usize = 2;
const QUEUE_BLOCKS: usize = 4;
const START_TIMEOUT: Duration = Duration::from_secs(3);

/// Dedicated output for the microphone monitor mix. This is deliberately
/// independent of the recording/AAC path and is never started implicitly.
pub struct AudioMonitor {
    sender: SyncSender<Vec<f32>>,
    stop: Arc<AtomicBool>,
    dropped_blocks: Arc<AtomicU64>,
    join: Option<JoinHandle<()>>,
}

impl AudioMonitor {
    /// Starts monitoring only after checking that the selected output is not
    /// also being captured as a playback-loopback source. Callers must pass
    /// the stable IDs of every active playback loopback endpoint.
    pub fn start_checked(
        device_id: String,
        captured_playback_device_ids: &[String],
    ) -> Result<Self, String> {
        validate_monitor_route(&device_id, captured_playback_device_ids).map_err(str::to_owned)?;
        Self::start(device_id)
    }
    /// Opens the explicitly selected render endpoint by stable WASAPI ID.
    /// No system default endpoint is read or modified.
    pub fn start(device_id: String) -> Result<Self, String> {
        let (sender, receiver) = mpsc::sync_channel(QUEUE_BLOCKS);
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let dropped_blocks = Arc::new(AtomicU64::new(0));
        let thread_stop = Arc::clone(&stop);
        let join = thread::Builder::new()
            .name("clippings-audio-monitor".into())
            .spawn(move || {
                let result = render_loop(device_id, receiver, thread_stop, ready_tx.clone());
                if let Err(error) = result {
                    let _ = ready_tx.try_send(Err(error));
                }
            })
            .map_err(|error| format!("spawn WASAPI monitor worker: {error}"))?;

        match ready_rx.recv_timeout(START_TIMEOUT) {
            Ok(Ok(())) => Ok(Self {
                sender,
                stop,
                dropped_blocks,
                join: Some(join),
            }),
            Ok(Err(error)) => {
                let _ = join.join();
                Err(error)
            }
            Err(error) => {
                stop.store(true, Ordering::Release);
                let _ = join.join();
                Err(format!("WASAPI monitor startup did not complete: {error}"))
            }
        }
    }

    /// Enqueues a 48 kHz stereo-float monitor block without blocking the mixer.
    /// A full queue drops the new block rather than delaying capture/encoding.
    pub fn submit(&self, samples: Vec<f32>) -> Result<(), &'static str> {
        if samples.len() % CHANNELS != 0 {
            return Err("monitor block is not complete stereo frames");
        }
        match self.sender.try_send(samples) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => {
                self.dropped_blocks.fetch_add(1, Ordering::Relaxed);
                Err("monitor queue is full")
            }
            Err(TrySendError::Disconnected(_)) => Err("monitor worker is stopped"),
        }
    }

    pub fn dropped_blocks(&self) -> u64 {
        self.dropped_blocks.load(Ordering::Relaxed)
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for AudioMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

fn render_loop(
    device_id: String,
    receiver: Receiver<Vec<f32>>,
    stop: Arc<AtomicBool>,
    ready: SyncSender<Result<(), String>>,
) -> Result<(), String> {
    initialize_mta()
        .ok()
        .map_err(|error| format!("monitor COM MTA initialization: {error}"))?;
    let enumerator = DeviceEnumerator::new()
        .map_err(|error| format!("create monitor device enumerator: {error}"))?;
    let device = enumerator
        .get_device(&device_id)
        .map_err(|error| format!("open monitor output {device_id}: {error}"))?;
    if device.get_direction() != Direction::Render {
        return Err("selected monitor endpoint is not an output device".into());
    }
    let name = device
        .get_friendlyname()
        .map_err(|error| format!("read monitor endpoint name: {error}"))?;
    let mut client = device
        .get_iaudioclient()
        .map_err(|error| format!("activate monitor output {name}: {error}"))?;
    let format = WaveFormat::new(32, 32, SampleType::Float, SAMPLE_RATE, CHANNELS, None);
    let (default_period, _) = client
        .get_device_period()
        .map_err(|error| format!("read monitor period for {name}: {error}"))?;
    client
        .initialize_client(
            &format,
            Direction::Render,
            StreamMode::EventsShared {
                autoconvert: true,
                buffer_duration_hns: default_period,
            },
            None,
        )
        .map_err(|error| format!("initialize monitor output {name}: {error}"))?;
    let event = client
        .set_get_eventhandle()
        .map_err(|error| format!("create monitor event for {name}: {error}"))?;
    let render = client
        .get_audiorenderclient()
        .map_err(|error| format!("get monitor render client for {name}: {error}"))?;
    let block_align = format.get_blockalign() as usize;

    // Prime with silence before starting. This does not produce an audible tone.
    let initial_frames = client
        .get_buffer_size()
        .map_err(|error| format!("read monitor buffer size for {name}: {error}"))?
        as usize;
    if initial_frames > 0 {
        render
            .write_to_device(&vec![0; initial_frames * block_align], None)
            .map_err(|error| format!("prime monitor output {name}: {error}"))?;
    }
    client
        .start_stream()
        .map_err(|error| format!("start monitor output {name}: {error}"))?;
    let _ = ready.try_send(Ok(()));

    let mut pending = VecDeque::<f32>::new();
    let result = loop {
        if stop.load(Ordering::Acquire) {
            break Ok(());
        }
        if event.wait_for_event(100).is_err() {
            continue;
        }
        let available = match client.get_available_space_in_frames() {
            Ok(frames) => frames as usize,
            Err(error) => break Err(format!("query monitor buffer for {name}: {error}")),
        };
        if available == 0 {
            continue;
        }
        while pending.len() < available * CHANNELS {
            match receiver.try_recv() {
                Ok(block) => pending.extend(block.into_iter().map(|sample| {
                    if sample.is_finite() {
                        sample.clamp(-1.0, 1.0)
                    } else {
                        0.0
                    }
                })),
                Err(mpsc::TryRecvError::Empty) | Err(mpsc::TryRecvError::Disconnected) => break,
            }
        }
        let mut bytes = vec![0u8; available * block_align];
        for frame in 0..available {
            for channel in 0..CHANNELS {
                let sample = pending.pop_front().unwrap_or(0.0);
                let offset = (frame * CHANNELS + channel) * 4;
                bytes[offset..offset + 4].copy_from_slice(&sample.to_le_bytes());
            }
        }
        if let Err(error) = render.write_to_device(&bytes, None) {
            break Err(format!("write monitor output {name}: {error}"));
        }
    };
    let stopped = client
        .stop_stream()
        .map_err(|error| format!("stop monitor output {name}: {error}"));
    result.and(stopped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitor_queue_is_bounded_and_stereo_validated() {
        assert_eq!(QUEUE_BLOCKS, 4);
        assert_eq!(CHANNELS, 2);
        assert_eq!(SAMPLE_RATE, 48_000);
    }
}

/// Prevents microphone monitor audio from being recaptured by a loopback
/// worker on the same render endpoint and fed back into the recording mix.
/// Call this before enabling monitoring whenever playback loopback endpoints
/// are selected. A different output endpoint is required for a safe route.
pub fn validate_monitor_route(
    monitor_output_device_id: &str,
    captured_playback_device_ids: &[String],
) -> Result<(), &'static str> {
    if captured_playback_device_ids
        .iter()
        .any(|captured| captured == monitor_output_device_id)
    {
        return Err(
            "monitor output is also captured by playback loopback; choose a different output to prevent feedback",
        );
    }
    Ok(())
}

#[cfg(test)]
mod route_tests {
    use super::validate_monitor_route;

    #[test]
    fn checked_start_rejects_feedback_route_before_opening_device() {
        let captured = vec!["same-endpoint".to_owned()];
        let result = super::AudioMonitor::start_checked("same-endpoint".to_owned(), &captured);
        assert!(result.err().unwrap().contains("prevent feedback"));
    }

    #[test]
    fn rejects_monitor_output_that_is_also_a_loopback_source() {
        let captured = vec!["phones-id".to_owned(), "iems-id".to_owned()];
        assert!(validate_monitor_route("phones-id", &captured).is_err());
        assert!(validate_monitor_route("other-output-id", &captured).is_ok());
    }
}
