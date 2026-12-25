#[path = "../src/replay/mod.rs"]
mod replay;

use replay::audio_capture::{CaptureEndpoint, CaptureKind};
use replay::audio_devices::default_playback_endpoint;
use replay::audio_pipeline::{AudioPipeline, AudioPipelineConfig, PlaybackAudioSource};
use replay::qpc_clock::QpcClock;
use std::time::{Duration, Instant};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

fn main() -> Result<(), String> {
    let endpoint = default_playback_endpoint()?;
    let mut frequency = 0i64;
    let mut counter = 0i64;
    unsafe {
        QueryPerformanceFrequency(&mut frequency).map_err(|e| e.to_string())?;
        QueryPerformanceCounter(&mut counter).map_err(|e| e.to_string())?;
    }
    let clock = QpcClock::new(frequency as u64).map_err(str::to_string)?;
    let now_us = clock.to_microseconds(counter).map_err(str::to_string)?;
    // Approximate a first DXGI presentation timestamp slightly behind wall time.
    let qpc_origin_us = now_us.saturating_sub(100_000);
    println!("DEFAULT_ENDPOINT_NAME={}", endpoint.name);
    println!("QPC_ORIGIN_US={qpc_origin_us} NOW_US={now_us}");
    let mut pipeline = AudioPipeline::new(AudioPipelineConfig {
        qpc_origin_us,
        playback_sources: vec![PlaybackAudioSource {
            endpoint: CaptureEndpoint {
                device_id: endpoint.device_id,
                stream_id: 2,
                kind: CaptureKind::PlaybackLoopback,
            },
            gain: 1.0,
            enabled: true,
        }],
        microphone: None,
        monitor_output_device_id: None,
        aac_bitrate: 192_000,
        warnings: Vec::new(),
    })?;
    let start = Instant::now();
    let mut next_tick = start;
    let mut ticks = 0u64;
    let mut packets = 0u64;
    let mut max_peak = 0.0f32;
    let mut sum_rms = 0.0f64;
    let mut non_silent_ticks = 0u64;
    let mut capture_drops = 0u64;
    let mut mixer_drops = 0u64;
    let mut errors = Vec::new();
    while start.elapsed() < Duration::from_secs(12) {
        if Instant::now() < next_tick {
            std::thread::sleep(
                next_tick
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(2)),
            );
            continue;
        }
        let tick = pipeline.tick()?;
        ticks += 1;
        packets += tick.packets.len() as u64;
        max_peak = max_peak.max(tick.recording_peak);
        sum_rms += tick.recording_rms as f64;
        non_silent_ticks += u64::from(tick.recording_peak > 0.0001);
        capture_drops = tick.capture_dropped_blocks;
        mixer_drops = tick.mixer_dropped_blocks;
        if !tick.errors.is_empty() {
            errors.extend(tick.errors);
        }
        next_tick += Duration::from_millis(20);
    }
    let flushed = pipeline.finish()?;
    packets += flushed.len() as u64;
    println!("TICKS={ticks} AAC_PACKETS={packets} NON_SILENT_TICKS={non_silent_ticks}");
    println!(
        "MAX_MIX_PEAK={max_peak:.8} AVG_TICK_RMS={:.8}",
        if ticks == 0 {
            0.0
        } else {
            sum_rms / ticks as f64
        }
    );
    println!("CAPTURE_DROPS={capture_drops} MIXER_DROPS={mixer_drops}");
    println!("ERRORS={errors:?}");
    Ok(())
}
