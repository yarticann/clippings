//! Opt-in, bounded metadata trace for the first ten seconds of microphone audio.
use super::audio_mixer::{PacketPlacement, RenderedSpan};
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct MicPacketTrace {
    pub stream_id: u32,
    pub device_frame_position: u64,
    pub qpc_timestamp_hns: u64,
    pub frame_count: usize,
    pub capture_read_qpc_us: u64,
    pub mixer_received_qpc_us: Option<u64>,
    pub timestamp_error: bool,
    pub discontinuity: bool,
    pub placement: Option<PacketPlacement>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct MicTraceWindow {
    pub pts_us: u64,
    pub frames: usize,
    pub packets: Vec<MicPacketTrace>,
    pub primary_spans: Vec<RenderedSpan>,
    pub fallback_spans: Vec<RenderedSpan>,
    /// AAC packet timestamps describe the combined mix.
    pub aac_packets: Vec<(i64, i64)>,
}

pub fn enabled() -> bool {
    std::env::var_os("CLIPPINGS_MIC_PACKET_TRACE").is_some()
}
