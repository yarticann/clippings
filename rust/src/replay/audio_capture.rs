use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use wasapi::{DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat, initialize_mta};

use super::audio_diagnostics::{CaptureDiagnostics, PacketMetadata, PacketTiming};

const QUEUE_BLOCKS: usize = 8;
const TARGET_RATE: u32 = 48_000;
const TARGET_CHANNELS: usize = 2;
const BUFFER_DURATION_HNS: i64 = 3_500_000; // 350 ms

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CaptureKind {
    PlaybackLoopback,
    Microphone,
}

impl CaptureKind {
    fn device_direction(self) -> Direction {
        match self {
            Self::PlaybackLoopback => Direction::Render,
            Self::Microphone => Direction::Capture,
        }
    }
}

#[derive(Clone, Debug)]
pub struct CaptureEndpoint {
    pub device_id: String,
    pub stream_id: u32,
    pub kind: CaptureKind,
}

#[derive(Debug)]
pub struct CapturedAudioBlock {
    pub stream_id: u32,
    /// Device position of the first frame, in device frames.
    pub device_frame_position: u64,
    /// Original WASAPI QPC timestamp in 100 ns units.
    pub qpc_timestamp_hns: u64,
    pub frame_count: usize,
    /// WASAPI QPC position in 100 ns units, converted to microseconds.
    /// This shares the system performance-counter timeline used by DXGI/QPC.
    pub qpc_pts_us: u64,
    /// Interleaved 48 kHz stereo float samples.
    pub samples: Vec<f32>,
    /// Original WASAPI flag, excluding local queue overflow.
    pub data_discontinuity: bool,
    pub discontinuity: bool,
    pub timestamp_error: bool,
    /// Optional diagnostic observation taken just after GetBuffer returns.
    pub capture_read_qpc_us: Option<u64>,
}

#[derive(Debug)]
pub enum CaptureMessage {
    Started { stream_id: u32 },
    Block(CapturedAudioBlock),
    Failed { stream_id: u32, error: String },
}

pub struct CaptureWorker {
    receiver: Receiver<CaptureMessage>,
    stop: Arc<AtomicBool>,
    dropped_blocks: Arc<AtomicU64>,
    timing: Arc<Mutex<PacketTiming>>,
    join: Option<JoinHandle<()>>,
}

impl CaptureWorker {
    pub fn spawn(endpoint: CaptureEndpoint) -> Result<Self, String> {
        let (sender, receiver) = mpsc::sync_channel(QUEUE_BLOCKS);
        let stop = Arc::new(AtomicBool::new(false));
        let dropped_blocks = Arc::new(AtomicU64::new(0));
        let timing = Arc::new(Mutex::new(PacketTiming::default()));
        let thread_timing = Arc::clone(&timing);
        let thread_stop = Arc::clone(&stop);
        let thread_dropped = Arc::clone(&dropped_blocks);
        let name = format!("clippings-audio-{}", endpoint.stream_id);
        let failure_stream_id = endpoint.stream_id;

        let join = thread::Builder::new()
            .name(name)
            .spawn(move || {
                if let Err(error) = capture_loop(
                    endpoint,
                    sender.clone(),
                    thread_stop,
                    thread_dropped,
                    thread_timing,
                ) {
                    let _ = sender.try_send(CaptureMessage::Failed {
                        stream_id: failure_stream_id,
                        error,
                    });
                }
            })
            .map_err(|error| format!("spawn WASAPI capture worker: {error}"))?;

        Ok(Self {
            receiver,
            stop,
            dropped_blocks,
            timing,
            join: Some(join),
        })
    }

    pub fn try_recv(&self) -> Result<CaptureMessage, mpsc::TryRecvError> {
        self.receiver.try_recv()
    }

    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> Result<CaptureMessage, mpsc::RecvTimeoutError> {
        self.receiver.recv_timeout(timeout)
    }

    pub fn dropped_blocks(&self) -> u64 {
        self.dropped_blocks.load(Ordering::Relaxed)
    }

    pub fn diagnostics(&self) -> CaptureDiagnostics {
        self.timing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot(self.dropped_blocks())
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for CaptureWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

fn capture_loop(
    endpoint: CaptureEndpoint,
    sender: SyncSender<CaptureMessage>,
    stop: Arc<AtomicBool>,
    dropped_blocks: Arc<AtomicU64>,
    timing: Arc<Mutex<PacketTiming>>,
) -> Result<(), String> {
    let trace_until = (endpoint.kind == CaptureKind::Microphone
        && std::env::var_os("CLIPPINGS_MIC_PACKET_TRACE").is_some())
    .then(|| std::time::Instant::now() + std::time::Duration::from_secs(10));
    initialize_mta()
        .ok()
        .map_err(|error| format!("COM MTA initialization: {error}"))?;
    let enumerator = DeviceEnumerator::new()
        .map_err(|error| format!("create WASAPI device enumerator: {error}"))?;
    let device = if endpoint.device_id.is_empty() && endpoint.kind == CaptureKind::PlaybackLoopback
    {
        enumerator.get_default_device(Direction::Render)
    } else {
        enumerator.get_device(&endpoint.device_id)
    }
    .map_err(|error| format!("open audio endpoint {}: {error}", endpoint.device_id))?;
    if device.get_direction() != endpoint.kind.device_direction() {
        return Err(format!(
            "endpoint direction does not match {:?}",
            endpoint.kind
        ));
    }
    let friendly_name = device
        .get_friendlyname()
        .map_err(|error| format!("read audio endpoint name: {error}"))?;

    let mut client = device
        .get_iaudioclient()
        .map_err(|error| format!("activate audio client for {friendly_name}: {error}"))?;
    let format = WaveFormat::new(
        32,
        32,
        SampleType::Float,
        TARGET_RATE as usize,
        TARGET_CHANNELS,
        None,
    );
    client
        .initialize_client(
            &format,
            Direction::Capture,
            StreamMode::EventsShared {
                autoconvert: true,
                buffer_duration_hns: BUFFER_DURATION_HNS,
            },
            None,
        )
        .map_err(|error| format!("initialize audio stream for {friendly_name}: {error}"))?;
    let event = client
        .set_get_eventhandle()
        .map_err(|error| format!("create audio event for {friendly_name}: {error}"))?;
    let capture = client
        .get_audiocaptureclient()
        .map_err(|error| format!("get capture client for {friendly_name}: {error}"))?;
    client
        .start_stream()
        .map_err(|error| format!("start audio stream for {friendly_name}: {error}"))?;

    if sender
        .try_send(CaptureMessage::Started {
            stream_id: endpoint.stream_id,
        })
        .is_err()
    {
        let _ = client.stop_stream();
        return Ok(());
    }

    let mut queue_overrun = false;
    let result = 'capture: loop {
        if stop.load(Ordering::Acquire) {
            break Ok(());
        }
        if event.wait_for_event(100).is_err() {
            continue;
        }

        // WASAPI may have queued multiple packets for one event. Drain each
        // available packet before sleeping again so the endpoint buffer stays current.
        loop {
            let packet_frames = match capture.get_next_packet_size() {
                Ok(Some(frames)) => frames,
                Ok(None) => break,
                Err(error) => {
                    break 'capture Err(format!("query audio packet for {friendly_name}: {error}"));
                }
            };
            if packet_frames == 0 {
                break;
            }
            let mut bytes = VecDeque::with_capacity(packet_frames as usize * 4 * TARGET_CHANNELS);
            let info = match capture.read_from_device_to_deque(&mut bytes) {
                Ok(info) => info,
                Err(error) => {
                    break 'capture Err(format!("read audio from {friendly_name}: {error}"));
                }
            };
            let capture_read_qpc_us = trace_until
                .filter(|deadline| std::time::Instant::now() < *deadline)
                .and_then(|_| super::qpc_clock::now_microseconds());
            if bytes.is_empty() {
                break;
            }
            // The requested WASAPI format is interleaved 32-bit float stereo.
            // Validate complete stereo frames, then decode contiguous bytes in one
            // pass instead of repeatedly pop_front()'ing a VecDeque.
            if bytes.len() % (4 * TARGET_CHANNELS) != 0 {
                break 'capture Err(format!(
                    "WASAPI returned a packet that is not aligned to 32-bit stereo frames from {friendly_name} ({} bytes)",
                    bytes.len()
                ));
            }

            let raw_bytes = bytes.make_contiguous();
            let mut samples = Vec::with_capacity(raw_bytes.len() / 4);
            for raw in raw_bytes.chunks_exact(4) {
                samples.push(f32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]));
            }
            if samples.iter().any(|sample| !sample.is_finite()) {
                break 'capture Err(format!(
                    "WASAPI returned non-finite float samples from {friendly_name}"
                ));
            }

            let frame_count = samples.len() / TARGET_CHANNELS;
            // Count every captured packet, including packets subsequently dropped by the queue.
            timing
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .observe(PacketMetadata {
                    device_frame_position: info.index,
                    qpc_timestamp_hns: info.timestamp,
                    frame_count: frame_count as u64,
                    timestamp_error: info.flags.timestamp_error,
                    data_discontinuity: info.flags.data_discontinuity,
                });
            let block = CapturedAudioBlock {
                stream_id: endpoint.stream_id,
                device_frame_position: info.index,
                qpc_timestamp_hns: info.timestamp,
                frame_count,
                qpc_pts_us: info.timestamp / 10,
                samples,
                data_discontinuity: info.flags.data_discontinuity,
                discontinuity: info.flags.data_discontinuity || queue_overrun,
                timestamp_error: info.flags.timestamp_error,
                capture_read_qpc_us,
            };
            queue_overrun = false;
            match sender.try_send(CaptureMessage::Block(block)) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    queue_overrun = true;
                    dropped_blocks.fetch_add(1, Ordering::Relaxed);
                }
                Err(TrySendError::Disconnected(_)) => break 'capture Ok(()),
            }
        }
    };

    let stop_result = client
        .stop_stream()
        .map_err(|error| format!("stop audio stream for {friendly_name}: {error}"));
    result.and(stop_result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_worker_queue_is_bounded() {
        assert_eq!(QUEUE_BLOCKS, 8);
    }

    #[test]
    fn capture_kinds_use_expected_endpoint_direction() {
        assert_eq!(
            CaptureKind::PlaybackLoopback.device_direction(),
            Direction::Render
        );
        assert_eq!(
            CaptureKind::Microphone.device_direction(),
            Direction::Capture
        );
    }
}
