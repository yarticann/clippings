//! Observational counters for the existing DXGI/NVENC worker.
use serde::Serialize;

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct VideoStats {
    pub interval: Option<VideoInterval>,
    pub acquisition_calls: u64,
    pub drain_calls: u64,
    pub cursor_metadata_ns: u64,
    pub cursor_composition_ns: u64,
    pub gpu_copy_samples: u64,
    pub gpu_copy_ns: u64,
    pub process_handles: Option<u32>,
    pub process_working_set_bytes: Option<usize>,
    pub configured_fps: u32,
    pub acquired_frames: u64,
    pub acquisition_timeouts: u64,
    pub distinct_present_timestamps: u64,
    pub copied_frames: u64,
    pub replaced_pending_frames: u64,
    pub elapsed_us: u64,
    pub acquire_wait_ns: u64,
    pub copy_enqueue_ns: u64,
    pub compose_and_copy_enqueue_ns: u64,
    pub submit_ns: u64,
    pub receive_ns: u64,
    pub replay_lock_wait_ns: u64,
    pub encoder: Option<EncoderSettings>,
    pub submitted_frames: u64,
    pub encoded_frames: u64,
    pub static_refresh_frames: u64,
    pub first_encoded_pts_us: Option<i64>,
    pub last_encoded_pts_us: Option<i64>,
    pub nonmonotonic_pts: u64,
    pub long_pts_intervals: u64,
    pub max_pts_interval_us: u64,
    pub timestamp_fps: Option<f64>,
    #[serde(skip)]
    last_present_qpc: Option<i64>,
}

/// Differences between consecutive reports, all measured over the same interval.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct VideoInterval {
    pub elapsed_us: u64,
    pub acquisition_calls: u64,
    pub drain_calls: u64,
    pub acquired_frames: u64,
    pub acquisition_timeouts: u64,
    pub copied_frames: u64,
    pub replaced_pending_frames: u64,
    pub submitted_frames: u64,
    pub encoded_frames: u64,
    pub distinct_present_timestamps: u64,
    pub static_refresh_frames: u64,
    pub nonmonotonic_pts: u64,
    pub long_pts_intervals: u64,
    pub acquire_wait_ns: u64,
    pub cursor_metadata_ns: u64,
    pub cursor_composition_ns: u64,
    pub copy_enqueue_ns: u64,
    pub compose_and_copy_enqueue_ns: u64,
    pub submit_ns: u64,
    pub receive_ns: u64,
    pub replay_lock_wait_ns: u64,
    pub gpu_copy_samples: u64,
    pub gpu_copy_ns: u64,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct EncoderSettings {
    pub preset: &'static str,
    pub tune: &'static str,
    pub rate_control: &'static str,
    pub target_bps: i64,
    pub max_bps: i64,
    pub buffer_bits: i32,
    pub width: i32,
    pub height: i32,
    pub input_format: &'static str,
    pub effective_preset_id: Option<i64>,
    pub effective_rc_id: Option<i64>,
}

impl VideoStats {
    pub fn interval_since(&self, previous: &Self) -> VideoInterval {
        macro_rules! delta {
            ($field:ident) => {
                self.$field.saturating_sub(previous.$field)
            };
        }
        VideoInterval {
            elapsed_us: delta!(elapsed_us),
            acquisition_calls: delta!(acquisition_calls),
            drain_calls: delta!(drain_calls),
            acquired_frames: delta!(acquired_frames),
            acquisition_timeouts: delta!(acquisition_timeouts),
            copied_frames: delta!(copied_frames),
            replaced_pending_frames: delta!(replaced_pending_frames),
            submitted_frames: delta!(submitted_frames),
            encoded_frames: delta!(encoded_frames),
            distinct_present_timestamps: delta!(distinct_present_timestamps),
            static_refresh_frames: delta!(static_refresh_frames),
            nonmonotonic_pts: delta!(nonmonotonic_pts),
            long_pts_intervals: delta!(long_pts_intervals),
            acquire_wait_ns: delta!(acquire_wait_ns),
            cursor_metadata_ns: delta!(cursor_metadata_ns),
            cursor_composition_ns: delta!(cursor_composition_ns),
            copy_enqueue_ns: delta!(copy_enqueue_ns),
            compose_and_copy_enqueue_ns: delta!(compose_and_copy_enqueue_ns),
            submit_ns: delta!(submit_ns),
            receive_ns: delta!(receive_ns),
            replay_lock_wait_ns: delta!(replay_lock_wait_ns),
            gpu_copy_samples: delta!(gpu_copy_samples),
            gpu_copy_ns: delta!(gpu_copy_ns),
        }
    }
    pub fn new(configured_fps: u32) -> Self {
        Self {
            configured_fps,
            ..Self::default()
        }
    }

    pub fn encoded(&mut self, pts_us: i64) {
        if let Some(last) = self.last_encoded_pts_us {
            if pts_us <= last {
                self.nonmonotonic_pts += 1;
            } else {
                let delta = (pts_us - last) as u64;
                self.max_pts_interval_us = self.max_pts_interval_us.max(delta);
                if delta * u64::from(self.configured_fps) > 1_500_000 {
                    self.long_pts_intervals += 1;
                }
            }
        }
        let first = *self.first_encoded_pts_us.get_or_insert(pts_us);
        self.last_encoded_pts_us = Some(pts_us);
        self.encoded_frames += 1;
        let span = pts_us.saturating_sub(first);
        self.timestamp_fps = (span > 0 && self.nonmonotonic_pts == 0)
            .then(|| (self.encoded_frames - 1) as f64 * 1_000_000.0 / span as f64);
    }

    pub fn acquired(&mut self, present_qpc: i64) {
        self.acquired_frames += 1;
        if present_qpc > 0 && self.last_present_qpc != Some(present_qpc) {
            self.distinct_present_timestamps += 1;
            self.last_present_qpc = Some(present_qpc);
        }
    }

    pub fn stage_rates(&self) -> Option<(f64, f64, f64)> {
        (self.elapsed_us > 0).then(|| {
            let seconds = self.elapsed_us as f64 / 1_000_000.0;
            (
                self.acquired_frames as f64 / seconds,
                self.submitted_frames as f64 / seconds,
                self.encoded_frames as f64 / seconds,
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cadence_uses_encoded_presentation_timestamps() {
        let mut stats = VideoStats::new(60);
        stats.encoded(0);
        assert_eq!(stats.timestamp_fps, None);
        stats.encoded(20_000);
        stats.encoded(40_000);
        assert_eq!(stats.timestamp_fps, Some(50.0));
        stats.encoded(40_000);
        assert_eq!(stats.nonmonotonic_pts, 1);
        assert_eq!(stats.timestamp_fps, None);
    }

    #[test]
    fn interval_reports_stage_deltas_after_long_recording() {
        let previous = VideoStats {
            elapsed_us: 120_000_000,
            acquisition_calls: 10_000,
            acquired_frames: 7_000,
            copied_frames: 7_000,
            replaced_pending_frames: 1_000,
            submitted_frames: 6_000,
            encoded_frames: 5_998,
            gpu_copy_ns: 12_000,
            ..VideoStats::new(60)
        };
        let current = VideoStats {
            elapsed_us: 121_000_000,
            acquisition_calls: 10_090,
            acquired_frames: 7_080,
            copied_frames: 7_080,
            replaced_pending_frames: 1_020,
            submitted_frames: 6_060,
            encoded_frames: 6_058,
            gpu_copy_ns: 14_000,
            ..VideoStats::new(60)
        };
        let interval = current.interval_since(&previous);
        assert_eq!(interval.elapsed_us, 1_000_000);
        assert_eq!(
            (interval.acquired_frames, interval.encoded_frames),
            (80, 60)
        );
        assert_eq!(interval.replaced_pending_frames, 20);
        assert_eq!(interval.gpu_copy_ns, 2_000);
    }

    #[test]
    fn interval_separates_present_updates_and_static_refreshes() {
        let previous = VideoStats {
            distinct_present_timestamps: 20,
            static_refresh_frames: 3,
            long_pts_intervals: 2,
            ..VideoStats::new(60)
        };
        let current = VideoStats {
            distinct_present_timestamps: 25,
            static_refresh_frames: 4,
            long_pts_intervals: 3,
            ..VideoStats::new(60)
        };
        let interval = current.interval_since(&previous);
        assert_eq!(interval.distinct_present_timestamps, 5);
        assert_eq!(interval.static_refresh_frames, 1);
        assert_eq!(interval.long_pts_intervals, 1);
    }
}
