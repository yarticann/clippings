use std::path::Path;
use std::sync::Arc;

use ffmpeg_sys_next as ff;

use super::diagnostic_session::SessionId;
use super::ffmpeg_packet::{CodecParameters, FfmpegPacket, StreamSpec, write_mp4_multistream};
use super::multistream::{SynchronizedReplayBuffer, TimedPacket, VIDEO_STREAM_ID};

pub const AUDIO_STREAM_ID: u32 = 1;

pub struct ReplaySession {
    pub diagnostic_session_id: Option<SessionId>,
    pub buffer: SynchronizedReplayBuffer<FfmpegPacket>,
    pub video_codec_parameters: Option<CodecParameters>,
    pub video_time_base: Option<ff::AVRational>,
    pub audio_codec_parameters: Option<CodecParameters>,
    pub audio_time_base: Option<ff::AVRational>,
}

pub struct ReplaySnapshot {
    session_id: SessionId,
    video_codec_parameters: CodecParameters,
    video_time_base: ff::AVRational,
    audio_codec_parameters: CodecParameters,
    audio_time_base: ff::AVRational,
    packets: Vec<Arc<TimedPacket<FfmpegPacket>>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoCadence {
    pub packets: usize,
    pub timestamp_fps: Option<f64>,
    pub max_interval_us: i64,
}

fn video_cadence(pts: impl Iterator<Item = i64>) -> VideoCadence {
    let mut count = 0;
    let mut first = None;
    let mut last: Option<i64> = None;
    let mut max_interval = 0;
    for timestamp in pts {
        first.get_or_insert(timestamp);
        if let Some(previous) = last {
            max_interval = max_interval.max(timestamp.saturating_sub(previous));
        }
        last = Some(timestamp);
        count += 1;
    }
    let span = last.unwrap_or(0i64).saturating_sub(first.unwrap_or(0));
    VideoCadence {
        packets: count,
        timestamp_fps: (count > 1 && span > 0)
            .then(|| (count - 1) as f64 * 1_000_000.0 / span as f64),
        max_interval_us: max_interval,
    }
}

impl ReplaySnapshot {
    /// Packet cadence before muxing. Inspect the resulting MP4 for container cadence.
    pub fn video_cadence(&self) -> VideoCadence {
        video_cadence(
            self.packets
                .iter()
                .filter(|packet| packet.stream_id == VIDEO_STREAM_ID)
                .map(|packet| packet.pts_us),
        )
    }
    pub fn session_id(&self) -> &SessionId {
        &self.session_id
    }

    /// Writes a detached, synchronized A/V snapshot while capture continues.
    pub fn write_mp4(&self, path: &Path) -> Result<usize, String> {
        let streams = [
            StreamSpec {
                stream_id: VIDEO_STREAM_ID,
                codecpar: self.video_codec_parameters.as_ptr(),
                source_time_base: self.video_time_base,
            },
            StreamSpec {
                stream_id: AUDIO_STREAM_ID,
                codecpar: self.audio_codec_parameters.as_ptr(),
                source_time_base: self.audio_time_base,
            },
        ];
        unsafe {
            write_mp4_multistream(path, &streams, &self.packets)?;
        }
        Ok(self.packets.len())
    }
}

impl ReplaySession {
    /// A new recording has a new timestamp origin and diagnostic identity.
    pub fn begin_recording(&mut self, id: SessionId) {
        self.buffer.clear();
        self.video_codec_parameters = None;
        self.video_time_base = None;
        self.audio_codec_parameters = None;
        self.audio_time_base = None;
        self.diagnostic_session_id = Some(id);
    }

    pub fn stats(&self) -> super::multistream::MultiStreamStats {
        self.buffer.stats()
    }

    /// Rebuilds an empty replay window after settings change while capture is stopped.
    pub fn set_retention(&mut self, max_duration_us: i64, max_bytes: usize) {
        self.buffer = SynchronizedReplayBuffer::new(max_duration_us, max_bytes);
    }

    pub fn new(max_duration_us: i64, max_bytes: usize) -> Self {
        Self {
            diagnostic_session_id: None,
            buffer: SynchronizedReplayBuffer::new(max_duration_us, max_bytes),
            video_codec_parameters: None,
            video_time_base: None,
            audio_codec_parameters: None,
            audio_time_base: None,
        }
    }

    pub fn snapshot_last(&self, duration_us: i64) -> Result<ReplaySnapshot, String> {
        let video_codec_parameters = self
            .video_codec_parameters
            .as_ref()
            .ok_or_else(|| "Video capture has not initialized its encoder yet".to_string())?
            .clone();
        let video_time_base = self
            .video_time_base
            .ok_or_else(|| "Video timestamp metadata is unavailable".to_string())?;
        let audio_codec_parameters = self
            .audio_codec_parameters
            .as_ref()
            .ok_or_else(|| "Audio capture has not initialized its AAC encoder yet".to_string())?
            .clone();
        let audio_time_base = self
            .audio_time_base
            .ok_or_else(|| "Audio timestamp metadata is unavailable".to_string())?;
        let packets = self.buffer.snapshot_last(duration_us);
        if !packets
            .iter()
            .any(|packet| packet.stream_id == VIDEO_STREAM_ID)
        {
            return Err("There are no complete video keyframed packets to save yet".into());
        }
        if !packets
            .iter()
            .any(|packet| packet.stream_id == AUDIO_STREAM_ID)
        {
            return Err("No audio packets have reached the replay buffer yet".into());
        }
        Ok(ReplaySnapshot {
            session_id: self
                .diagnostic_session_id
                .clone()
                .ok_or_else(|| "Recording session identifier is unavailable".to_string())?,
            video_codec_parameters,
            video_time_base,
            audio_codec_parameters,
            audio_time_base,
            packets,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cadence_distinguishes_idle_gaps_from_nominal_rate() {
        let cadence = video_cadence([0, 16_667, 33_333, 1_033_333].into_iter());
        assert_eq!(cadence.packets, 4);
        assert_eq!(cadence.max_interval_us, 1_000_000);
        assert!(cadence.timestamp_fps.unwrap() < 3.0);
        assert_eq!(video_cadence([0].into_iter()).timestamp_fps, None);
    }

    #[test]
    fn new_recording_replaces_diagnostic_identity_and_stream_metadata() {
        let mut session = ReplaySession::new(10_000_000, 1_000_000);
        let first = SessionId::new();
        session.begin_recording(first);
        session.video_time_base = Some(ff::AVRational { num: 1, den: 60 });
        session.audio_time_base = Some(ff::AVRational {
            num: 1,
            den: 48_000,
        });
        let second = SessionId::new();
        session.begin_recording(second.clone());
        assert_eq!(session.diagnostic_session_id, Some(second));
        assert!(session.video_time_base.is_none());
        assert!(session.audio_time_base.is_none());
    }
}
