#[path = "../src/replay/mod.rs"]
mod replay;

use replay::audio_capture::{CaptureEndpoint, CaptureKind, CaptureMessage};
use replay::audio_capture_group::CaptureWorkerGroup;
use replay::audio_devices::enumerate_audio_endpoints;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

fn main() -> Result<(), String> {
    let render = enumerate_audio_endpoints(CaptureKind::PlaybackLoopback)?;
    let capture = enumerate_audio_endpoints(CaptureKind::Microphone)?;
    let mut group = CaptureWorkerGroup::new();
    let mut labels = BTreeMap::new();
    let mut next_id = 1u32;
    for d in render.iter().chain(capture.iter()) {
        let stream_id = next_id;
        next_id += 1;
        group.add(CaptureEndpoint {
            device_id: d.device_id.clone(),
            stream_id,
            kind: d.kind,
        })?;
        labels.insert(stream_id, format!("{:?}: {}", d.kind, d.name));
    }
    println!("TESTING_ENDPOINTS={labels:?}");
    let start = Instant::now();
    let mut blocks: BTreeMap<u32, u64> = BTreeMap::new();
    let mut samples: BTreeMap<u32, u64> = BTreeMap::new();
    let mut first_pts: BTreeMap<u32, u64> = BTreeMap::new();
    let mut last_pts: BTreeMap<u32, u64> = BTreeMap::new();
    let mut errors = Vec::new();
    let mut timestamp_errors = 0u64;
    let mut discontinuities = 0u64;
    while start.elapsed() < Duration::from_secs(8) {
        for (id, message) in group.drain_ready() {
            match message {
                CaptureMessage::Started { .. } => {}
                CaptureMessage::Block(b) => {
                    *blocks.entry(id).or_default() += 1;
                    *samples.entry(id).or_default() += b.samples.len() as u64;
                    first_pts.entry(id).or_insert(b.qpc_pts_us);
                    last_pts.insert(id, b.qpc_pts_us);
                    timestamp_errors += u64::from(b.timestamp_error);
                    discontinuities += u64::from(b.discontinuity);
                }
                CaptureMessage::Failed { stream_id, error } => {
                    errors.push(format!("{stream_id}: {error}"))
                }
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let dropped = group.dropped_blocks();
    group.stop_all();
    println!("BLOCKS={blocks:?}");
    println!("SAMPLES={samples:?}");
    println!("FIRST_QPC_US={first_pts:?}");
    println!("LAST_QPC_US={last_pts:?}");
    println!("TIMESTAMP_ERRORS={timestamp_errors} DISCONTINUITIES={discontinuities}");
    println!("DROPPED={dropped}");
    println!("FAILURES={errors:?}");
    Ok(())
}
