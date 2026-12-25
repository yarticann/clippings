use std::collections::VecDeque;
use std::sync::Arc;

/// Encoded packet metadata plus an adapter-owned, reference-counted payload.
#[derive(Debug)]
pub struct EncodedPacket<T> {
    pub pts_us: i64,
    pub duration_us: i64,
    pub is_keyframe: bool,
    pub size_bytes: usize,
    pub payload: T,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushError {
    NegativeDuration,
    NonMonotonicTimestamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplayBufferStats {
    pub packet_count: usize,
    pub bytes: usize,
    pub duration_us: i64,
    pub has_keyframe: bool,
}

#[derive(Debug)]
pub struct ReplayBuffer<T> {
    packets: VecDeque<Arc<EncodedPacket<T>>>,
    max_duration_us: i64,
    max_bytes: usize,
    bytes: usize,
    latest_pts_us: Option<i64>,
}

impl<T> ReplayBuffer<T> {
    pub fn new(max_duration_us: i64, max_bytes: usize) -> Self {
        Self {
            packets: VecDeque::new(),
            max_duration_us: max_duration_us.max(1),
            max_bytes: max_bytes.max(1),
            bytes: 0,
            latest_pts_us: None,
        }
    }

    /// Adds one encoded packet. Stream timestamps must be monotonic.
    /// Eviction is GOP-aligned so the retained head is always a keyframe.
    pub fn push(&mut self, packet: EncodedPacket<T>) -> Result<(), PushError> {
        if packet.duration_us < 0 {
            return Err(PushError::NegativeDuration);
        }
        if self.latest_pts_us.is_some_and(|last| packet.pts_us < last) {
            return Err(PushError::NonMonotonicTimestamp);
        }
        // Never retain a partial GOP. After an oversized GOP is discarded,
        // wait for the next keyframe before accepting more inter frames.
        if self.packets.is_empty() && !packet.is_keyframe {
            return Ok(());
        }
        self.latest_pts_us = Some(packet.pts_us);
        self.bytes = self.bytes.saturating_add(packet.size_bytes);
        self.packets.push_back(Arc::new(packet));
        self.evict_expired_gops();
        self.enforce_byte_limit();
        Ok(())
    }

    /// Snapshots the most recent requested duration, starting at the latest
    /// keyframe at or before the requested boundary. Exact cuts are export work.
    pub fn snapshot_last(&self, requested_duration_us: i64) -> Vec<Arc<EncodedPacket<T>>> {
        if self.packets.is_empty() || requested_duration_us <= 0 {
            return Vec::new();
        }
        let Some(latest_pts) = self.latest_pts_us else {
            return Vec::new();
        };
        let requested_start = latest_pts.saturating_sub(requested_duration_us);
        let start_index = self
            .packets
            .iter()
            .enumerate()
            .filter(|(_, packet)| packet.is_keyframe && packet.pts_us <= requested_start)
            .map(|(index, _)| index)
            .last()
            .or_else(|| self.packets.iter().position(|packet| packet.is_keyframe));
        start_index
            .map(|index| self.packets.iter().skip(index).cloned().collect())
            .unwrap_or_default()
    }

    pub fn stats(&self) -> ReplayBufferStats {
        let first_pts = self.packets.front().map(|packet| packet.pts_us);
        let last_end = self
            .packets
            .back()
            .map(|packet| packet.pts_us.saturating_add(packet.duration_us));
        ReplayBufferStats {
            packet_count: self.packets.len(),
            bytes: self.bytes,
            duration_us: match (first_pts, last_end) {
                (Some(first), Some(last)) => last.saturating_sub(first),
                _ => 0,
            },
            has_keyframe: self
                .packets
                .front()
                .is_some_and(|packet| packet.is_keyframe),
        }
    }

    fn evict_expired_gops(&mut self) {
        let Some(latest_pts) = self.latest_pts_us else {
            return;
        };
        let cutoff = latest_pts.saturating_sub(self.max_duration_us);
        let next_gop = self
            .packets
            .iter()
            .position(|packet| packet.is_keyframe && packet.pts_us >= cutoff);
        if let Some(index) = next_gop.filter(|index| *index > 0) {
            self.drop_front(index);
        }
    }

    fn enforce_byte_limit(&mut self) {
        while self.bytes > self.max_bytes {
            let next_gop = self
                .packets
                .iter()
                .enumerate()
                .skip(1)
                .find(|(_, packet)| packet.is_keyframe)
                .map(|(index, _)| index);
            if let Some(index) = next_gop {
                self.drop_front(index);
            } else {
                // A single GOP exceeded the hard budget; discard it rather than
                // allowing memory usage to grow without bound.
                self.packets.clear();
                self.bytes = 0;
                break;
            }
        }
    }

    fn drop_front(&mut self, count: usize) {
        for _ in 0..count {
            if let Some(packet) = self.packets.pop_front() {
                self.bytes = self.bytes.saturating_sub(packet.size_bytes);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(pts_us: i64, key: bool, size: usize) -> EncodedPacket<u64> {
        EncodedPacket {
            pts_us,
            duration_us: 10,
            is_keyframe: key,
            size_bytes: size,
            payload: pts_us as u64,
        }
    }

    #[test]
    fn duration_eviction_keeps_complete_gops() {
        let mut buffer = ReplayBuffer::new(30, 10_000);
        for (pts, key) in [
            (0, true),
            (10, false),
            (20, false),
            (30, true),
            (40, false),
            (50, false),
            (60, true),
            (70, false),
        ] {
            buffer.push(packet(pts, key, 10)).unwrap();
        }
        let stats = buffer.stats();
        assert_eq!(stats.packet_count, 2);
        assert_eq!(stats.bytes, 20);
        assert!(stats.has_keyframe);
        assert_eq!(buffer.packets.front().unwrap().pts_us, 60);
    }

    #[test]
    fn snapshot_starts_at_latest_keyframe_before_requested_boundary() {
        let mut buffer = ReplayBuffer::new(10_000, 10_000);
        for (pts, key) in [
            (0, true),
            (10, false),
            (20, false),
            (30, true),
            (40, false),
            (50, false),
            (60, true),
            (70, false),
        ] {
            buffer.push(packet(pts, key, 10)).unwrap();
        }
        let clip = buffer.snapshot_last(35);
        assert_eq!(clip.first().unwrap().pts_us, 30);
        assert_eq!(clip.len(), 5);
    }

    #[test]
    fn snapshot_uses_oldest_available_keyframe() {
        let mut buffer = ReplayBuffer::new(10_000, 10_000);
        buffer.push(packet(100, true, 10)).unwrap();
        buffer.push(packet(110, false, 10)).unwrap();
        let clip = buffer.snapshot_last(500);
        assert_eq!(clip.len(), 2);
        assert!(clip[0].is_keyframe);
    }

    #[test]
    fn byte_limit_evicts_whole_gops() {
        let mut buffer = ReplayBuffer::new(10_000, 50);
        for (pts, key) in [
            (0, true),
            (10, false),
            (20, false),
            (30, true),
            (40, false),
            (50, false),
        ] {
            buffer.push(packet(pts, key, 10)).unwrap();
        }
        assert_eq!(buffer.stats().bytes, 30);
        assert_eq!(buffer.packets.front().unwrap().pts_us, 30);
    }

    #[test]
    fn oversized_single_gop_is_dropped_to_respect_hard_limit() {
        let mut buffer = ReplayBuffer::new(10_000, 15);
        buffer.push(packet(0, true, 10)).unwrap();
        buffer.push(packet(10, false, 10)).unwrap();
        assert_eq!(buffer.stats().bytes, 0);
        assert_eq!(buffer.stats().packet_count, 0);
    }

    #[test]
    fn rejects_invalid_timestamps_and_durations() {
        let mut buffer = ReplayBuffer::new(10_000, 10_000);
        buffer.push(packet(20, true, 10)).unwrap();
        assert_eq!(
            buffer.push(packet(10, false, 10)),
            Err(PushError::NonMonotonicTimestamp)
        );
        let mut invalid = packet(30, false, 10);
        invalid.duration_us = -1;
        assert_eq!(buffer.push(invalid), Err(PushError::NegativeDuration));
    }

    #[test]
    fn does_not_retain_inter_frames_without_a_keyframe_head() {
        let mut buffer = ReplayBuffer::new(10_000, 15);
        buffer.push(packet(0, true, 10)).unwrap();
        buffer.push(packet(10, false, 10)).unwrap();
        assert_eq!(buffer.stats().packet_count, 0);
        buffer.push(packet(20, false, 5)).unwrap();
        assert_eq!(buffer.stats().packet_count, 0);
        buffer.push(packet(30, true, 10)).unwrap();
        buffer.push(packet(40, false, 5)).unwrap();
        assert_eq!(buffer.stats().packet_count, 2);
        assert!(buffer.stats().has_keyframe);
    }

    #[test]
    fn snapshots_keep_payloads_alive_after_eviction() {
        let mut buffer = ReplayBuffer::new(10_000, 10_000);
        buffer.push(packet(0, true, 10)).unwrap();
        buffer.push(packet(10, false, 10)).unwrap();
        let snapshot = buffer.snapshot_last(10_000);
        buffer.push(packet(20, true, 10)).unwrap();
        assert_eq!(snapshot[0].payload, 0);
        assert_eq!(snapshot.len(), 2);
    }
}
