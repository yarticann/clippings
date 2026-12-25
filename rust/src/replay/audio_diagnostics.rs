//! Capture timing diagnostics. All timing comparisons use WASAPI's 100 ns units.
use serde::Serialize;
const SAMPLE_RATE: i128 = 48_000;
const HNS_PER_SECOND: i128 = 10_000_000;
const ROLLING_PACKETS: usize = 64;

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct PacketMetadata {
    pub device_frame_position: u64,
    pub qpc_timestamp_hns: u64,
    pub frame_count: u64,
    pub timestamp_error: bool,
    pub data_discontinuity: bool,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct CaptureDiagnostics {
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
    for stream in streams {
        let c = stream.capture;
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
        }
    }
}

impl PacketTiming {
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
        CaptureDiagnostics {
            queue_drops,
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
