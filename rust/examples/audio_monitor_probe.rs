#[path = "../src/replay/mod.rs"]
mod replay;

use replay::audio_capture::CaptureKind;
use replay::audio_devices::enumerate_audio_endpoints;
use replay::audio_monitor::AudioMonitor;
use std::thread;
use std::time::Duration;

fn main() -> Result<(), String> {
    let endpoints = enumerate_audio_endpoints(CaptureKind::PlaybackLoopback)?;
    println!(
        "RENDER_ENDPOINTS={:?}",
        endpoints
            .iter()
            .map(|e| (&e.name, &e.device_id))
            .collect::<Vec<_>>()
    );
    let endpoint = endpoints
        .first()
        .ok_or("no active render endpoint available")?;
    println!("OPENING_SILENT_MONITOR={}", endpoint.name);
    let monitor = AudioMonitor::start(endpoint.device_id.clone())?;
    let mut submitted = 0u64;
    let mut queue_full = 0u64;
    for _ in 0..40 {
        match monitor.submit(vec![0.0; 480 * 2]) {
            Ok(()) => submitted += 1,
            Err("monitor queue is full") => queue_full += 1,
            Err(error) => return Err(error.into()),
        }
        thread::sleep(Duration::from_millis(20));
    }
    println!("SILENT_BLOCKS_SUBMITTED={submitted} QUEUE_FULL={queue_full}");
    println!("DROPPED_BLOCKS={}", monitor.dropped_blocks());
    drop(monitor);
    println!("MONITOR_STOPPED_CLEANLY=true");
    Ok(())
}
