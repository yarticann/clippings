#[path = "../src/replay/mod.rs"]
mod replay;

use replay::audio_capture::{CaptureEndpoint, CaptureKind, CaptureMessage, CaptureWorker};
use replay::audio_devices::enumerate_audio_endpoints;
use replay::audio_monitor::AudioMonitor;
use std::time::{Duration, Instant};

fn main() -> Result<(), String> {
    let outputs = enumerate_audio_endpoints(CaptureKind::PlaybackLoopback)?;
    let inputs = enumerate_audio_endpoints(CaptureKind::Microphone)?;
    println!(
        "OUTPUTS={:?}",
        outputs.iter().map(|e| &e.name).collect::<Vec<_>>()
    );
    println!(
        "INPUTS={:?}",
        inputs.iter().map(|e| &e.name).collect::<Vec<_>>()
    );

    let output = outputs
        .iter()
        .find(|e| e.name.contains("USB Audio CODEC"))
        .ok_or("USB Audio CODEC output endpoint not found")?;
    let input = inputs
        .iter()
        .find(|e| e.name.contains("VIVE Pro Mutimedia Audio"))
        .ok_or("VIVE Pro Mutimedia Audio microphone endpoint not found")?;

    println!("MONITOR_OUTPUT={} (selected explicitly)", output.name);
    println!("MIC_SOURCE={} (selected explicitly)", input.name);
    println!("MONITOR_GAIN=0.12; TEST_DURATION_SECONDS=6; NO_PLAYBACK_LOOPBACK_CAPTURE=true");

    let monitor = AudioMonitor::start(output.device_id.clone())?;
    let mut capture = CaptureWorker::spawn(CaptureEndpoint {
        device_id: input.device_id.clone(),
        stream_id: 9001,
        kind: CaptureKind::Microphone,
    })?;

    let start = Instant::now();
    let mut started = false;
    let mut blocks = 0u64;
    let mut submitted = 0u64;
    let mut queue_full = 0u64;
    let mut peak = 0.0f32;
    let mut errors = Vec::new();

    while start.elapsed() < Duration::from_secs(6) {
        match capture.try_recv() {
            Ok(CaptureMessage::Started { .. }) => {
                started = true;
                println!("MIC_CAPTURE_STARTED=true");
            }
            Ok(CaptureMessage::Block(block)) => {
                blocks += 1;
                if block.timestamp_error {
                    continue;
                }
                for sample in &block.samples {
                    if sample.is_finite() {
                        peak = peak.max(sample.abs());
                    }
                }
                let samples = block
                    .samples
                    .into_iter()
                    .map(|s| {
                        if s.is_finite() {
                            (s * 0.12).clamp(-0.25, 0.25)
                        } else {
                            0.0
                        }
                    })
                    .collect();
                match monitor.submit(samples) {
                    Ok(()) => submitted += 1,
                    Err("monitor queue is full") => queue_full += 1,
                    Err(error) => errors.push(error.to_string()),
                }
            }
            Ok(CaptureMessage::Failed { error, .. }) => errors.push(error),
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                errors.push("microphone capture worker disconnected".into());
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }

    capture.stop();
    drop(monitor);
    println!(
        "RESULT started={started} blocks={blocks} submitted={submitted} queue_full={queue_full} mic_peak={peak:.4} errors={errors:?}"
    );
    println!("MONITOR_STOPPED_CLEANLY=true");
    Ok(())
}
