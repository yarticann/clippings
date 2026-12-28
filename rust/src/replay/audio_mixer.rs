use serde::Serialize;
use std::collections::{BTreeMap, VecDeque};

use super::audio_diagnostics::{LatePacketStats, MixSignalDiagnostics, SignalMeter};

const SAMPLE_RATE: u64 = 48_000;
const CHANNELS: usize = 2;
const MAX_QUEUED_BLOCKS_PER_STREAM: usize = 32;
const DEFAULT_LIMITER_CEILING: f32 = 0.98;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AudioSourceKind {
    Playback,
    Microphone,
}

#[derive(Clone, Copy, Debug)]
pub struct AudioSourceConfig {
    pub kind: AudioSourceKind,
    pub gain: f32,
    pub enabled: bool,
    pub monitor: bool,
}

impl AudioSourceConfig {
    pub fn playback(gain: f32) -> Self {
        Self {
            kind: AudioSourceKind::Playback,
            gain,
            enabled: true,
            monitor: false,
        }
    }
    pub fn microphone(gain: f32, monitor: bool) -> Self {
        Self {
            kind: AudioSourceKind::Microphone,
            gain,
            enabled: true,
            monitor,
        }
    }
}

#[derive(Debug)]
pub struct TimedAudioBlock {
    pub stream_id: u32,
    pub device_frame_position: u64,
    pub qpc_timestamp_hns: u64,
    pub frame_count: usize,
    /// Must be mapped to the shared monotonic video/QPC timeline before enqueue.
    pub pts_us: u64,
    pub samples: Vec<f32>,
    pub data_discontinuity: bool,
    pub discontinuity: bool,
    pub timestamp_error: bool,
}
impl From<super::audio_capture::CapturedAudioBlock> for TimedAudioBlock {
    fn from(block: super::audio_capture::CapturedAudioBlock) -> Self {
        Self {
            stream_id: block.stream_id,
            device_frame_position: block.device_frame_position,
            qpc_timestamp_hns: block.qpc_timestamp_hns,
            frame_count: block.frame_count,
            pts_us: block.qpc_pts_us,
            samples: block.samples,
            data_discontinuity: block.data_discontinuity,
            discontinuity: block.discontinuity,
            timestamp_error: block.timestamp_error,
        }
    }
}

#[derive(Debug, Default)]
struct SourceQueue {
    config: Option<AudioSourceConfig>,
    blocks: VecDeque<QueuedAudioBlock>,
    dropped_blocks: u64,
    late: LatePacketStats,
    timeline: Option<DeviceFrameTimeline>,
}

#[derive(Clone, Copy, Debug)]
struct DeviceFrameTimeline {
    anchor_device_frame: u64,
    anchor_output_frame: i128,
    expected_device_frame: u64,
}

impl DeviceFrameTimeline {
    fn new(device_frame: u64, anchor_pts_us: u64, minimum_output_frame: i128) -> Self {
        Self {
            anchor_device_frame: device_frame,
            anchor_output_frame: frames_from_us_nearest(i128::from(anchor_pts_us))
                .max(minimum_output_frame),
            expected_device_frame: device_frame,
        }
    }

    fn map(&self, device_frame: u64) -> i128 {
        self.anchor_output_frame + i128::from(device_frame) - i128::from(self.anchor_device_frame)
    }
}

#[derive(Debug)]
struct QueuedAudioBlock {
    device_frame_position: u64,
    start_frame: i128,
    source_start_frame: usize,
    frame_count: usize,
    samples: Vec<f32>,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct PacketPlacement {
    pub anchor_device_frame: u64,
    pub anchor_output_frame: i128,
    pub start_frame: i128,
    pub rendered_until_frame: i128,
    pub duplicate_frames: usize,
    pub late_frames: usize,
    pub queued_frames: usize,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct RenderedSpan {
    pub device_frame_position: u64,
    pub first_device_frame: u64,
    pub first_output_frame: i128,
    pub frames: usize,
}

#[derive(Debug)]
pub struct AudioMixOutput {
    /// Playback plus enabled microphone sources, suitable for AAC encoding.
    pub recording: Vec<f32>,
    /// Playback plus only microphones with monitoring enabled.
    pub monitor: Vec<f32>,
}

#[derive(Debug)]
pub struct AudioMixer {
    sources: BTreeMap<u32, SourceQueue>,
    limiter_ceiling: f32,
    // Diagnostic cursor only. Rendering and placement do not consult it.
    rendered_until_frame: i128,
    before_limiter: SignalMeter,
    encoder_input: SignalMeter,
    limited_windows: u64,
    minimum_limiter_gain: f32,
}

impl Default for AudioMixer {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioMixer {
    pub fn new() -> Self {
        Self {
            sources: BTreeMap::new(),
            limiter_ceiling: DEFAULT_LIMITER_CEILING,
            rendered_until_frame: 0,
            before_limiter: SignalMeter::default(),
            encoder_input: SignalMeter::default(),
            limited_windows: 0,
            minimum_limiter_gain: 1.0,
        }
    }

    pub fn signal_diagnostics(&self) -> MixSignalDiagnostics {
        MixSignalDiagnostics {
            before_limiter: self.before_limiter.snapshot(),
            encoder_input: self.encoder_input.snapshot(),
            limited_windows: self.limited_windows,
            minimum_limiter_gain: self.minimum_limiter_gain,
        }
    }

    pub fn set_source(&mut self, stream_id: u32, config: AudioSourceConfig) {
        let source = self.sources.entry(stream_id).or_default();
        source.config = Some(AudioSourceConfig {
            gain: sanitize_gain(config.gain),
            ..config
        });
    }

    pub fn remove_source(&mut self, stream_id: u32) {
        self.sources.remove(&stream_id);
    }

    pub fn dropped_blocks(&self, stream_id: u32) -> u64 {
        self.sources
            .get(&stream_id)
            .map_or(0, |source| source.dropped_blocks)
    }

    pub fn late_stats(&self, stream_id: u32) -> LatePacketStats {
        self.sources
            .get(&stream_id)
            .map_or(LatePacketStats::default(), |source| source.late)
    }

    /// Set the diagnostic cursor to the first window without changing scheduling.
    pub fn set_diagnostic_start(&mut self, pts_us: u64) {
        self.rendered_until_frame = frames_from_us_nearest(i128::from(pts_us));
    }

    /// Adds a block already converted to 48 kHz stereo and mapped into the
    /// shared monotonic timeline. A downstream coordinator drains capture queues.
    pub fn push(&mut self, block: TimedAudioBlock) -> Result<(), &'static str> {
        self.push_with_placement(block).map(|_| ())
    }

    pub fn push_with_placement(
        &mut self,
        block: TimedAudioBlock,
    ) -> Result<PacketPlacement, &'static str> {
        if block.samples.len() % CHANNELS != 0
            || block.frame_count != block.samples.len() / CHANNELS
        {
            return Err("audio block does not contain complete stereo frames");
        }
        if block.timestamp_error {
            return Err("WASAPI marked the audio timestamp invalid");
        }
        let Some(source) = self.sources.get_mut(&block.stream_id) else {
            return Err("audio block belongs to an unconfigured source");
        };
        let block_frames = block.frame_count;
        let mut source_start_frame = 0usize;
        let mut timeline = match source.timeline {
            Some(timeline) if !block.discontinuity => {
                if block.device_frame_position < timeline.expected_device_frame {
                    source_start_frame = usize::try_from(
                        timeline.expected_device_frame - block.device_frame_position,
                    )
                    .unwrap_or(usize::MAX)
                    .min(block_frames);
                }
                timeline
            }
            Some(timeline) => DeviceFrameTimeline::new(
                block.device_frame_position,
                block.pts_us,
                timeline.map(timeline.expected_device_frame),
            ),
            None => DeviceFrameTimeline::new(block.device_frame_position, block.pts_us, 0),
        };
        timeline.expected_device_frame = timeline.expected_device_frame.max(
            block
                .device_frame_position
                .saturating_add(block_frames as u64),
        );
        let source_start_frame = source_start_frame.min(block_frames);
        let device_start_frame = block
            .device_frame_position
            .saturating_add(source_start_frame as u64);
        let start_frame = timeline.map(device_start_frame);
        let kept_frames = block_frames - source_start_frame;
        let late_frames = usize::try_from(self.rendered_until_frame - start_frame)
            .unwrap_or(0)
            .min(kept_frames);
        if late_frames > 0 {
            source.late.packets += 1;
            source.late.frames += late_frames as u64;
        }
        source.timeline = Some(timeline);
        let placement = PacketPlacement {
            anchor_device_frame: timeline.anchor_device_frame,
            anchor_output_frame: timeline.anchor_output_frame,
            start_frame,
            rendered_until_frame: self.rendered_until_frame,
            duplicate_frames: source_start_frame,
            late_frames,
            queued_frames: kept_frames - late_frames,
        };
        if kept_frames == late_frames {
            return Ok(placement);
        }
        if source.blocks.len() >= MAX_QUEUED_BLOCKS_PER_STREAM {
            source.blocks.pop_front();
            source.dropped_blocks += 1;
        }
        let queued = QueuedAudioBlock {
            device_frame_position: block.device_frame_position,
            start_frame: start_frame + late_frames as i128,
            source_start_frame: source_start_frame + late_frames,
            frame_count: kept_frames - late_frames,
            samples: block.samples,
        };
        let position = source
            .blocks
            .iter()
            .position(|existing| existing.start_frame > queued.start_frame);
        if let Some(index) = position {
            source.blocks.insert(index, queued);
        } else {
            source.blocks.push_back(queued);
        }
        Ok(placement)
    }

    /// Diagnostic-only intersection with the same window used by render().
    pub fn trace_window(&self, stream_id: u32, pts_us: u64, frames: usize) -> Vec<RenderedSpan> {
        let start = frames_from_us_nearest(i128::from(pts_us));
        let end = start + frames as i128;
        self.sources
            .get(&stream_id)
            .into_iter()
            .flat_map(|source| &source.blocks)
            .filter_map(|block| {
                let from = start.max(block.start_frame);
                let to = end.min(block.start_frame + block.frame_count as i128);
                (to > from).then(|| RenderedSpan {
                    device_frame_position: block.device_frame_position,
                    first_device_frame: block.device_frame_position.saturating_add(
                        (block.source_start_frame as i128 + from - block.start_frame) as u64,
                    ),
                    first_output_frame: from,
                    frames: (to - from) as usize,
                })
            })
            .collect()
    }

    /// Renders an exact-length stereo window in the shared monotonic clock domain.
    pub fn render(&mut self, start_pts_us: u64, frames: usize) -> AudioMixOutput {
        let start_frame = frames_from_us_nearest(i128::from(start_pts_us));
        self.rendered_until_frame = start_frame + frames as i128;
        let sample_count = frames * CHANNELS;
        let mut recording = vec![0.0f32; sample_count];
        let mut monitor = vec![0.0f32; sample_count];

        for source in self.sources.values_mut() {
            while let Some(front) = source.blocks.front() {
                if front.start_frame + front.frame_count as i128 <= start_frame {
                    source.blocks.pop_front();
                } else {
                    break;
                }
            }
            let Some(config) = source.config else {
                continue;
            };
            if !config.enabled {
                continue;
            }
            let gain = sanitize_gain(config.gain);
            for block in &source.blocks {
                let (dst_start, src_offset) = if block.start_frame >= start_frame {
                    (
                        usize::try_from(block.start_frame - start_frame).unwrap_or(usize::MAX),
                        0,
                    )
                } else {
                    (
                        0,
                        usize::try_from(start_frame - block.start_frame).unwrap_or(usize::MAX),
                    )
                };
                if dst_start >= frames || src_offset >= block.frame_count {
                    continue;
                }
                let count = frames
                    .saturating_sub(dst_start)
                    .min(block.frame_count.saturating_sub(src_offset));
                for frame in 0..count {
                    for channel in 0..CHANNELS {
                        let source_index =
                            (block.source_start_frame + src_offset + frame) * CHANNELS + channel;
                        let value = finite_sample(block.samples[source_index]) * gain;
                        let index = (dst_start + frame) * CHANNELS + channel;
                        recording[index] += value;
                        if config.kind == AudioSourceKind::Playback || config.monitor {
                            monitor[index] += value;
                        }
                    }
                }
            }
        }
        self.before_limiter.observe(&recording);
        let gain = apply_limiter(&mut recording, self.limiter_ceiling);
        self.limited_windows += u64::from(gain < 1.0);
        self.minimum_limiter_gain = self.minimum_limiter_gain.min(gain);
        self.encoder_input.observe(&recording);
        apply_limiter(&mut monitor, self.limiter_ceiling);
        AudioMixOutput { recording, monitor }
    }
}

fn frames_from_us_nearest(duration_us: i128) -> i128 {
    (duration_us * i128::from(SAMPLE_RATE) + 500_000) / 1_000_000
}

pub(crate) fn sanitize_gain(gain: f32) -> f32 {
    if gain.is_finite() {
        gain.clamp(0.0, 4.0)
    } else {
        1.0
    }
}
fn finite_sample(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-4.0, 4.0)
    } else {
        0.0
    }
}
fn apply_limiter(samples: &mut [f32], ceiling: f32) -> f32 {
    let peak = samples
        .iter()
        .fold(0.0f32, |peak, sample| peak.max(sample.abs()));
    if peak > ceiling && peak > 0.0 {
        let gain = ceiling / peak;
        for sample in samples {
            *sample *= gain;
        }
        gain
    } else {
        1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn block(id: u32, pts_us: u64, value: f32, frames: usize) -> TimedAudioBlock {
        block_at(
            id,
            (u128::from(pts_us) * u128::from(SAMPLE_RATE) / 1_000_000) as u64,
            pts_us,
            value,
            frames,
            false,
        )
    }

    fn block_at(
        id: u32,
        device_frame_position: u64,
        pts_us: u64,
        value: f32,
        frames: usize,
        discontinuity: bool,
    ) -> TimedAudioBlock {
        TimedAudioBlock {
            stream_id: id,
            data_discontinuity: false,
            device_frame_position,
            qpc_timestamp_hns: 0,
            frame_count: frames,
            pts_us,
            samples: vec![value; frames * CHANNELS],
            discontinuity,
            timestamp_error: false,
        }
    }

    #[test]
    fn contiguous_device_frames_ignore_alternating_qpc_jitter() {
        let mut mixer = AudioMixer::new();
        mixer.set_source(1, AudioSourceConfig::playback(1.0));
        for index in 0..8u64 {
            let jitter_us = if index % 2 == 0 { -100i64 } else { 100i64 };
            let qpc_us = (index as i64 * 10_000 + jitter_us).max(0) as u64;
            mixer
                .push(block_at(
                    1,
                    index * 480,
                    qpc_us,
                    (index + 1) as f32 / 20.0,
                    480,
                    false,
                ))
                .unwrap();
        }
        let output = mixer.render(0, 3_840);
        for frame in 0..3_840 {
            let packet = frame / 480;
            let expected = (packet + 1) as f32 / 20.0;
            assert!((output.recording[frame * CHANNELS] - expected).abs() < 0.0001);
        }
    }

    #[test]
    fn signal_diagnostics_distinguish_sum_and_limited_encoder_input() {
        let mut mixer = AudioMixer::new();
        mixer.set_source(1, AudioSourceConfig::playback(1.0));
        mixer.set_source(2, AudioSourceConfig::microphone(0.5, false));
        mixer.push(block_at(1, 0, 0, 0.8, 480, false)).unwrap();
        mixer.push(block_at(2, 0, 0, 0.8, 480, false)).unwrap();
        let output = mixer.render(0, 480);
        let stats = mixer.signal_diagnostics();
        assert!((stats.before_limiter.peak[0] - 1.2).abs() < 0.0001);
        assert!((stats.encoder_input.peak[0] - 0.98).abs() < 0.0001);
        assert_eq!(stats.limited_windows, 1);
        assert!((stats.minimum_limiter_gain - 0.98 / 1.2).abs() < 0.0001);
        assert_eq!(stats.encoder_input.samples, [480, 480]);
        assert!((output.recording[0] - 0.98).abs() < 0.0001);
    }

    #[test]
    fn confirmed_device_frame_gap_renders_silence() {
        let mut mixer = AudioMixer::new();
        mixer.set_source(1, AudioSourceConfig::playback(1.0));
        mixer.push(block_at(1, 0, 0, 0.2, 480, false)).unwrap();
        mixer
            .push(block_at(1, 528, 11_000, 0.4, 480, false))
            .unwrap();
        let output = mixer.render(0, 1_008);
        assert!(
            output.recording[480 * CHANNELS..528 * CHANNELS]
                .iter()
                .all(|sample| *sample == 0.0)
        );
        assert!((output.recording[528 * CHANNELS] - 0.4).abs() < 0.0001);
    }

    #[test]
    fn repeated_device_frames_trim_duplicate_samples() {
        let mut mixer = AudioMixer::new();
        mixer.set_source(1, AudioSourceConfig::playback(1.0));
        mixer.push(block_at(1, 0, 0, 0.2, 480, false)).unwrap();
        mixer
            .push(block_at(1, 400, 8_333, 0.4, 480, false))
            .unwrap();
        let output = mixer.render(0, 880);
        assert!(
            (output.recording[479 * CHANNELS] - 0.2).abs() < 0.0001,
            "frame 479: {}",
            output.recording[479 * CHANNELS]
        );
        assert!((output.recording[480 * CHANNELS] - 0.4).abs() < 0.0001);
        assert!((output.recording[879 * CHANNELS] - 0.4).abs() < 0.0001);
    }

    #[test]
    fn discontinuity_reanchors_without_moving_backwards() {
        let mut mixer = AudioMixer::new();
        mixer.set_source(1, AudioSourceConfig::playback(1.0));
        mixer.push(block_at(1, 1_000, 0, 0.2, 480, false)).unwrap();
        mixer.push(block_at(1, 0, 20_000, 0.4, 480, true)).unwrap();
        let output = mixer.render(0, 1_440);
        assert!((output.recording[0] - 0.2).abs() < 0.0001);
        assert!(
            output.recording[480 * CHANNELS..960 * CHANNELS]
                .iter()
                .all(|sample| *sample == 0.0)
        );
        assert!((output.recording[960 * CHANNELS] - 0.4).abs() < 0.0001);
    }

    #[test]
    fn long_device_timeline_is_monotonic_and_tracks_nominal_av_time() {
        let anchor_frame = 10_000;
        let anchor_pts_us = 2_000_000;
        let timeline = DeviceFrameTimeline::new(anchor_frame, anchor_pts_us, 0);
        let packets = 60_000u64;
        let total_frames = packets * 480;
        let mapped_start = timeline.map(anchor_frame);
        let mapped_end = timeline.map(anchor_frame + total_frames);
        assert_eq!(mapped_end - mapped_start, i128::from(total_frames));
        assert_eq!(mapped_start, 96_000);
        let expected_pts_us = i128::from(anchor_pts_us)
            + i128::from(total_frames) * 1_000_000 / i128::from(SAMPLE_RATE);
        let mapped_pts_us = mapped_end * 1_000_000 / i128::from(SAMPLE_RATE);
        assert!((mapped_pts_us - expected_pts_us).abs() <= 1);
    }

    #[test]
    fn streams_keep_independent_device_frame_anchors() {
        let mut mixer = AudioMixer::new();
        mixer.set_source(1, AudioSourceConfig::playback(1.0));
        mixer.set_source(2, AudioSourceConfig::playback(1.0));
        mixer.push(block_at(1, 1_000, 0, 0.2, 480, false)).unwrap();
        mixer.push(block_at(2, 90_000, 0, 0.3, 480, false)).unwrap();
        let output = mixer.render(0, 480);
        assert!((output.recording[0] - 0.5).abs() < 0.0001);
    }

    #[test]
    fn mixes_multiple_playback_sources_with_independent_gain() {
        let mut mixer = AudioMixer::new();
        mixer.set_source(10, AudioSourceConfig::playback(0.5));
        mixer.set_source(11, AudioSourceConfig::playback(0.25));
        mixer.push(block(10, 0, 0.4, 480)).unwrap();
        mixer.push(block(11, 0, 0.4, 480)).unwrap();
        let output = mixer.render(0, 480);
        assert!((output.recording[0] - 0.3).abs() < 0.0001);
        assert_eq!(output.recording, output.monitor);
    }

    #[test]
    fn microphone_monitoring_is_separate_from_recording_mix() {
        let mut mixer = AudioMixer::new();
        mixer.set_source(1, AudioSourceConfig::playback(1.0));
        mixer.set_source(2, AudioSourceConfig::microphone(0.5, false));
        mixer.push(block(1, 0, 0.1, 480)).unwrap();
        mixer.push(block(2, 0, 0.4, 480)).unwrap();
        let output = mixer.render(0, 480);
        assert!((output.recording[0] - 0.3).abs() < 0.0001);
        assert!((output.monitor[0] - 0.1).abs() < 0.0001);
    }

    #[test]
    fn microphone_gain_changes_only_microphone_contribution() {
        for gain in [0.25, 0.5, 1.0, 2.0] {
            let mut mixer = AudioMixer::new();
            mixer.set_source(1, AudioSourceConfig::playback(0.5));
            mixer.set_source(2, AudioSourceConfig::microphone(gain, false));
            mixer.push(block(1, 0, 0.2, 480)).unwrap();
            mixer.push(block(2, 0, 0.1, 480)).unwrap();
            let output = mixer.render(0, 480);
            assert!((output.recording[0] - (0.1 + 0.1 * gain)).abs() < 0.0001);
            assert!((output.monitor[0] - 0.1).abs() < 0.0001);
        }
    }

    #[test]
    fn timestamp_alignment_places_late_source_at_correct_offset() {
        let mut mixer = AudioMixer::new();
        mixer.set_source(1, AudioSourceConfig::playback(1.0));
        mixer.push(block(1, 5_000, 0.5, 240)).unwrap();
        let output = mixer.render(0, 480);
        assert_eq!(output.recording[0], 0.0);
        assert!((output.recording[240 * 2] - 0.5).abs() < 0.0001);
    }

    #[test]
    fn timestamp_rounding_keeps_the_full_capture_packet() {
        let mut mixer = AudioMixer::new();
        mixer.set_source(1, AudioSourceConfig::playback(1.0));
        mixer.push(block(1, 10_001, 0.5, 480)).unwrap();

        let output = mixer.render(0, 960);
        assert_eq!(output.recording[480 * 2], 0.5);
        assert_eq!(output.recording[959 * 2], 0.5);
    }

    #[test]
    fn gain_sanitization_matches_the_mixer_contract() {
        assert_eq!(sanitize_gain(1.25), 1.25);
        assert_eq!(sanitize_gain(0.0), 0.0);
        assert_eq!(sanitize_gain(-1.0), 0.0);
        assert_eq!(sanitize_gain(5.0), 4.0);
        assert_eq!(sanitize_gain(f32::NAN), 1.0);
        assert_eq!(sanitize_gain(f32::INFINITY), 1.0);
        assert_eq!(sanitize_gain(f32::NEG_INFINITY), 1.0);
    }

    #[test]
    fn limiter_prevents_clipping() {
        let mut mixer = AudioMixer::new();
        mixer.set_source(1, AudioSourceConfig::playback(1.0));
        mixer.set_source(2, AudioSourceConfig::playback(1.0));
        mixer.push(block(1, 0, 0.8, 480)).unwrap();
        mixer.push(block(2, 0, 0.8, 480)).unwrap();
        let output = mixer.render(0, 480);
        assert!((output.recording[0] - 0.98).abs() < 0.0001);
        assert!(
            output
                .recording
                .iter()
                .all(|sample| sample.is_finite() && sample.abs() <= 0.98)
        );
    }

    #[test]
    fn rejects_malformed_stereo_and_unconfigured_streams() {
        let mut mixer = AudioMixer::new();
        mixer.set_source(1, AudioSourceConfig::playback(1.0));
        assert!(
            mixer
                .push(TimedAudioBlock {
                    stream_id: 1,
                    data_discontinuity: false,
                    device_frame_position: 0,
                    qpc_timestamp_hns: 0,
                    frame_count: 0,
                    pts_us: 0,
                    samples: vec![0.0],
                    discontinuity: false,
                    timestamp_error: false,
                })
                .is_err()
        );
        assert!(mixer.push(block(2, 0, 0.1, 480)).is_err());
    }

    #[test]
    fn old_blocks_are_evicted_and_counted_when_queue_is_full() {
        let mut mixer = AudioMixer::new();
        mixer.set_source(1, AudioSourceConfig::playback(1.0));
        for i in 0..(MAX_QUEUED_BLOCKS_PER_STREAM + 1) {
            mixer.push(block(1, i as u64 * 20_000, 0.1, 960)).unwrap();
        }
        assert_eq!(mixer.dropped_blocks(1), 1);
    }
    #[test]
    fn capture_qpc_timestamp_is_used_as_shared_timeline_timestamp() {
        let captured = super::super::audio_capture::CapturedAudioBlock {
            capture_read_qpc_us: None,
            stream_id: 7,
            device_frame_position: 123,
            qpc_timestamp_hns: 1_234_560,
            frame_count: 480,
            data_discontinuity: false,
            qpc_pts_us: 123_456,
            samples: vec![0.25; 960],
            discontinuity: false,
            timestamp_error: false,
        };
        let timed = TimedAudioBlock::from(captured);
        assert_eq!(timed.pts_us, 123_456);
        assert_eq!(timed.stream_id, 7);
        assert_eq!(timed.device_frame_position, 123);
        assert_eq!(timed.qpc_timestamp_hns, 1_234_560);
        assert_eq!(timed.frame_count, 480);
    }

    #[test]
    fn counts_partial_and_expired_packets_without_changing_placement() {
        let mut mixer = AudioMixer::new();
        mixer.set_source(1, AudioSourceConfig::playback(1.0));
        mixer.render(0, 960);
        mixer.push(block(1, 10_000, 0.2, 960)).unwrap();
        mixer.push(block(1, 0, 0.1, 480)).unwrap();
        let stats = mixer.late_stats(1);
        assert_eq!((stats.packets, stats.frames), (1, 480));
        let output = mixer.render(20_000, 480);
        assert_eq!(output.recording[0], 0.2);
    }

    #[test]
    fn delayed_microphone_delivery_needs_render_headroom() {
        fn simulate(holdback_us: u64) -> (u64, usize) {
            let mut mixer = AudioMixer::new();
            mixer.set_source(1, AudioSourceConfig::microphone(1.0, false));
            let mut packet = 0u64;
            let mut audible_frames = 0;
            for window in 0..100u64 {
                let render_time = window * 20_000 + 20_000 + holdback_us;
                // Each 10 ms packet becomes available 30 ms after its start.
                while packet < 200 && packet * 10_000 + 30_000 <= render_time {
                    let pts = packet * 10_000;
                    mixer
                        .push(block_at(1, packet * 480, pts, 0.2, 480, false))
                        .unwrap();
                    packet += 1;
                }
                let output = mixer.render(window * 20_000, 960);
                audible_frames += output
                    .recording
                    .chunks_exact(2)
                    .filter(|frame| frame[0].abs() > 0.1)
                    .count();
            }
            (mixer.late_stats(1).frames, audible_frames)
        }
        let (late_without, audible_without) = simulate(0);
        let (late_with, audible_with) = simulate(60_000);
        assert!(late_without > 0 && audible_without < 96_000);
        assert_eq!(late_with, 0);
        assert_eq!(audible_with, 96_000);
    }

    #[test]
    fn discontinuity_preserves_valid_audio_before_the_gap() {
        let mut mixer = AudioMixer::new();
        mixer.set_source(1, AudioSourceConfig::playback(1.0));
        mixer.push(block(1, 0, 0.1, 480)).unwrap();
        let mut next = block(1, 20_000, 0.4, 480);
        next.discontinuity = true;
        mixer.push(next).unwrap();
        let before_gap = mixer.render(0, 480);
        assert!((before_gap.recording[0] - 0.1).abs() < 0.0001);
        let after_gap = mixer.render(20_000, 480);
        assert!((after_gap.recording[0] - 0.4).abs() < 0.0001);
    }
}
