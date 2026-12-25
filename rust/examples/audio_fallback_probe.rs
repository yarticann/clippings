#[path = "../src/replay/mod.rs"]
mod replay;

use replay::audio_microphone::{FALLBACK_STREAM_ID, MicrophoneCaptureManager, PRIMARY_STREAM_ID};
use replay::audio_mixer::{AudioMixer, AudioSourceConfig};
use std::time::{Duration, Instant};

fn main() -> Result<(), String> {
    let fallback_id = "{0.0.1.00000000}.{f8df8466-368e-4d4f-82fe-fb0448fda9a8}";
    let mut mixer = AudioMixer::new();
    mixer.set_source(PRIMARY_STREAM_ID, AudioSourceConfig::microphone(1.0, false));
    mixer.set_source(
        FALLBACK_STREAM_ID,
        AudioSourceConfig::microphone(1.0, false),
    );
    let mut manager = MicrophoneCaptureManager::new(
        "{missing-primary-endpoint-for-fallback-test}".to_string(),
        Some(fallback_id.to_string()),
    )?;
    let start = Instant::now();
    let mut errors = Vec::new();
    while start.elapsed() < Duration::from_secs(3) {
        errors.extend(manager.poll(&mut mixer));
        std::thread::sleep(Duration::from_millis(10));
    }
    println!("FINAL_STATUS={:?}", manager.status());
    println!("DROPPED={}", manager.dropped_blocks());
    println!("ERRORS={errors:?}");
    Ok(())
}
