#[path = "../src/replay/mod.rs"]
mod replay;

use replay::audio_capture::{CaptureEndpoint, CaptureKind, CaptureMessage, CaptureWorker};
use replay::audio_devices::default_playback_endpoint;
use std::time::{Duration, Instant};

fn main() -> Result<(), String> {
    let endpoint = default_playback_endpoint()?;
    println!("DEFAULT_ENDPOINT_NAME={}", endpoint.name);
    println!("DEFAULT_ENDPOINT_ID={}", endpoint.device_id);
    let mut worker = CaptureWorker::spawn(CaptureEndpoint {
        device_id: endpoint.device_id,
        stream_id: 2,
        kind: CaptureKind::PlaybackLoopback,
    })?;
    let start = Instant::now();
    let mut blocks = 0u64;
    let mut samples = 0u64;
    let mut nonzero = 0u64;
    let mut peak = 0.0f32;
    let mut sum_sq = 0.0f64;
    let mut first_pts = None;
    let mut last_pts = 0u64;
    let mut timestamp_errors = 0u64;
    let mut discontinuities = 0u64;
    let mut started = false;
    let mut failures = Vec::new();
    while start.elapsed() < Duration::from_secs(12) {
        loop {
            match worker.try_recv() {
                Ok(CaptureMessage::Started { .. }) => started = true,
                Ok(CaptureMessage::Block(block)) => {
                    blocks += 1;
                    first_pts.get_or_insert(block.qpc_pts_us);
                    last_pts = block.qpc_pts_us;
                    timestamp_errors += u64::from(block.timestamp_error);
                    discontinuities += u64::from(block.discontinuity);
                    for sample in block.samples {
                        let value = if sample.is_finite() { sample } else { 0.0 };
                        peak = peak.max(value.abs());
                        sum_sq += (value as f64) * (value as f64);
                        nonzero += u64::from(value.abs() > 0.00001);
                        samples += 1;
                    }
                }
                Ok(CaptureMessage::Failed { error, .. }) => failures.push(error),
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let dropped = worker.dropped_blocks();
    worker.stop();
    let rms = if samples == 0 {
        0.0
    } else {
        (sum_sq / samples as f64).sqrt()
    };
    println!("STARTED={started} BLOCKS={blocks} SAMPLES={samples}");
    println!("PEAK={peak:.8} RMS={rms:.8} NONZERO_SAMPLES={nonzero}");
    println!("FIRST_QPC_US={first_pts:?} LAST_QPC_US={last_pts}");
    println!(
        "TIMESTAMP_ERRORS={timestamp_errors} DISCONTINUITIES={discontinuities} DROPPED={dropped}"
    );
    println!("FAILURES={failures:?}");
    Ok(())
}
