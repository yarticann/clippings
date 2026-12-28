use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

pub const VIDEO_STREAM_ID: u32 = 0;

#[derive(Debug)]
pub struct TimedPacket<T> {
    pub stream_id: u32,
    /// Normalized monotonic presentation timestamp in microseconds.
    pub pts_us: i64,
    pub duration_us: i64,
    /// Only video packets may set this.
    pub is_video_keyframe: bool,
    pub size_bytes: usize,
    pub payload: T,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MultiStreamPushError {
    NegativeDuration,
    NonMonotonicTimestamp { stream_id: u32 },
    InvalidKeyframeStream,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MultiStreamStats {
    pub packet_count: usize,
    pub bytes: usize,
    pub duration_us: i64,
    pub video_keyframe_head: bool,
    pub stream_count: usize,
}

/// Bounded, synchronized packet history. Every stream retains its own monotonic
/// timestamp sequence; video keyframes define safe clip and eviction boundaries.
#[derive(Debug)]
pub struct SynchronizedReplayBuffer<T> {
    packets: VecDeque<Arc<TimedPacket<T>>>,
    latest_by_stream: HashMap<u32, i64>,
    max_duration_us: i64,
    max_bytes: usize,
    bytes: usize,
    latest_video_pts_us: Option<i64>,
}

impl<T> SynchronizedReplayBuffer<T> {
    /// Start a fresh recording history while retaining the configured limits.
    pub fn clear(&mut self) {
        self.packets.clear();
        self.latest_by_stream.clear();
        self.bytes = 0;
        self.latest_video_pts_us = None;
    }

    pub fn new(max_duration_us: i64, max_bytes: usize) -> Self {
        Self {
            packets: VecDeque::new(),
            latest_by_stream: HashMap::new(),
            max_duration_us: max_duration_us.max(1),
            max_bytes: max_bytes.max(1),
            bytes: 0,
            latest_video_pts_us: None,
        }
    }

    pub fn push(&mut self, packet: TimedPacket<T>) -> Result<(), MultiStreamPushError> {
        if packet.duration_us < 0 {
            return Err(MultiStreamPushError::NegativeDuration);
        }
        if packet.is_video_keyframe && packet.stream_id != VIDEO_STREAM_ID {
            return Err(MultiStreamPushError::InvalidKeyframeStream);
        }
        if self
            .latest_by_stream
            .get(&packet.stream_id)
            .is_some_and(|last| packet.pts_us < *last)
        {
            return Err(MultiStreamPushError::NonMonotonicTimestamp {
                stream_id: packet.stream_id,
            });
        }

        if packet.stream_id == VIDEO_STREAM_ID {
            self.latest_video_pts_us = Some(packet.pts_us);
        }
        self.latest_by_stream
            .insert(packet.stream_id, packet.pts_us);
        self.bytes = self.bytes.saturating_add(packet.size_bytes);
        self.packets.push_back(Arc::new(packet));

        self.evict_expired_gops();
        self.enforce_byte_limit();
        Ok(())
    }

    /// Selects the latest video keyframe at or before the requested time
    /// boundary, then includes every stream's packets overlapping that point.
    pub fn snapshot_last(&self, requested_duration_us: i64) -> Vec<Arc<TimedPacket<T>>> {
        if requested_duration_us <= 0 {
            return Vec::new();
        }
        let Some(latest_video) = self.latest_video_pts_us else {
            return Vec::new();
        };
        let boundary = latest_video.saturating_sub(requested_duration_us);
        let start = self
            .packets
            .iter()
            .filter(|p| {
                p.stream_id == VIDEO_STREAM_ID && p.is_video_keyframe && p.pts_us <= boundary
            })
            .map(|p| p.pts_us)
            .last()
            .or_else(|| {
                self.packets
                    .iter()
                    .find(|p| p.stream_id == VIDEO_STREAM_ID && p.is_video_keyframe)
                    .map(|p| p.pts_us)
            });
        let Some(start_us) = start else {
            return Vec::new();
        };
        let end_us = self
            .packets
            .iter()
            .rev()
            .find(|p| p.stream_id == VIDEO_STREAM_ID)
            .map(|p| p.pts_us.saturating_add(p.duration_us))
            .unwrap_or(latest_video);

        self.packets
            .iter()
            .filter(|p| {
                if p.stream_id == VIDEO_STREAM_ID {
                    p.pts_us >= start_us && p.pts_us < end_us
                } else {
                    p.pts_us < end_us && p.pts_us.saturating_add(p.duration_us) > start_us
                }
            })
            .cloned()
            .collect()
    }

    pub fn stats(&self) -> MultiStreamStats {
        let first_video = self
            .packets
            .iter()
            .find(|p| p.stream_id == VIDEO_STREAM_ID && p.is_video_keyframe);
        let last_video = self
            .packets
            .iter()
            .rev()
            .find(|p| p.stream_id == VIDEO_STREAM_ID);
        let duration_us = match (first_video, last_video) {
            (Some(first), Some(last)) => last
                .pts_us
                .saturating_add(last.duration_us)
                .saturating_sub(first.pts_us),
            _ => 0,
        };
        MultiStreamStats {
            packet_count: self.packets.len(),
            bytes: self.bytes,
            duration_us,
            video_keyframe_head: first_video.is_some_and(|p| p.is_video_keyframe),
            stream_count: self.latest_by_stream.len(),
        }
    }

    fn evict_expired_gops(&mut self) {
        let Some(latest) = self.latest_video_pts_us else {
            return;
        };
        let cutoff = latest.saturating_sub(self.max_duration_us);
        let next_keyframe = self.packets.iter().position(|p| {
            p.stream_id == VIDEO_STREAM_ID && p.is_video_keyframe && p.pts_us >= cutoff
        });
        if let Some(index) = next_keyframe.filter(|i| *i > 0) {
            let boundary = self.packets[index].pts_us;
            self.retain_from_boundary(boundary);
        }
    }

    fn enforce_byte_limit(&mut self) {
        while self.bytes > self.max_bytes {
            let bytes_before_eviction = self.bytes;
            let next_keyframe = self
                .packets
                .iter()
                .enumerate()
                .skip(1)
                .find(|(_, p)| p.stream_id == VIDEO_STREAM_ID && p.is_video_keyframe)
                .map(|(i, _)| i);
            if let Some(index) = next_keyframe {
                let boundary = self.packets[index].pts_us;
                self.retain_from_boundary(boundary);

                // Audio and video timestamps are monotonic independently, not
                // globally. Audio queued before this keyframe can therefore
                // still overlap its PTS boundary and survive retain_from_boundary.
                // Never spin forever if that retention pass cannot free bytes:
                // discard leading audio until the next video keyframe, preserving
                // a decodable video start. If that still cannot satisfy the cap,
                // reset the replay window and let capture refill it.
                if self.bytes >= bytes_before_eviction {
                    while self.bytes > self.max_bytes {
                        let Some(front) = self.packets.front() else {
                            break;
                        };
                        if front.stream_id == VIDEO_STREAM_ID {
                            self.clear();
                            break;
                        }
                        let removed = self.packets.pop_front().expect("front packet exists");
                        self.bytes = self.bytes.saturating_sub(removed.size_bytes);
                    }
                    if self.bytes > self.max_bytes
                        && !self.packets.front().is_some_and(|packet| {
                            packet.stream_id == VIDEO_STREAM_ID && packet.is_video_keyframe
                        })
                    {
                        self.clear();
                        break;
                    }
                }
            } else {
                self.clear();
                break;
            }
        }
    }

    fn retain_from_boundary(&mut self, boundary_us: i64) {
        self.packets.retain(|p| {
            let keep = if p.stream_id == VIDEO_STREAM_ID {
                p.pts_us >= boundary_us
            } else {
                p.pts_us.saturating_add(p.duration_us) > boundary_us
            };
            if !keep {
                self.bytes = self.bytes.saturating_sub(p.size_bytes);
            }
            keep
        });
        self.latest_by_stream.clear();
        for packet in &self.packets {
            self.latest_by_stream
                .entry(packet.stream_id)
                .and_modify(|last| *last = (*last).max(packet.pts_us))
                .or_insert(packet.pts_us);
        }
        self.latest_video_pts_us = self
            .packets
            .iter()
            .rev()
            .find(|p| p.stream_id == VIDEO_STREAM_ID)
            .map(|p| p.pts_us);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(
        stream_id: u32,
        pts_us: i64,
        duration_us: i64,
        key: bool,
        size: usize,
    ) -> TimedPacket<u64> {
        TimedPacket {
            stream_id,
            pts_us,
            duration_us,
            is_video_keyframe: key,
            size_bytes: size,
            payload: pts_us as u64,
        }
    }

    #[test]
    fn byte_limit_makes_progress_when_leading_audio_is_ahead_of_video_pts() {
        let mut b = SynchronizedReplayBuffer::new(60_000_000, 20);
        b.push(packet(1, 1_000, 20_000, false, 8)).unwrap();
        b.push(packet(1, 2_000, 20_000, false, 8)).unwrap();
        b.push(packet(0, 0, 16_667, true, 8)).unwrap();

        assert_eq!(b.stats().bytes, 16);
        assert_eq!(b.packets.len(), 2);
        assert_eq!(b.packets.front().unwrap().stream_id, 1);
        assert_eq!(b.packets.back().unwrap().stream_id, VIDEO_STREAM_ID);
    }

    #[test]
    fn byte_limit_preserves_newest_gop_after_dropping_skewed_leading_audio() {
        let mut b = SynchronizedReplayBuffer::new(60_000_000, 20);
        b.push(packet(1, 1_000, 20_000, false, 8)).unwrap();
        b.push(packet(1, 2_000, 20_000, false, 8)).unwrap();
        b.push(packet(0, 0, 16_667, true, 8)).unwrap();
        b.push(packet(0, 16_667, 16_667, false, 8)).unwrap();
        b.push(packet(0, 33_334, 16_667, true, 8)).unwrap();

        assert_eq!(b.stats().bytes, 8);
        assert_eq!(b.packets.len(), 1);
        let retained = b.packets.front().unwrap();
        assert_eq!(retained.stream_id, VIDEO_STREAM_ID);
        assert!(retained.is_video_keyframe);
        assert_eq!(retained.pts_us, 33_334);
    }

    #[test]
    fn snapshot_uses_video_keyframe_and_keeps_overlapping_audio() {
        let mut b = SynchronizedReplayBuffer::new(60_000_000, 1_000_000);
        b.push(packet(0, 0, 16_667, true, 100)).unwrap();
        b.push(packet(1, 0, 20_000, false, 20)).unwrap();
        b.push(packet(0, 16_667, 16_667, false, 100)).unwrap();
        b.push(packet(1, 20_000, 20_000, false, 20)).unwrap();
        b.push(packet(0, 33_334, 16_667, true, 100)).unwrap();
        b.push(packet(1, 40_000, 20_000, false, 20)).unwrap();
        b.push(packet(0, 50_001, 16_667, false, 100)).unwrap();
        let clip = b.snapshot_last(16_667);
        assert_eq!(
            clip.iter()
                .find(|p| p.stream_id == VIDEO_STREAM_ID)
                .unwrap()
                .pts_us,
            33_334
        );
        assert!(clip.iter().any(|p| p.stream_id == 1 && p.pts_us == 20_000));
        assert!(clip.iter().any(|p| p.stream_id == 1 && p.pts_us == 40_000));
    }

    #[test]
    fn timestamps_are_monotonic_per_stream_not_globally() {
        let mut b = SynchronizedReplayBuffer::new(60_000_000, 1_000_000);
        b.push(packet(0, 100, 10, true, 10)).unwrap();
        b.push(packet(1, 90, 20, false, 10)).unwrap();
        assert_eq!(
            b.push(packet(1, 80, 20, false, 10)),
            Err(MultiStreamPushError::NonMonotonicTimestamp { stream_id: 1 })
        );
    }

    #[test]
    fn rejects_keyframe_flag_on_audio_stream() {
        let mut b = SynchronizedReplayBuffer::new(60_000_000, 1_000_000);
        assert_eq!(
            b.push(packet(1, 0, 10, true, 10)),
            Err(MultiStreamPushError::InvalidKeyframeStream)
        );
    }

    #[test]
    fn duration_eviction_keeps_keyframe_and_overlapping_audio() {
        let mut b = SynchronizedReplayBuffer::new(30, 1_000_000);
        b.push(packet(0, 0, 10, true, 10)).unwrap();
        b.push(packet(1, 0, 40, false, 10)).unwrap();
        b.push(packet(0, 10, 10, false, 10)).unwrap();
        b.push(packet(0, 20, 10, true, 10)).unwrap();
        b.push(packet(1, 20, 20, false, 10)).unwrap();
        b.push(packet(0, 30, 10, false, 10)).unwrap();
        b.push(packet(0, 40, 10, false, 10)).unwrap();
        assert!(b.packets.iter().all(|p| p.stream_id != 0 || p.pts_us >= 20));
        assert!(b.packets.iter().any(|p| p.stream_id == 1 && p.pts_us == 0));
    }

    #[test]
    fn byte_limit_drops_complete_video_gops() {
        let mut b = SynchronizedReplayBuffer::new(60_000, 35);
        b.push(packet(0, 0, 10, true, 10)).unwrap();
        b.push(packet(1, 0, 20, false, 5)).unwrap();
        b.push(packet(0, 10, 10, false, 10)).unwrap();
        b.push(packet(0, 20, 10, true, 10)).unwrap();
        b.push(packet(1, 20, 20, false, 5)).unwrap();
        assert!(b.bytes <= 35);
        assert!(
            b.packets
                .iter()
                .any(|p| p.stream_id == 0 && p.pts_us == 20 && p.is_video_keyframe)
        );
    }

    #[test]
    fn rejects_negative_duration() {
        let mut b = SynchronizedReplayBuffer::new(60_000, 1_000);
        assert_eq!(
            b.push(packet(0, 0, -1, true, 10)),
            Err(MultiStreamPushError::NegativeDuration)
        );
    }
}
