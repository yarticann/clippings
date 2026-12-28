use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use wasapi::{DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat, initialize_mta};

use super::audio_diagnostics::{
    AudioFormat, CaptureDiagnostics, PacketMetadata, PacketTiming, SampleEncoding,
};

const QUEUE_BLOCKS: usize = 8;
const TARGET_RATE: u32 = 48_000;
const TARGET_CHANNELS: usize = 2;
const BUFFER_DURATION_HNS: i64 = 3_500_000; // 350 ms

fn describe_format(format: &WaveFormat) -> AudioFormat {
    let encoding = match format.get_subformat() {
        Ok(SampleType::Float) => SampleEncoding::Float,
        Ok(SampleType::Int) => SampleEncoding::IntegerPcm,
        _ => SampleEncoding::Unknown,
    };
    AudioFormat {
        encoding,
        sample_rate: format.get_samplespersec(),
        channels: format.get_nchannels(),
        container_bits: format.get_bitspersample(),
        valid_bits: format.get_validbitspersample(),
        block_align: format.get_blockalign(),
        channel_mask: format.get_dwchannelmask(),
    }
}

fn is_mixer_format(format: AudioFormat) -> bool {
    format.encoding == SampleEncoding::Float
        && format.sample_rate == TARGET_RATE
        && format.channels as usize == TARGET_CHANNELS
        && format.container_bits == 32
        && format.valid_bits == 32
        && format.block_align == 8
        && format.channel_mask == 3
}

/// Decode only the explicitly requested, successfully initialized WASAPI format.
/// Native endpoint PCM is converted by the shared-mode audio engine.
fn decode_stereo_float32(bytes: &[u8]) -> Option<Vec<f32>> {
    if bytes.len() % (4 * TARGET_CHANNELS) != 0 {
        return None;
    }
    Some(
        bytes
            .chunks_exact(4)
            .map(|raw| f32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
            .collect(),
    )
}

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
    // The endpoint's engine format is diagnostic only. The bytes returned by
    // GetBuffer use the format passed to Initialize, not this mix format.
    let endpoint_mix = client.get_mixformat().ok().as_ref().map(describe_format);
    let format = WaveFormat::new(
        32,
        32,
        SampleType::Float,
        TARGET_RATE as usize,
        TARGET_CHANNELS,
        None,
    );
    let stream_format = describe_format(&format);
    if !is_mixer_format(stream_format) {
        return Err(format!(
            "unsupported capture stream format for {friendly_name}: {stream_format:?}"
        ));
    }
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
    timing
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .set_formats(endpoint_mix, stream_format);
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
            let raw_bytes = bytes.make_contiguous();
            let Some(samples) = decode_stereo_float32(raw_bytes) else {
                timing
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .malformed_packet();
                break 'capture Err(format!(
                    "WASAPI returned a packet not aligned to 32-bit stereo frames from {friendly_name} ({} bytes)",
                    raw_bytes.len()
                ));
            };
            let valid_samples = timing
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .observe_samples(&samples);
            if !valid_samples {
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
    fn stream_format_is_distinct_from_native_endpoint_formats() {
        let stream = describe_format(&WaveFormat::new(32, 32, SampleType::Float, 48_000, 2, None));
        assert!(is_mixer_format(stream));
        for (bits, valid, rate, channels) in [
            (16, 16, 44_100, 1),
            (24, 24, 96_000, 2),
            (32, 24, 48_000, 6),
        ] {
            let native = describe_format(&WaveFormat::new(
                bits,
                valid,
                SampleType::Int,
                rate,
                channels,
                None,
            ));
            assert_eq!(native.encoding, SampleEncoding::IntegerPcm);
            assert_eq!(native.sample_rate, rate as u32);
            assert_eq!(native.channels, channels as u16);
            assert_eq!(native.valid_bits, valid as u16);
            assert!(!is_mixer_format(native));
        }
    }

    #[test]
    fn float_stream_decoding_preserves_amplitude_and_frame_boundaries() {
        let values = [0.0f32, 0.25, -0.5, 1.25, -1.0, 0.75];
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(decode_stereo_float32(&bytes).unwrap(), values);
        for len in [1, 3, 4, 7, 9] {
            assert!(decode_stereo_float32(&bytes[..len]).is_none());
        }
        assert!(decode_stereo_float32(&[]).unwrap().is_empty());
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
