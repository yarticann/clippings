//! Focused hardware probe using the production capture worker. Copy the built
//! executable into a fresh portable directory before running it.
#![allow(dead_code, unused_imports)]
#[path = "../src/capture/mod.rs"]
mod capture;
#[path = "../src/displays.rs"]
mod displays;
#[path = "../src/palette.rs"]
mod palette;
#[path = "../src/paths.rs"]
mod paths;
#[path = "../src/replay/mod.rs"]
mod replay;
#[path = "../src/runtime_health.rs"]
mod runtime_health;
#[path = "../src/settings.rs"]
mod settings;
#[path = "../src/theme.rs"]
mod theme;

use capture::ffmpeg_d3d11::FfmpegD3d11Worker;
use replay::{diagnostic_session::SessionId, session::ReplaySession};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

fn main() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let directory = exe.parent().ok_or("Missing executable directory")?;
    if !directory.join("portable.mode").is_file() {
        return Err("Run from a new isolated portable directory".into());
    }
    let output = directory.join("data").join("Clips");
    let policy = paths::PathPolicy::load_saved()?;
    if policy.clip_directory() != output {
        return Err("Probe requires its default isolated portable clip directory".into());
    }
    let config_path = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .ok_or("Pass the existing validation settings file as the first argument")?;
    let bytes = std::fs::read(config_path).map_err(|e| e.to_string())?;
    let config: settings::Settings = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if config.audio.microphone_device_id.is_none() {
        return Err("No microphone selected in the supplied settings".into());
    }
    std::fs::create_dir_all(&output).map_err(|e| e.to_string())?;
    let replay = Arc::new(Mutex::new(ReplaySession::new(150_000_000, 2_000_000_000)));
    let id = SessionId::new();
    replay
        .lock()
        .map_err(|e| e.to_string())?
        .begin_recording(id.clone());
    let worker = FfmpegD3d11Worker::start(
        Arc::clone(&replay),
        i64::from(config.video_bitrate_mbps) * 1_000_000,
        config.capture_resolution,
        config.frame_rate,
        config.audio,
        config.nvenc_preset,
        config.display_id,
    )?;
    println!("SESSION={} FPS={}", id.as_str(), config.frame_rate);
    std::thread::sleep(Duration::from_secs(3));
    let status = worker.status().lock().map_err(|e| e.to_string())?.clone();
    println!("STATUS={status}");
    if !status.starts_with("Capture active") {
        worker.stop()?;
        return Err(format!("Capture did not initialize: {status}"));
    }
    std::thread::sleep(Duration::from_secs(117));
    worker.stop()?;
    let snapshot = replay
        .lock()
        .map_err(|e| e.to_string())?
        .snapshot_last(125_000_000)?;
    let clip = output.join(format!(
        "clip-{}-validation.mp4",
        snapshot.session_id().as_str()
    ));
    snapshot.write_mp4(&clip)?;
    println!("CLIP={}", clip.display());
    Ok(())
}
