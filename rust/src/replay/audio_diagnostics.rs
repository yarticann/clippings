//! Capture timing diagnostics. All timing comparisons use WASAPI's 100 ns units.
use serde::Serialize;
const SAMPLE_RATE: i128 = 48_000;
const HNS_PER_SECOND: i128 = 10_000_000;
const ROLLING_PACKETS: usize = 64;

/// Describes a WASAPI format without assuming the endpoint mix format is the
/// format returned to an initialized shared-mode client.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum SampleEncoding {
    Float,
    IntegerPcm,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct AudioFormat {
    pub encoding: SampleEncoding,
    pub sample_rate: u32,
    pub channels: u16,
    pub container_bits: u16,
    pub valid_bits: u16,
    pub block_align: u32,
    pub channel_mask: u32,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct PacketMetadata {
    pub device_frame_position: u64,
    pub qpc_timestamp_hns: u64,
    pub frame_count: u64,
    pub timestamp_error: bool,
    pub data_discontinuity: bool,
}

/// Aggregate stereo signal measurements. No samples are serialized.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct SignalSummary {
    pub samples: [u64; 2],
    pub peak: [f32; 2],
    pub rms: [f64; 2],
    pub non_finite: [u64; 2],
    pub over_full_scale: [u64; 2],
    /// Largest adjacent-sample change per channel, including block boundaries.
    pub max_step: [f32; 2],
}

#[derive(Debug, Default)]
pub struct SignalMeter {
    summary: SignalSummary,
    energy: [f64; 2],
    previous: [Option<f32>; 2],
}

impl SignalMeter {
    pub fn observe(&mut self, samples: &[f32]) {
        for (index, &sample) in samples.iter().enumerate() {
            let channel = index % 2;
            self.summary.samples[channel] += 1;
            if !sample.is_finite() {
                self.summary.non_finite[channel] += 1;
                self.previous[channel] = None;
                continue;
            }
            self.summary.peak[channel] = self.summary.peak[channel].max(sample.abs());
            self.summary.over_full_scale[channel] += u64::from(sample.abs() > 1.0);
            self.energy[channel] += f64::from(sample).powi(2);
            if let Some(previous) = self.previous[channel] {
                self.summary.max_step[channel] =
                    self.summary.max_step[channel].max((sample - previous).abs());
            }
            self.previous[channel] = Some(sample);
        }
    }

    pub fn snapshot(&self) -> SignalSummary {
        let mut result = self.summary;
        for channel in 0..2 {
            let finite = result.samples[channel] - result.non_finite[channel];
            if finite != 0 {
                result.rms[channel] = (self.energy[channel] / finite as f64).sqrt();
            }
        }
        result
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct MixSignalDiagnostics {
    pub before_limiter: SignalSummary,
    pub encoder_input: SignalSummary,
    pub limited_windows: u64,
    pub minimum_limiter_gain: f32,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct CaptureDiagnostics {
    /// The endpoint's shared engine format, when WASAPI reports it.
    pub endpoint_mix_format: Option<AudioFormat>,
    /// Format passed to a successfully initialized WASAPI client.
    pub stream_format: Option<AudioFormat>,
    pub stereo_signal: Option<SignalSummary>,
    pub input_samples: u64,
    pub input_peak: f32,
    pub input_rms: f64,
    pub samples_over_full_scale: u64,
    pub non_finite_samples: u64,
    pub malformed_packets: u64,
    pub last_packet: Option<PacketMetadata>,
    pub packets: u64,
    pub frames: u64,
    pub timestamp_errors: u64,
    pub discontinuities: u64,
    pub queue_drops: u64,
    /// Confirmed by discontinuity in WASAPI device-frame positions.
    pub gaps: u64,
    pub overlaps: u64,
    /// QPC timestamp deviation classifications. These do not prove sample loss.
    pub timestamp_gaps: u64,
    pub timestamp_overlaps: u64,
    pub gap_frames: u64,
    pub overlap_frames: u64,
    pub max_deviation_ns: u64,
    pub rolling_mean_abs_ns: u64,
    pub rolling_max_abs_ns: u64,
    pub rolling_pairs: u64,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct LatePacketStats {
    pub packets: u64,
    pub frames: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct StreamAudioDiagnostics {
    pub stream_id: u32,
    pub capture: CaptureDiagnostics,
    pub late: LatePacketStats,
}

/// Combined status for active streams. Rolling means are weighted by the
/// number of valid timestamp pairs in each stream's history.
pub fn summarize(streams: &[StreamAudioDiagnostics]) -> (CaptureDiagnostics, LatePacketStats) {
    let mut capture = CaptureDiagnostics::default();
    let mut late = LatePacketStats::default();
    let mut weighted_sum = 0u128;
    let mut signal_energy = 0.0f64;
    let mut finite_samples = 0u64;
    for stream in streams {
        let c = stream.capture;
        capture.input_samples += c.input_samples;
        capture.input_peak = capture.input_peak.max(c.input_peak);
        capture.samples_over_full_scale += c.samples_over_full_scale;
        capture.non_finite_samples += c.non_finite_samples;
        capture.malformed_packets += c.malformed_packets;
        let count = c.input_samples.saturating_sub(c.non_finite_samples);
        signal_energy += c.input_rms.powi(2) * count as f64;
        finite_samples += count;
        capture.packets += c.packets;
        capture.frames += c.frames;
        capture.timestamp_errors += c.timestamp_errors;
        capture.discontinuities += c.discontinuities;
        capture.queue_drops += c.queue_drops;
        capture.gaps += c.gaps;
        capture.overlaps += c.overlaps;
        capture.timestamp_gaps += c.timestamp_gaps;
        capture.timestamp_overlaps += c.timestamp_overlaps;
        capture.gap_frames += c.gap_frames;
        capture.overlap_frames += c.overlap_frames;
        capture.max_deviation_ns = capture.max_deviation_ns.max(c.max_deviation_ns);
        capture.rolling_max_abs_ns = capture.rolling_max_abs_ns.max(c.rolling_max_abs_ns);
        capture.rolling_pairs += c.rolling_pairs;
        weighted_sum += u128::from(c.rolling_mean_abs_ns) * u128::from(c.rolling_pairs);
        late.packets += stream.late.packets;
        late.frames += stream.late.frames;
    }
    if finite_samples != 0 {
        capture.input_rms = (signal_energy / finite_samples as f64).sqrt();
    }
    if capture.rolling_pairs != 0 {
        capture.rolling_mean_abs_ns = (weighted_sum / u128::from(capture.rolling_pairs)) as u64;
    }
    (capture, late)
}

/// Fixed-size history, owned by one capture worker. Invalid timestamps break
/// the comparison chain so they cannot generate artificial timing errors.
pub struct PacketTiming {
    counters: CaptureDiagnostics,
    previous_device_position: Option<(u64, u64)>,
    previous_timestamp: Option<(u64, u64)>,
    deviations_ns: [u64; ROLLING_PACKETS],
    cursor: usize,
    length: usize,
    sample_energy: f64,
    signal: SignalMeter,
}

impl Default for PacketTiming {
    fn default() -> Self {
        Self {
            counters: CaptureDiagnostics::default(),
            previous_device_position: None,
            previous_timestamp: None,
            deviations_ns: [0; ROLLING_PACKETS],
            cursor: 0,
            length: 0,
            sample_energy: 0.0,
            signal: SignalMeter::default(),
        }
    }
}

impl PacketTiming {
    pub fn set_formats(&mut self, endpoint_mix: Option<AudioFormat>, stream: AudioFormat) {
        self.counters.endpoint_mix_format = endpoint_mix;
        self.counters.stream_format = Some(stream);
    }

    /// Measure the delivered samples before gain or mixing. Returns false if
    /// the packet contains non-finite values, which must not reach the mixer.
    pub fn observe_samples(&mut self, samples: &[f32]) -> bool {
        self.signal.observe(samples);
        let mut valid = true;
        self.counters.input_samples += samples.len() as u64;
        for &sample in samples {
            if !sample.is_finite() {
                self.counters.non_finite_samples += 1;
                valid = false;
                continue;
            }
            let magnitude = sample.abs();
            self.counters.input_peak = self.counters.input_peak.max(magnitude);
            self.counters.samples_over_full_scale += u64::from(magnitude > 1.0);
            self.sample_energy += f64::from(sample).powi(2);
        }
        valid
    }

    pub fn malformed_packet(&mut self) {
        self.counters.malformed_packets += 1;
    }

    pub fn observe(&mut self, packet: PacketMetadata) {
        let PacketMetadata {
            device_frame_position,
            qpc_timestamp_hns: qpc_hns,
            frame_count: frames,
            timestamp_error,
            data_discontinuity: discontinuity,
            ..
        } = packet;
        self.counters.last_packet = Some(packet);
        self.counters.packets += 1;
        self.counters.frames += frames;
        self.counters.timestamp_errors += u64::from(timestamp_error);
        self.counters.discontinuities += u64::from(discontinuity);
        if let Some((previous_position, previous_frames)) = self.previous_device_position {
            let expected_position = previous_position.saturating_add(previous_frames);
            if device_frame_position > expected_position {
                self.counters.gaps += 1;
                self.counters.gap_frames += device_frame_position - expected_position;
            } else if device_frame_position < expected_position && !discontinuity {
                self.counters.overlaps += 1;
                self.counters.overlap_frames += expected_position - device_frame_position;
            }
        }
        self.previous_device_position = Some((device_frame_position, frames));
        if !timestamp_error {
            if let Some((previous_hns, previous_frames)) = self.previous_timestamp {
                // Keep the expected duration rational until the final conversion.
                let error_scaled = (i128::from(qpc_hns) - i128::from(previous_hns)) * SAMPLE_RATE
                    - i128::from(previous_frames) * HNS_PER_SECOND;
                // One sample of tolerance avoids classifying sub-sample clock quantization as a gap.
                if error_scaled > HNS_PER_SECOND {
                    self.counters.timestamp_gaps += 1;
                } else if error_scaled < -HNS_PER_SECOND {
                    self.counters.timestamp_overlaps += 1;
                }
                let abs_ns = (error_scaled.unsigned_abs() * 100 / SAMPLE_RATE as u128)
                    .min(u128::from(u64::MAX)) as u64;
                self.counters.max_deviation_ns = self.counters.max_deviation_ns.max(abs_ns);
                self.deviations_ns[self.cursor] = abs_ns;
                self.cursor = (self.cursor + 1) % ROLLING_PACKETS;
                self.length = (self.length + 1).min(ROLLING_PACKETS);
            }
            self.previous_timestamp = Some((qpc_hns, frames));
        } else {
            self.previous_timestamp = None;
        }
    }

    pub fn snapshot(&self, queue_drops: u64) -> CaptureDiagnostics {
        let history = &self.deviations_ns[..self.length];
        let sum: u128 = history.iter().map(|&value| u128::from(value)).sum();
        let finite_samples = self.counters.input_samples - self.counters.non_finite_samples;
        CaptureDiagnostics {
            queue_drops,
            stereo_signal: Some(self.signal.snapshot()),
            input_rms: if finite_samples == 0 {
                0.0
            } else {
                (self.sample_energy / finite_samples as f64).sqrt()
            },
            rolling_mean_abs_ns: if self.length == 0 {
                0
            } else {
                (sum / self.length as u128) as u64
            },
            rolling_max_abs_ns: history.iter().copied().max().unwrap_or(0),
            rolling_pairs: self.length as u64,
            ..self.counters
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_meter_tracks_channels_and_block_boundaries_without_serializing_samples() {
        let mut meter = SignalMeter::default();
        meter.observe(&[0.25, -0.5, 0.5, -0.25]);
        meter.observe(&[-1.25, f32::NAN, 0.0, 0.5]);
        let stats = meter.snapshot();
        assert_eq!(stats.samples, [4, 4]);
        assert_eq!(stats.peak, [1.25, 0.5]);
        assert_eq!(stats.non_finite, [0, 1]);
        assert_eq!(stats.over_full_scale, [1, 0]);
        assert_eq!(stats.max_step, [1.75, 0.25]);
        assert!((stats.rms[0] - ((0.0625f64 + 0.25 + 1.5625) / 4.0).sqrt()).abs() < 1e-10);
        assert!((stats.rms[1] - (0.5625f64 / 3.0).sqrt()).abs() < 1e-10);
        let json = serde_json::to_value(stats).unwrap();
        assert!(json.get("previous").is_none());
    }

    #[test]
    fn input_levels_detect_overrange_and_nonfinite_without_changing_samples() {
        let mut timing = PacketTiming::default();
        let samples = [0.0, 0.5, -1.25, f32::NAN, f32::INFINITY];
        assert!(!timing.observe_samples(&samples));
        timing.malformed_packet();
        let stats = timing.snapshot(2);
        assert_eq!(stats.input_samples, 5);
        assert_eq!(stats.non_finite_samples, 2);
        assert_eq!(stats.samples_over_full_scale, 1);
        assert_eq!(stats.input_peak, 1.25);
        assert!((stats.input_rms - ((0.25f64 + 1.5625) / 3.0).sqrt()).abs() < 1e-10);
        assert_eq!(stats.malformed_packets, 1);
        assert_eq!(stats.queue_drops, 2);
        assert!(samples[3].is_nan());
    }

    #[test]
    fn format_and_signal_statistics_are_per_stream() {
        let format = AudioFormat {
            encoding: SampleEncoding::IntegerPcm,
            sample_rate: 44_100,
            channels: 1,
            container_bits: 24,
            valid_bits: 24,
            block_align: 3,
            channel_mask: 4,
        };
        let mut timing = PacketTiming::default();
        timing.set_formats(
            Some(format),
            AudioFormat {
                encoding: SampleEncoding::Float,
                sample_rate: 48_000,
                channels: 2,
                container_bits: 32,
                valid_bits: 32,
                block_align: 8,
                channel_mask: 3,
            },
        );
        assert!(timing.observe_samples(&[0.5, -0.5]));
        let capture = timing.snapshot(0);
        assert_eq!(capture.endpoint_mix_format, Some(format));
        assert_eq!(
            capture.stream_format.unwrap().encoding,
            SampleEncoding::Float
        );
        let (summary, _) = summarize(&[StreamAudioDiagnostics {
            stream_id: 1,
            capture,
            ..Default::default()
        }]);
        assert!(summary.stream_format.is_none());
        assert_eq!(summary.input_rms, 0.5);
    }

    fn packet(
        device_frame_position: u64,
        qpc_timestamp_hns: u64,
        frame_count: u64,
        timestamp_error: bool,
        data_discontinuity: bool,
    ) -> PacketMetadata {
        PacketMetadata {
            device_frame_position,
            qpc_timestamp_hns,
            frame_count,
            timestamp_error,
            data_discontinuity,
        }
    }

    #[test]
    fn compares_against_previous_packet_size_and_breaks_on_invalid_timestamps() {
        let mut timing = PacketTiming::default();
        timing.observe(packet(1000, 1_000_000, 480, false, true));
        timing.observe(packet(1480, 1_100_000, 960, false, false)); // 10 ms
        timing.observe(packet(2440, 1_310_000, 480, false, true)); // QPC gap
        timing.observe(packet(2920, 1_400_000, 480, false, false)); // QPC overlap
        timing.observe(packet(3400, 0, 480, true, false));
        timing.observe(packet(3880, 9_000_000, 240, false, false));
        let stats = timing.snapshot(3);
        assert_eq!((stats.packets, stats.frames), (6, 3120));
        assert_eq!(
            (
                stats.timestamp_errors,
                stats.discontinuities,
                stats.queue_drops
            ),
            (1, 2, 3)
        );
        assert_eq!((stats.gaps, stats.overlaps), (0, 0));
        assert_eq!((stats.timestamp_gaps, stats.timestamp_overlaps), (1, 1));
        assert_eq!(stats.max_deviation_ns, 1_000_000);
        assert_eq!(stats.rolling_pairs, 3);
        assert_eq!(stats.rolling_mean_abs_ns, 666_666);
        assert_eq!(stats.last_packet.unwrap().device_frame_position, 3880);
    }

    #[test]
    fn rolling_history_is_bounded_and_cumulative_max_survives_wrap() {
        let mut timing = PacketTiming::default();
        timing.observe(packet(0, 0, 480, false, false));
        timing.observe(packet(480, 200_000, 480, false, false));
        for i in 1..=64 {
            timing.observe(packet(
                480 + i * 480,
                200_000 + i * 100_000,
                480,
                false,
                false,
            ));
        }
        let stats = timing.snapshot(0);
        assert_eq!(stats.timestamp_gaps, 1);
        assert_eq!(stats.max_deviation_ns, 10_000_000);
        assert_eq!(stats.rolling_pairs, 64);
        assert_eq!(stats.rolling_mean_abs_ns, 0);
    }

    #[test]
    fn device_frame_positions_distinguish_real_gaps_from_qpc_jitter() {
        let mut timing = PacketTiming::default();
        timing.observe(packet(10_000, 10_000_000, 480, false, false));
        timing.observe(packet(10_528, 10_100_000, 480, false, false));
        timing.observe(packet(11_000, 10_200_000, 480, false, false));
        let stats = timing.snapshot(0);
        assert_eq!((stats.gaps, stats.gap_frames), (1, 48));
        assert_eq!((stats.overlaps, stats.overlap_frames), (1, 8));
        assert_eq!((stats.timestamp_gaps, stats.timestamp_overlaps), (0, 0));
    }

    #[test]
    fn aggregates_stream_counts_and_weights_rolling_means() {
        let streams = [
            StreamAudioDiagnostics {
                stream_id: 1,
                capture: CaptureDiagnostics {
                    last_packet: None,
                    packets: 3,
                    frames: 1440,
                    timestamp_errors: 1,
                    discontinuities: 2,
                    queue_drops: 1,
                    gaps: 2,
                    overlaps: 1,
                    max_deviation_ns: 900,
                    rolling_mean_abs_ns: 100,
                    rolling_max_abs_ns: 500,
                    rolling_pairs: 2,
                    ..CaptureDiagnostics::default()
                },
                late: LatePacketStats {
                    packets: 1,
                    frames: 120,
                },
            },
            StreamAudioDiagnostics {
                stream_id: 2,
                capture: CaptureDiagnostics {
                    packets: 4,
                    frames: 1920,
                    gaps: 1,
                    max_deviation_ns: 700,
                    rolling_mean_abs_ns: 400,
                    rolling_max_abs_ns: 700,
                    rolling_pairs: 1,
                    ..CaptureDiagnostics::default()
                },
                late: LatePacketStats {
                    packets: 2,
                    frames: 240,
                },
            },
        ];
        let (capture, late) = summarize(&streams);
        assert_eq!(
            (
                capture.packets,
                capture.frames,
                capture.gaps,
                capture.overlaps
            ),
            (7, 3360, 3, 1)
        );
        assert_eq!(
            (
                capture.timestamp_errors,
                capture.discontinuities,
                capture.queue_drops
            ),
            (1, 2, 1)
        );
        assert_eq!(
            (
                capture.max_deviation_ns,
                capture.rolling_max_abs_ns,
                capture.rolling_mean_abs_ns
            ),
            (900, 700, 200)
        );
        assert_eq!((late.packets, late.frames), (3, 360));
    }
}
