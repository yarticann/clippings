use serde::Serialize;
use std::time::{Duration, Instant};

use super::audio_capture::{CaptureEndpoint, CaptureKind, CaptureMessage};
use super::audio_capture_group::CaptureWorkerGroup;
use super::audio_mixer::{AudioMixer, TimedAudioBlock, sanitize_gain};
use super::audio_trace::MicPacketTrace;

pub const PRIMARY_STREAM_ID: u32 = u32::MAX - 10;
pub const FALLBACK_STREAM_ID: u32 = u32::MAX - 11;
const PRIMARY_RETRY_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum MicrophoneStatus {
    StartingPrimary,
    Primary,
    StartingFallback,
    Fallback,
    RecoveringPrimary,
    Unavailable,
}

/// Source levels are measured before mixing. Post-gain values precede the
/// shared mix limiter and therefore are not isolated encoded output levels.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct MicrophoneLevels {
    pub frames_received: u64,
    pub samples_at_or_above_full_scale: u64,
    pub post_gain_samples_at_or_above_full_scale: u64,
    pub input_peak: f32,
    pub post_gain_peak: f32,
    pub applied_gain: f32,
    pub initialization_or_capture_failures: u64,
    pub empty_poll_windows: u64,
    pub mixer_rejections: u64,
    pub input_rms: f32,
    pub post_gain_rms: f32,
    /// Per-channel measurements expose channel imbalance and conversion errors.
    pub input_channel_peak: [f32; 2],
    pub post_gain_channel_peak: [f32; 2],
    pub input_channel_rms: [f32; 2],
    pub post_gain_channel_rms: [f32; 2],
    /// Largest adjacent-sample step per channel, before and after gain.
    pub input_channel_max_step: [f32; 2],
    pub post_gain_channel_max_step: [f32; 2],
    #[serde(skip)]
    sum_squares: f64,
    #[serde(skip)]
    channel_sum_squares: [f64; 2],
    #[serde(skip)]
    channel_sample_count: [u64; 2],
    #[serde(skip)]
    previous_channel_sample: [Option<f32>; 2],
    #[serde(skip)]
    sample_count: u64,
}

impl MicrophoneLevels {
    fn observe(&mut self, samples: &[f32], gain: f32) {
        self.applied_gain = gain;
        self.frames_received += (samples.len() / 2) as u64;
        for (index, &sample) in samples.iter().enumerate() {
            let channel = index % 2;
            let magnitude = sample.abs();
            let post_gain = magnitude * gain;
            self.input_peak = self.input_peak.max(magnitude);
            self.post_gain_peak = self.post_gain_peak.max(post_gain);
            self.input_channel_peak[channel] = self.input_channel_peak[channel].max(magnitude);
            self.post_gain_channel_peak[channel] =
                self.post_gain_channel_peak[channel].max(post_gain);
            self.samples_at_or_above_full_scale += u64::from(magnitude >= 1.0);
            self.post_gain_samples_at_or_above_full_scale += u64::from(post_gain >= 1.0);
            self.sum_squares += f64::from(sample).powi(2);
            self.channel_sum_squares[channel] += f64::from(sample).powi(2);
            self.channel_sample_count[channel] += 1;
            if let Some(previous) = self.previous_channel_sample[channel] {
                let step = (sample - previous).abs();
                self.input_channel_max_step[channel] =
                    self.input_channel_max_step[channel].max(step);
                self.post_gain_channel_max_step[channel] =
                    self.post_gain_channel_max_step[channel].max(step * gain);
            }
            self.previous_channel_sample[channel] = Some(sample);
            self.sample_count += 1;
        }
        if self.sample_count > 0 {
            self.input_rms = (self.sum_squares / self.sample_count as f64).sqrt() as f32;
            self.post_gain_rms = self.input_rms * gain;
        }
        for channel in 0..2 {
            if self.channel_sample_count[channel] > 0 {
                self.input_channel_rms[channel] = (self.channel_sum_squares[channel]
                    / self.channel_sample_count[channel] as f64)
                    .sqrt() as f32;
                self.post_gain_channel_rms[channel] = self.input_channel_rms[channel] * gain;
            }
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct MicrophoneDiagnostics {
    pub status: MicrophoneStatus,
    pub active_device_id: Option<String>,
    pub levels: MicrophoneLevels,
    pub last_error: Option<String>,
}

pub struct MicrophoneCaptureManager {
    workers: CaptureWorkerGroup,
    primary: CaptureEndpoint,
    fallback: Option<CaptureEndpoint>,
    active_stream: Option<u32>,
    status: MicrophoneStatus,
    retry_at: Instant,
    gain: f32,
    fallback_gain: f32,
    levels: MicrophoneLevels,
    last_error: Option<String>,
    trace: Vec<MicPacketTrace>,
}

impl MicrophoneCaptureManager {
    pub fn new(
        primary_device_id: String,
        fallback_device_id: Option<String>,
    ) -> Result<Self, String> {
        Self::with_gain(primary_device_id, fallback_device_id, 1.0)
    }

    pub fn with_gain(
        primary_device_id: String,
        fallback_device_id: Option<String>,
        gain: f32,
    ) -> Result<Self, String> {
        Self::with_gains(primary_device_id, fallback_device_id, gain, gain)
    }

    pub fn with_gains(
        primary_device_id: String,
        fallback_device_id: Option<String>,
        gain: f32,
        fallback_gain: f32,
    ) -> Result<Self, String> {
        // Keep diagnostic gain measurements identical to the gain actually used by the mixer.
        let gain = sanitize_gain(gain);
        let fallback_gain = sanitize_gain(fallback_gain);
        let primary = CaptureEndpoint {
            device_id: primary_device_id,
            stream_id: PRIMARY_STREAM_ID,
            kind: CaptureKind::Microphone,
        };
        let fallback = fallback_device_id.map(|device_id| CaptureEndpoint {
            device_id,
            stream_id: FALLBACK_STREAM_ID,
            kind: CaptureKind::Microphone,
        });
        let mut workers = CaptureWorkerGroup::new();
        let fallback_only = primary.device_id.is_empty();
        let status = if fallback_only {
            workers.add(fallback.clone().ok_or("No microphone selected")?)?;
            MicrophoneStatus::StartingFallback
        } else {
            workers.add(primary.clone())?;
            MicrophoneStatus::StartingPrimary
        };
        Ok(Self {
            workers,
            primary,
            fallback,
            active_stream: None,
            status,
            retry_at: Instant::now() + PRIMARY_RETRY_INTERVAL,
            gain,
            fallback_gain,
            levels: MicrophoneLevels {
                applied_gain: if fallback_only { fallback_gain } else { gain },
                ..Default::default()
            },
            last_error: None,
            trace: Vec::new(),
        })
    }

    pub fn status(&self) -> MicrophoneStatus {
        self.status
    }

    pub fn signal_diagnostics(&self) -> MicrophoneDiagnostics {
        let active_device_id = match self.active_stream {
            Some(PRIMARY_STREAM_ID) => Some(self.primary.device_id.clone()),
            Some(FALLBACK_STREAM_ID) => self.fallback.as_ref().map(|e| e.device_id.clone()),
            _ => None,
        };
        MicrophoneDiagnostics {
            status: self.status,
            active_device_id,
            levels: self.levels,
            last_error: self.last_error.clone(),
        }
    }

    pub fn poll(&mut self, mixer: &mut AudioMixer) -> Vec<String> {
        self.poll_with_qpc_origin(mixer, 0)
    }

    /// Polls microphone capture and maps absolute WASAPI QPC timestamps into
    /// the recording-relative timeline established by the video coordinator.
    pub fn poll_with_qpc_origin(
        &mut self,
        mixer: &mut AudioMixer,
        qpc_origin_us: u64,
    ) -> Vec<String> {
        let mut errors = Vec::new();
        let mut received_samples = false;
        for (stream_id, message) in self.workers.drain_ready() {
            match message {
                CaptureMessage::Started { .. } if stream_id == PRIMARY_STREAM_ID => {
                    self.active_stream = Some(PRIMARY_STREAM_ID);
                    self.status = MicrophoneStatus::Primary;
                    self.workers.remove(FALLBACK_STREAM_ID);
                }
                CaptureMessage::Started { .. } if stream_id == FALLBACK_STREAM_ID => {
                    if self.active_stream.is_none() {
                        self.active_stream = Some(FALLBACK_STREAM_ID);
                    }
                    if self.status != MicrophoneStatus::Primary {
                        self.status = MicrophoneStatus::Fallback;
                    }
                }
                CaptureMessage::Block(block) if self.active_stream == Some(stream_id) => {
                    received_samples = true;
                    self.levels.observe(
                        &block.samples,
                        if stream_id == FALLBACK_STREAM_ID {
                            self.fallback_gain
                        } else {
                            self.gain
                        },
                    );
                    let mut trace =
                        block
                            .capture_read_qpc_us
                            .map(|capture_read_qpc_us| MicPacketTrace {
                                stream_id,
                                device_frame_position: block.device_frame_position,
                                qpc_timestamp_hns: block.qpc_timestamp_hns,
                                frame_count: block.frame_count,
                                capture_read_qpc_us,
                                mixer_received_qpc_us: super::qpc_clock::now_microseconds(),
                                timestamp_error: block.timestamp_error,
                                discontinuity: block.discontinuity,
                                placement: None,
                                error: None,
                            });
                    let mut timed = TimedAudioBlock::from(block);
                    if timed.pts_us < qpc_origin_us {
                        if let Some(mut trace) = trace {
                            trace.error = Some("Packet precedes recording origin".into());
                            if self.trace.len() < 256 {
                                self.trace.push(trace);
                            }
                        }
                        continue;
                    }
                    timed.pts_us -= qpc_origin_us;
                    match mixer.push_with_placement(timed) {
                        Ok(placement) => {
                            if let Some(trace) = &mut trace {
                                trace.placement = Some(placement);
                            }
                        }
                        Err(error) => {
                            self.levels.mixer_rejections += 1;
                            if let Some(trace) = &mut trace {
                                trace.error = Some(error.into());
                            }
                            errors.push(format!("microphone stream {stream_id}: {error}"));
                        }
                    }
                    if let Some(trace) = trace {
                        if self.trace.len() < 256 {
                            self.trace.push(trace);
                        }
                    }
                }
                CaptureMessage::Block(_) => {}
                CaptureMessage::Failed { error, .. } => {
                    self.levels.initialization_or_capture_failures += 1;
                    self.last_error = Some(error.clone());
                    errors.push(format!("microphone stream {stream_id}: {error}"));
                    self.workers.remove(stream_id);
                    if stream_id == PRIMARY_STREAM_ID {
                        if self.active_stream == Some(FALLBACK_STREAM_ID) {
                            self.status = MicrophoneStatus::Fallback;
                            self.retry_at = Instant::now() + PRIMARY_RETRY_INTERVAL;
                            continue;
                        }
                        if self.active_stream == Some(PRIMARY_STREAM_ID) {
                            self.active_stream = None;
                        }
                        self.start_fallback(&mut errors);
                    } else if stream_id == FALLBACK_STREAM_ID {
                        if self.active_stream == Some(FALLBACK_STREAM_ID) {
                            self.active_stream = None;
                        }
                        self.status = MicrophoneStatus::Unavailable;
                        self.retry_at = Instant::now() + PRIMARY_RETRY_INTERVAL;
                    }
                }
                CaptureMessage::Started { .. } => {}
            }
        }

        if !self.primary.device_id.is_empty()
            && self.active_stream == Some(FALLBACK_STREAM_ID)
            && !self.workers_has_primary()
            && Instant::now() >= self.retry_at
        {
            let mut probe = self.primary.clone();
            probe.stream_id = PRIMARY_STREAM_ID;
            match self.workers.add(probe) {
                Ok(()) => self.status = MicrophoneStatus::RecoveringPrimary,
                Err(error) => {
                    errors.push(format!("retry primary microphone: {error}"));
                    self.retry_at = Instant::now() + PRIMARY_RETRY_INTERVAL;
                }
            }
        } else if self.active_stream.is_none()
            && self.status == MicrophoneStatus::Unavailable
            && Instant::now() >= self.retry_at
        {
            if self.primary.device_id.is_empty() {
                self.start_fallback(&mut errors);
                self.retry_at = Instant::now() + PRIMARY_RETRY_INTERVAL;
            } else {
                match self.workers.add(self.primary.clone()) {
                    Ok(()) => self.status = MicrophoneStatus::StartingPrimary,
                    Err(error) => {
                        errors.push(format!("restart primary microphone: {error}"));
                        self.retry_at = Instant::now() + PRIMARY_RETRY_INTERVAL;
                    }
                }
            }
        }
        if !received_samples {
            self.levels.empty_poll_windows += 1;
        }
        if let Some(error) = errors.last() {
            self.last_error = Some(error.clone());
        }
        errors
    }

    pub fn take_trace(&mut self) -> Vec<MicPacketTrace> {
        std::mem::take(&mut self.trace)
    }

    pub fn dropped_blocks(&self) -> u64 {
        self.workers.dropped_blocks()
    }

    pub fn diagnostics(&self) -> Vec<super::audio_diagnostics::StreamAudioDiagnostics> {
        self.workers.diagnostics()
    }

    fn workers_has_primary(&self) -> bool {
        self.status == MicrophoneStatus::RecoveringPrimary
            || self.status == MicrophoneStatus::StartingPrimary
            || self.status == MicrophoneStatus::Primary
    }

    fn start_fallback(&mut self, errors: &mut Vec<String>) {
        let Some(fallback) = self.fallback.clone() else {
            self.status = MicrophoneStatus::Unavailable;
            self.retry_at = Instant::now() + PRIMARY_RETRY_INTERVAL;
            return;
        };
        if self.workers.active_streams() > 0 && self.active_stream == Some(FALLBACK_STREAM_ID) {
            return;
        }
        match self.workers.add(fallback) {
            Ok(()) => self.status = MicrophoneStatus::StartingFallback,
            Err(error) => {
                errors.push(format!("start fallback microphone: {error}"));
                self.status = MicrophoneStatus::Unavailable;
                self.retry_at = Instant::now() + PRIMARY_RETRY_INTERVAL;
            }
        }
    }
}

impl Drop for MicrophoneCaptureManager {
    fn drop(&mut self) {
        self.workers.stop_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn microphone_levels_measure_source_and_gain_independently() {
        let mut levels = MicrophoneLevels::default();
        levels.observe(&[0.25, -0.5, 0.75, -1.0], 2.0);
        assert_eq!(levels.frames_received, 2);
        assert_eq!(levels.input_peak, 1.0);
        assert_eq!(levels.post_gain_peak, 2.0);
        assert_eq!(levels.samples_at_or_above_full_scale, 1);
        assert_eq!(levels.post_gain_samples_at_or_above_full_scale, 3);
        assert_eq!(levels.applied_gain, 2.0);
        assert_eq!(levels.input_channel_peak, [0.75, 1.0]);
        assert_eq!(levels.post_gain_channel_peak, [1.5, 2.0]);
        assert!((levels.input_channel_rms[0] - 0.55901694).abs() < 0.0001);
        assert!((levels.input_channel_rms[1] - 0.7905694).abs() < 0.0001);
        assert!((levels.post_gain_channel_rms[0] - 1.1180339).abs() < 0.0001);
        assert!((levels.post_gain_channel_rms[1] - 1.5811388).abs() < 0.0001);
        assert_eq!(levels.input_channel_max_step, [0.5, 0.5]);
        assert_eq!(levels.post_gain_channel_max_step, [1.0, 1.0]);
    }
}
