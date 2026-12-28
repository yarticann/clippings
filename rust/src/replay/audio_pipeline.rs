use super::audio_capture::{CaptureEndpoint, CaptureKind, CaptureMessage};
use super::audio_capture_group::CaptureWorkerGroup;
use super::audio_diagnostics::StreamAudioDiagnostics;
use super::audio_encoder::AacEncoder;
use super::audio_microphone::{
    FALLBACK_STREAM_ID, MicrophoneCaptureManager, MicrophoneStatus, PRIMARY_STREAM_ID,
};
use super::audio_mixer::{AudioMixer, AudioSourceConfig, TimedAudioBlock};
use super::audio_monitor::AudioMonitor;
use super::audio_trace::{self, MicTraceWindow};
use super::ffmpeg_packet::FfmpegPacket;
use super::multistream::TimedPacket;

pub const AUDIO_TICK_FRAMES: usize = 960;
pub const AUDIO_TICK_DURATION_US: u64 = 20_000;
pub const AUDIO_SAMPLE_RATE: u64 = 48_000;
pub const AUDIO_STREAM_ID: u32 = 1;

pub struct PlaybackAudioSource {
    pub endpoint: CaptureEndpoint,
    pub gain: f32,
    pub enabled: bool,
}

pub struct MicrophoneAudioSource {
    pub primary_device_id: String,
    pub fallback_device_id: Option<String>,
    pub gain: f32,
    pub fallback_gain: f32,
    pub enabled: bool,
    pub monitor: bool,
}

pub struct AudioPipelineConfig {
    /// Absolute WASAPI/DXGI QPC timestamp corresponding to recording PTS zero.
    /// The video coordinator must supply this exact shared-clock origin.
    pub qpc_origin_us: u64,
    pub playback_sources: Vec<PlaybackAudioSource>,
    pub microphone: Option<MicrophoneAudioSource>,
    pub monitor_output_device_id: Option<String>,
    pub aac_bitrate: i64,
    pub warnings: Vec<String>,
}

pub struct AudioTick {
    pub mic_trace: Option<MicTraceWindow>,
    pub pts_us: u64,
    pub packets: Vec<TimedPacket<FfmpegPacket>>,
    pub errors: Vec<String>,
    pub microphone_status: Option<MicrophoneStatus>,
    pub capture_dropped_blocks: u64,
    pub mixer_dropped_blocks: u64,
    pub monitor_dropped_blocks: u64,
    pub recording_peak: f32,
    pub recording_rms: f32,
}

/// Owns the live audio path from WASAPI capture through timestamp alignment,
/// mixing, optional microphone monitoring, and AAC packet production.
///
/// The caller drives tick() on a 20 ms cadence from the recording coordinator.
/// All capture queues remain bounded and capture workers never wait for mixing
/// or encoding. Audio timestamps are normalized against the shared QPC origin.
pub struct AudioPipeline {
    trace_end_pts_us: Option<u64>,
    qpc_origin_us: u64,
    next_pts_us: u64,
    playback_workers: CaptureWorkerGroup,
    playback_stream_ids: Vec<u32>,
    playback_endpoints: Vec<CaptureEndpoint>,
    playback_retry_at: std::time::Instant,
    pending_warnings: Vec<String>,
    mixer: AudioMixer,
    microphone: Option<MicrophoneCaptureManager>,
    monitor: Option<AudioMonitor>,
    encoder: AacEncoder,
    finished: bool,
}

impl AudioPipeline {
    pub fn mix_signal_diagnostics(&self) -> super::audio_diagnostics::MixSignalDiagnostics {
        self.mixer.signal_diagnostics()
    }

    pub fn microphone_diagnostics(&self) -> Option<super::audio_microphone::MicrophoneDiagnostics> {
        self.microphone
            .as_ref()
            .map(MicrophoneCaptureManager::signal_diagnostics)
    }
    pub fn new(config: AudioPipelineConfig) -> Result<Self, String> {
        let microphone_monitor_enabled = config
            .microphone
            .as_ref()
            .is_some_and(|source| source.monitor);
        if microphone_monitor_enabled != config.monitor_output_device_id.is_some() {
            return Err(
                "microphone monitoring requires both the monitor toggle and an explicit output endpoint"
                    .into(),
            );
        }
        let mut mixer = AudioMixer::new();
        let mut warnings = config.warnings;
        let mut playback_endpoints = Vec::new();
        let mut playback_workers = CaptureWorkerGroup::new();
        let mut playback_stream_ids = Vec::with_capacity(config.playback_sources.len());
        let mut playback_device_ids = Vec::with_capacity(config.playback_sources.len());

        for source in config.playback_sources {
            if source.endpoint.kind != CaptureKind::PlaybackLoopback {
                return Err("playback source must use a render loopback endpoint".into());
            }
            if source.endpoint.stream_id == PRIMARY_STREAM_ID
                || source.endpoint.stream_id == FALLBACK_STREAM_ID
                || source.endpoint.stream_id == AUDIO_STREAM_ID
            {
                return Err(format!(
                    "reserved audio stream ID {}",
                    source.endpoint.stream_id
                ));
            }
            mixer.set_source(
                source.endpoint.stream_id,
                AudioSourceConfig {
                    kind: super::audio_mixer::AudioSourceKind::Playback,
                    gain: source.gain,
                    enabled: source.enabled,
                    monitor: false,
                },
            );
            playback_device_ids.push(source.endpoint.device_id.clone());
            playback_stream_ids.push(source.endpoint.stream_id);
            playback_endpoints.push(source.endpoint.clone());
            if let Err(error) = playback_workers.add(source.endpoint) {
                warnings.push(format!("Playback endpoint could not start: {error}"));
            }
        }

        let microphone = if let Some(source) = config.microphone {
            mixer.set_source(
                PRIMARY_STREAM_ID,
                AudioSourceConfig {
                    kind: super::audio_mixer::AudioSourceKind::Microphone,
                    gain: source.gain,
                    enabled: source.enabled,
                    monitor: source.monitor,
                },
            );
            mixer.set_source(
                FALLBACK_STREAM_ID,
                AudioSourceConfig {
                    kind: super::audio_mixer::AudioSourceKind::Microphone,
                    gain: source.fallback_gain,
                    enabled: source.enabled,
                    monitor: source.monitor,
                },
            );
            match MicrophoneCaptureManager::with_gains(
                source.primary_device_id,
                source.fallback_device_id,
                source.gain,
                source.fallback_gain,
            ) {
                Ok(manager) => Some(manager),
                Err(error) => {
                    warnings.push(format!("Microphone could not start: {error}"));
                    None
                }
            }
        } else {
            None
        };

        let monitor = match config.monitor_output_device_id {
            Some(device_id) => {
                if microphone.as_ref().is_none() {
                    return Err("monitor output was selected without a microphone source".into());
                }
                match AudioMonitor::start_checked(device_id, &playback_device_ids) {
                    Ok(monitor) => Some(monitor),
                    Err(error) => {
                        warnings.push(format!("Microphone monitoring unavailable: {error}"));
                        None
                    }
                }
            }
            None => None,
        };

        let encoder = AacEncoder::new(AUDIO_STREAM_ID, config.aac_bitrate)?;
        Ok(Self {
            trace_end_pts_us: None,
            qpc_origin_us: config.qpc_origin_us,
            next_pts_us: 0,
            playback_workers,
            playback_stream_ids,
            playback_endpoints,
            playback_retry_at: std::time::Instant::now() + std::time::Duration::from_secs(5),
            pending_warnings: warnings,
            mixer,
            microphone,
            monitor,
            encoder,
            finished: false,
        })
    }

    /// Produces one 20 ms recording-relative audio window. The recording
    /// coordinator must call this at a stable 20 ms cadence.
    pub fn tick(&mut self) -> Result<AudioTick, String> {
        if self.finished {
            return Err("audio pipeline is already finished".into());
        }

        let mut errors = std::mem::take(&mut self.pending_warnings);
        let messages = self.playback_workers.drain_ready();
        let mut failed_streams = Vec::new();
        for (stream_id, message) in messages {
            match message {
                CaptureMessage::Started { .. } => {}
                CaptureMessage::Block(block) => {
                    if let Some(timed) = normalize_block(block, self.qpc_origin_us) {
                        if let Err(error) = self.mixer.push(timed) {
                            errors.push(format!("playback stream {stream_id}: {error}"));
                        }
                    }
                }
                CaptureMessage::Failed { error, .. } => {
                    errors.push(format!("playback stream {stream_id}: {error}"));
                    failed_streams.push(stream_id);
                }
            }
        }
        for stream_id in failed_streams {
            self.playback_workers.remove(stream_id);
        }
        if std::time::Instant::now() >= self.playback_retry_at {
            for endpoint in &self.playback_endpoints {
                if !self.playback_workers.contains(endpoint.stream_id) {
                    match self.playback_workers.add(endpoint.clone()) {
                        Ok(()) => errors
                            .push(format!("Playback endpoint {} retrying", endpoint.device_id)),
                        Err(error) => errors.push(format!("Playback endpoint retry: {error}")),
                    }
                }
            }
            self.playback_retry_at = std::time::Instant::now() + std::time::Duration::from_secs(5);
        }

        if let Some(microphone) = &mut self.microphone {
            // Endpoint failures are recoverable by the microphone manager.
            // Treating them as fatal here prevents its fallback and retry logic
            // from ever running. The manager retains the latest error for diagnostics.
            errors.extend(microphone.poll_with_qpc_origin(&mut self.mixer, self.qpc_origin_us));
        }

        let packets_received = self
            .microphone
            .as_mut()
            .map(|m| m.take_trace())
            .unwrap_or_default();
        let trace_active = self
            .trace_end_pts_us
            .is_some_and(|end| self.next_pts_us < end);
        let mut mic_trace = trace_active.then(|| MicTraceWindow {
            pts_us: self.next_pts_us,
            frames: AUDIO_TICK_FRAMES,
            packets: packets_received,
            primary_spans: self.mixer.trace_window(
                PRIMARY_STREAM_ID,
                self.next_pts_us,
                AUDIO_TICK_FRAMES,
            ),
            fallback_spans: self.mixer.trace_window(
                FALLBACK_STREAM_ID,
                self.next_pts_us,
                AUDIO_TICK_FRAMES,
            ),
            aac_packets: Vec::new(),
        });
        let output = self.mixer.render(self.next_pts_us, AUDIO_TICK_FRAMES);
        let monitor_dropped_blocks = if let Some(monitor) = &self.monitor {
            if let Err(error) = monitor.submit(output.monitor) {
                errors.push(format!("microphone monitor: {error}"));
            }
            monitor.dropped_blocks()
        } else {
            0
        };
        let recording_peak = output
            .recording
            .iter()
            .fold(0.0f32, |peak, sample| peak.max(sample.abs()));
        let recording_rms = if output.recording.is_empty() {
            0.0
        } else {
            (output
                .recording
                .iter()
                .map(|sample| (*sample as f64) * (*sample as f64))
                .sum::<f64>()
                / output.recording.len() as f64)
                .sqrt() as f32
        };
        let packets = self.encoder.push_interleaved(&output.recording)?;
        if let Some(trace) = &mut mic_trace {
            trace.aac_packets = packets.iter().map(|p| (p.pts_us, p.duration_us)).collect();
        }
        let tick_pts_us = self.next_pts_us;
        self.next_pts_us = self.next_pts_us.saturating_add(AUDIO_TICK_DURATION_US);

        let capture_dropped_blocks = self.playback_workers.dropped_blocks()
            + self
                .microphone
                .as_ref()
                .map_or(0, MicrophoneCaptureManager::dropped_blocks);
        let mixer_dropped_blocks = self
            .playback_stream_ids
            .iter()
            .map(|stream_id| self.mixer.dropped_blocks(*stream_id))
            .sum::<u64>()
            + [PRIMARY_STREAM_ID, FALLBACK_STREAM_ID]
                .iter()
                .map(|stream_id| self.mixer.dropped_blocks(*stream_id))
                .sum::<u64>();

        Ok(AudioTick {
            mic_trace,
            pts_us: tick_pts_us,
            packets,
            errors,
            microphone_status: self
                .microphone
                .as_ref()
                .map(MicrophoneCaptureManager::status),
            capture_dropped_blocks,
            mixer_dropped_blocks,
            monitor_dropped_blocks,
            recording_peak,
            recording_rms,
        })
    }

    /// Stops capture and monitoring, then flushes the final AAC frame and delay.
    pub fn finish(&mut self) -> Result<Vec<TimedPacket<FfmpegPacket>>, String> {
        if self.finished {
            return Ok(Vec::new());
        }
        self.finished = true;
        self.playback_workers.stop_all();
        self.microphone.take();
        if let Some(mut monitor) = self.monitor.take() {
            monitor.stop();
        }
        self.encoder.finish()
    }

    pub fn codec_parameters(&self) -> Result<super::ffmpeg_packet::CodecParameters, String> {
        self.encoder.owned_codec_parameters()
    }

    pub fn time_base(&self) -> ffmpeg_sys_next::AVRational {
        self.encoder.time_base()
    }

    pub fn next_pts_us(&self) -> u64 {
        self.next_pts_us
    }

    /// Snapshot active capture workers and their mixer-side late counts.
    pub fn diagnostics(&self) -> Vec<StreamAudioDiagnostics> {
        let mut streams = self.playback_workers.diagnostics();
        if let Some(microphone) = &self.microphone {
            streams.extend(microphone.diagnostics());
        }
        for stream in &mut streams {
            stream.late = self.mixer.late_stats(stream.stream_id);
        }
        streams
    }

    /// Aligns the first mixer window to the shared QPC timeline before ticking.
    pub fn set_start_pts_us(&mut self, pts_us: u64) -> Result<(), String> {
        if self.next_pts_us != 0 {
            return Err("audio timeline can only be aligned before the first tick".into());
        }
        self.next_pts_us = pts_us;
        if audio_trace::enabled() && self.microphone.is_some() {
            self.trace_end_pts_us = Some(pts_us.saturating_add(10_000_000));
        }
        self.mixer.set_diagnostic_start(pts_us);
        Ok(())
    }

    pub fn set_playback_source(
        &mut self,
        stream_id: u32,
        gain: f32,
        enabled: bool,
    ) -> Result<(), String> {
        if !self.playback_stream_ids.contains(&stream_id) {
            return Err(format!("unknown playback stream ID {stream_id}"));
        }
        self.mixer.set_source(
            stream_id,
            AudioSourceConfig {
                kind: super::audio_mixer::AudioSourceKind::Playback,
                gain,
                enabled,
                monitor: false,
            },
        );
        Ok(())
    }
}

fn normalize_block(
    block: super::audio_capture::CapturedAudioBlock,
    qpc_origin_us: u64,
) -> Option<TimedAudioBlock> {
    if block.qpc_pts_us < qpc_origin_us {
        return None;
    }
    let mut timed = TimedAudioBlock::from(block);
    timed.pts_us -= qpc_origin_us;
    Some(timed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_optional_endpoints_do_not_stop_audio_ticks() {
        let endpoint = |id: &str, stream_id, kind| CaptureEndpoint {
            device_id: id.into(),
            stream_id,
            kind,
        };
        let mut pipeline = AudioPipeline::new(AudioPipelineConfig {
            qpc_origin_us: 0,
            playback_sources: vec![PlaybackAudioSource {
                endpoint: endpoint(
                    "clippings-test-missing-output",
                    2,
                    CaptureKind::PlaybackLoopback,
                ),
                gain: 1.0,
                enabled: true,
            }],
            microphone: Some(MicrophoneAudioSource {
                primary_device_id: "clippings-test-missing-microphone".into(),
                fallback_device_id: Some("clippings-test-missing-fallback".into()),
                gain: 0.5,
                fallback_gain: 1.5,
                enabled: true,
                monitor: false,
            }),
            monitor_output_device_id: None,
            aac_bitrate: 192_000,
            warnings: Vec::new(),
        })
        .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let mut errors = Vec::new();
        while std::time::Instant::now() < deadline {
            errors.extend(pipeline.tick().unwrap().errors);
            if errors.len() >= 3 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(errors.iter().any(|e| e.contains("playback")));
        assert!(errors.iter().any(|e| e.contains("microphone")));
        pipeline.finish().unwrap();
    }

    #[test]
    fn qpc_timestamp_is_normalized_to_recording_origin() {
        let block = super::super::audio_capture::CapturedAudioBlock {
            capture_read_qpc_us: None,
            stream_id: 8,
            device_frame_position: 0,
            qpc_timestamp_hns: 12_500_000,
            frame_count: AUDIO_TICK_FRAMES,
            data_discontinuity: false,
            qpc_pts_us: 1_250_000,
            samples: vec![0.0; AUDIO_TICK_FRAMES * 2],
            discontinuity: false,
            timestamp_error: false,
        };
        let timed = normalize_block(block, 1_000_000).unwrap();
        assert_eq!(timed.pts_us, 250_000);
    }

    #[test]
    fn audio_before_recording_origin_is_discarded() {
        let block = super::super::audio_capture::CapturedAudioBlock {
            capture_read_qpc_us: None,
            stream_id: 8,
            device_frame_position: 0,
            qpc_timestamp_hns: 9_999_990,
            frame_count: AUDIO_TICK_FRAMES,
            data_discontinuity: false,
            qpc_pts_us: 999_999,
            samples: vec![0.0; AUDIO_TICK_FRAMES * 2],
            discontinuity: false,
            timestamp_error: false,
        };
        assert!(normalize_block(block, 1_000_000).is_none());
    }

    #[test]
    fn render_cadence_matches_legacy_twenty_ms_blocks() {
        assert_eq!(AUDIO_TICK_FRAMES, 960);
        assert_eq!(AUDIO_SAMPLE_RATE, 48_000);
        assert_eq!(AUDIO_TICK_DURATION_US, 20_000);
    }
}
