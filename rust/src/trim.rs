//! Isolated, file-based editing. Capture and replay state never enter this module.
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::SystemTime;
use windows::Win32::Storage::FileSystem::{
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW, REPLACE_FILE_FLAGS,
    ReplaceFileW,
};
use windows::core::PCWSTR;

const NO_WINDOW: u32 = 0x0800_0000;
static SEQUENCE: AtomicU64 = AtomicU64::new(0);
static DESTINATIONS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

#[derive(Clone, Debug)]
pub struct Media {
    pub duration: f64,
    pub fps: f64,
    pub width: u32,
    pub height: u32,
    pub pixel_format: Option<String>,
    pub audio: bool,
    pub audio_streams: usize,
    pub av_start_delta: Option<f64>,
}

pub fn tool(name: &str) -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let path = exe
        .parent()
        .ok_or("Application directory unavailable")?
        .join(name);
    #[cfg(test)]
    let path = if path.is_file() {
        path
    } else if name == "ffmpeg-mf.exe" {
        std::env::var_os("CLIPPINGS_MF_FFMPEG")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../third_party/ffmpeg-mf-fallback/bin/ffmpeg-mf.exe")
            })
    } else {
        std::env::var_os("FFMPEG_DIR")
            .map(PathBuf::from)
            .map(|p| p.join("bin").join(name))
            .unwrap_or(path)
    };
    if !path.is_file() {
        return Err(format!("{} is missing beside clippings.", name));
    }
    Ok(path)
}

fn command(name: &str) -> Result<Command, String> {
    let mut cmd = Command::new(tool(name)?);
    cmd.creation_flags(NO_WINDOW);
    Ok(cmd)
}

fn validate_software_input(media: &Media) -> Result<(), String> {
    if !matches!(media.pixel_format.as_deref(), Some("yuv420p" | "nv12"))
        || media.width % 2 != 0
        || media.height % 2 != 0
    {
        return Err("The software H.264 fallback requires an 8-bit 4:2:0 source with even dimensions. NVENC is unavailable for this export.".into());
    }
    Ok(())
}

fn fraction(value: Option<&serde_json::Value>) -> Option<f64> {
    let text = value?.as_str()?;
    let (a, b) = text.split_once('/').unwrap_or((text, "1"));
    let n = a.parse::<f64>().ok()? / b.parse::<f64>().ok()?;
    (n.is_finite() && n > 0.0).then_some(n)
}

fn positive(value: Option<&serde_json::Value>) -> Option<f64> {
    let n = value?.as_str()?.parse::<f64>().ok()?;
    (n.is_finite() && n > 0.0).then_some(n)
}

fn parse_probe(json: &serde_json::Value) -> Result<Media, String> {
    let streams = json["streams"].as_array().ok_or("No media streams found")?;
    let video = streams
        .iter()
        .find(|s| {
            s["codec_type"] == "video" && s["disposition"]["attached_pic"].as_u64() != Some(1)
        })
        .ok_or("The file has no video stream")?;
    let duration = positive(video.get("duration"))
        .or_else(|| positive(json["format"].get("duration")))
        .ok_or("Video duration is unavailable")?;
    let fps = fraction(video.get("avg_frame_rate"))
        .or_else(|| fraction(video.get("r_frame_rate")))
        .filter(|v| *v <= 1000.0)
        .ok_or("Video frame rate is unavailable")?;
    let width = video["width"]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .filter(|v| *v > 0)
        .ok_or("Invalid video width")?;
    let height = video["height"]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .filter(|v| *v > 0)
        .ok_or("Invalid video height")?;
    let audio = streams.iter().find(|s| s["codec_type"] == "audio");
    let start = |stream: &serde_json::Value| {
        stream["start_time"]
            .as_str()
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite())
    };
    let av_start_delta = audio.and_then(|a| Some(start(a)? - start(video)?));
    Ok(Media {
        duration,
        fps,
        width,
        height,
        pixel_format: video["pix_fmt"].as_str().map(str::to_owned),
        audio: audio.is_some(),
        audio_streams: streams
            .iter()
            .filter(|s| s["codec_type"] == "audio")
            .count(),
        av_start_delta,
    })
}

pub fn probe(path: &Path) -> Result<Media, String> {
    if !path.is_file() {
        return Err("The source clip is unavailable".into());
    }
    let output = command("ffprobe.exe")?
        .args([
            "-v",
            "error",
            "-show_streams",
            "-show_format",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .map_err(|e| format!("Could not inspect clip: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "Could not inspect clip: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let json =
        serde_json::from_slice(&output.stdout).map_err(|e| format!("Invalid probe output: {e}"))?;
    parse_probe(&json)
}

/// Decode one bounded thumbnail from the actual file. No persistent process is kept.
pub fn thumbnail(path: &Path) -> Result<Vec<u8>, String> {
    let output = command("ffmpeg.exe")?
        .creation_flags(NO_WINDOW | 0x0000_4000)
        .args(["-v", "error", "-nostdin", "-threads", "2", "-i"])
        .arg(path)
        .args([
            "-an",
            "-vf",
            "scale=320:180:force_original_aspect_ratio=decrease,pad=320:180:(ow-iw)/2:(oh-ih)/2",
            "-frames:v",
            "1",
            "-threads",
            "1",
            "-pix_fmt",
            "bgra",
            "-f",
            "rawvideo",
            "pipe:1",
        ])
        .output()
        .map_err(|e| format!("Could not decode thumbnail: {e}"))?;
    if !output.status.success() || output.stdout.len() != 320 * 180 * 4 {
        return Err("Could not decode clip thumbnail.".into());
    }
    Ok(output.stdout)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub start: u64,
    pub end: u64,
}

impl Selection {
    pub fn full(media: &Media) -> Self {
        Self {
            start: 0,
            end: (media.duration * media.fps).ceil().max(1.0) as u64,
        }
    }
    pub fn validate(self, media: &Media) -> Result<Self, String> {
        if self.start >= self.end || self.end > Self::full(media).end {
            Err("Select at least one frame within the clip.".into())
        } else {
            Ok(self)
        }
    }
    pub fn seconds(self, media: &Media) -> (f64, f64) {
        (
            self.start as f64 / media.fps,
            (self.end as f64 / media.fps).min(media.duration),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportMode {
    Duplicate,
    Overwrite,
}

struct Destination(String);
impl Destination {
    fn acquire(path: &Path) -> Result<Self, String> {
        let parent = path
            .parent()
            .ok_or("Destination folder unavailable")?
            .canonicalize()
            .map_err(|e| format!("Destination folder unavailable: {e}"))?;
        let name = path
            .file_name()
            .ok_or("Invalid destination filename")?
            .to_string_lossy();
        let key = parent.join(name.as_ref()).to_string_lossy().to_lowercase();
        let mut set = DESTINATIONS
            .get_or_init(Default::default)
            .lock()
            .map_err(|_| "Export lock unavailable")?;
        if !set.insert(key.clone()) {
            return Err("An export to this destination is already running.".into());
        }
        Ok(Self(key))
    }
}
impl Drop for Destination {
    fn drop(&mut self) {
        if let Some(set) = DESTINATIONS.get() {
            if let Ok(mut set) = set.lock() {
                set.remove(&self.0);
            }
        }
    }
}

struct Temporary(PathBuf);
impl Temporary {
    fn create(parent: &Path, suffix: &str) -> Result<Self, String> {
        for _ in 0..100 {
            let n = SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!(
                ".clippings-trim-{}-{n}.{suffix}",
                std::process::id()
            ));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(_) => return Ok(Self(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("Cannot create temporary export: {e}")),
            }
        }
        Err("Could not allocate a temporary export.".into())
    }
}
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

fn publish(temp: &Path, destination: &Path, mode: ExportMode) -> Result<(), String> {
    let from = wide(temp);
    let to = wide(destination);
    if mode == ExportMode::Duplicate {
        return unsafe {
            MoveFileExW(
                PCWSTR(from.as_ptr()),
                PCWSTR(to.as_ptr()),
                MOVEFILE_WRITE_THROUGH,
            )
        }
        .map_err(|e| format!("Could not publish a new clip (the name may already exist): {e}"));
    }
    // Keep a recovery copy through the replacement operation.
    let parent = destination
        .parent()
        .ok_or("Destination folder unavailable")?;
    let backup = loop {
        let n = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(
            ".clippings-recovery-{}-{n}.bak",
            std::process::id()
        ));
        if !path.exists() {
            break path;
        }
    };
    let backup_w = wide(&backup);
    let result = unsafe {
        ReplaceFileW(
            PCWSTR(to.as_ptr()),
            PCWSTR(from.as_ptr()),
            PCWSTR(backup_w.as_ptr()),
            REPLACE_FILE_FLAGS(0),
            None,
            None,
        )
    };
    match result {
        Ok(()) => {
            let _ = fs::remove_file(backup);
            Ok(())
        }
        Err(e) => {
            if backup.exists() {
                let restore = unsafe {
                    MoveFileExW(
                        PCWSTR(backup_w.as_ptr()),
                        PCWSTR(to.as_ptr()),
                        MOVEFILE_WRITE_THROUGH | MOVEFILE_REPLACE_EXISTING,
                    )
                };
                if let Err(restore_error) = restore {
                    return Err(format!(
                        "Replacement failed: {e}. Original recovery file retained at {}: {restore_error}",
                        backup.display()
                    ));
                }
            }
            Err(format!("Replacement failed: {e}. Original retained."))
        }
    }
}

fn publish_renamed(temp: &Path, source: &Path, destination: &Path) -> Result<(), String> {
    // Keep the original in the same directory until the validated output is installed.
    // A no-replace move protects unrelated files that appear after the initial check.
    let parent = source.parent().ok_or("Source folder unavailable")?;
    let backup = loop {
        let n = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(
            ".clippings-recovery-{}-{n}.bak",
            std::process::id()
        ));
        if !candidate.exists() {
            break candidate;
        }
    };
    let from = wide(source);
    let backup_w = wide(&backup);
    unsafe {
        MoveFileExW(
            PCWSTR(from.as_ptr()),
            PCWSTR(backup_w.as_ptr()),
            MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|e| format!("Could not preserve original for replacement: {e}"))?;
    if let Err(error) = publish(temp, destination, ExportMode::Duplicate) {
        let restore = unsafe {
            MoveFileExW(
                PCWSTR(backup_w.as_ptr()),
                PCWSTR(from.as_ptr()),
                MOVEFILE_WRITE_THROUGH,
            )
        };
        return match restore {
            Ok(()) => Err(format!("{error}. Original restored.")),
            Err(e) => Err(format!(
                "{error}. Original retained at {}: {e}",
                backup.display()
            )),
        };
    }
    // The new clip is complete. A failed cleanup leaves the recovery copy intact.
    let _ = fs::remove_file(backup);
    Ok(())
}

fn validate_output(output: &Media, source: &Media, expected: f64) -> Result<(), String> {
    let tolerance = (2.0 / source.fps).max(0.15);
    if (output.duration - expected).abs() > tolerance {
        return Err(format!(
            "Export duration {:.3}s differs from requested {:.3}s.",
            output.duration, expected
        ));
    }
    if (output.width, output.height) != (source.width, source.height) {
        return Err("Export resolution differs from the source.".into());
    }
    if output.audio != source.audio {
        return Err("Export audio stream does not match the source.".into());
    }
    if let Some(delta) = output.av_start_delta {
        if delta.abs() > source.av_start_delta.unwrap_or(0.0).abs() + tolerance {
            return Err("Export audio and video start times are out of sync.".into());
        }
    }
    Ok(())
}

fn identity(path: &Path) -> Result<(u64, Option<SystemTime>), String> {
    let metadata = fs::metadata(path).map_err(|e| format!("Source unavailable: {e}"))?;
    if !metadata.is_file() {
        return Err("Source is not a file.".into());
    }
    Ok((metadata.len(), metadata.modified().ok()))
}

/// Runs on a worker. Cancellation is honored until the atomic publication begins.
#[derive(Debug, Clone)]
pub struct ExportMetrics {
    pub encoder: &'static str,
    pub processing: std::time::Duration,
    pub validation: std::time::Duration,
    pub publication: std::time::Duration,
    pub output_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportPreset {
    Normal,
    Discord,
}

const DISCORD_LIMIT: u64 = 20_000_000;
const DISCORD_TARGET: u64 = 19_000_000;
const DISCORD_AUDIO_BPS: u64 = 96_000;
const MIN_VIDEO_BPS: u64 = 64_000;
const MAX_VIDEO_BPS: u64 = 150_000_000;

#[derive(Clone, Copy, Debug)]
pub struct SizePlan {
    pub video_bps: u64,
    pub estimated_bytes: u64,
}

pub fn discord_plan(duration: f64, audio_streams: usize) -> Result<SizePlan, String> {
    if !duration.is_finite() || duration <= 0.0 {
        return Err("Select a valid duration first.".into());
    }
    let audio_bps = DISCORD_AUDIO_BPS.saturating_mul(audio_streams as u64);
    // Reserve 4% for the container and another 3% for rate-control variation.
    let total_budget = (DISCORD_TARGET as f64 * 8.0 * 0.96 * 0.97 / duration) as u64;
    let video_bps = total_budget.saturating_sub(audio_bps).min(MAX_VIDEO_BPS);
    if video_bps < MIN_VIDEO_BPS {
        return Err("This selection is too long for the 20 MB limit at the minimum video and audio rates. Select a shorter range.".into());
    }
    let estimated_bytes = (((video_bps + audio_bps) as f64 * duration / 8.0) / 0.96).ceil() as u64;
    Ok(SizePlan {
        video_bps,
        estimated_bytes,
    })
}

#[cfg(test)]
pub fn export(
    source: &Path,
    destination: &Path,
    mode: ExportMode,
    media: &Media,
    selection: Selection,
    cancel: Arc<AtomicBool>,
    progress: Arc<AtomicU64>,
) -> Result<PathBuf, String> {
    export_measured(
        source,
        destination,
        mode,
        media,
        selection,
        cancel,
        progress,
        ExportPreset::Normal,
    )
    .map(|(path, _)| path)
}

pub fn export_measured(
    source: &Path,
    destination: &Path,
    mode: ExportMode,
    media: &Media,
    selection: Selection,
    cancel: Arc<AtomicBool>,
    progress: Arc<AtomicU64>,
    preset: ExportPreset,
) -> Result<(PathBuf, ExportMetrics), String> {
    export_measured_inner(
        source,
        destination,
        mode,
        media,
        selection,
        cancel,
        progress,
        preset,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn export_measured_inner(
    source: &Path,
    destination: &Path,
    mode: ExportMode,
    media: &Media,
    selection: Selection,
    cancel: Arc<AtomicBool>,
    progress: Arc<AtomicU64>,
    preset: ExportPreset,
    force_software: bool,
) -> Result<(PathBuf, ExportMetrics), String> {
    let processing_start = std::time::Instant::now();
    let mut encoder = "stream copy";
    selection.validate(media)?;
    let source_path = source
        .canonicalize()
        .map_err(|e| format!("Source unavailable: {e}"))?;
    if !source
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
        || !destination
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
    {
        return Err("Trim exports require MP4 files.".into());
    }
    let renamed = mode == ExportMode::Overwrite && destination != source;
    if renamed && (destination.parent() != source.parent() || destination.exists()) {
        return Err("The replacement filename must be available in the original folder.".into());
    }
    if mode == ExportMode::Duplicate && (destination.exists() || destination == source) {
        return Err("A clip with that name already exists.".into());
    }
    let _lock = Destination::acquire(destination)?;
    let _source_lock = if renamed {
        Some(Destination::acquire(source)?)
    } else {
        None
    };
    let original = identity(&source_path)?;
    let parent = destination
        .parent()
        .ok_or("Destination folder unavailable")?;
    let temp = Temporary::create(parent, "partial")?;
    let (start, end) = selection.seconds(media);
    let duration = end - start;
    if duration <= 0.0 {
        return Err("Selected duration is empty.".into());
    }
    if cancel.load(Ordering::Acquire) {
        return Err("Export cancelled.".into());
    }
    let mut video_bps = match preset {
        ExportPreset::Normal => None,
        ExportPreset::Discord => Some(discord_plan(duration, media.audio_streams)?.video_bps),
    };
    let mut attempts = 0;
    let output_bytes = loop {
        attempts += 1;
        if selection == Selection::full(media) && preset == ExportPreset::Normal {
            // A complete copy preserves every stream and avoids a needless transcode.
            let mut input = File::open(&source_path).map_err(|e| e.to_string())?;
            let mut output = File::create(&temp.0).map_err(|e| e.to_string())?;
            let mut buffer = [0u8; 1024 * 1024];
            let mut copied = 0u64;
            loop {
                if cancel.load(Ordering::Acquire) {
                    return Err("Export cancelled.".into());
                }
                let n = input.read(&mut buffer).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                output.write_all(&buffer[..n]).map_err(|e| e.to_string())?;
                copied += n as u64;
                progress.store(
                    (copied.saturating_mul(1000) / original.0.max(1)).min(999),
                    Ordering::Relaxed,
                );
            }
            output
                .sync_all()
                .map_err(|e| format!("Could not flush export: {e}"))?;
        } else {
            let mut hardware = !force_software;
            loop {
                if !hardware {
                    validate_software_input(media)?;
                }
                encoder = if hardware { "h264_nvenc" } else { "h264_mf" };
                let log = Temporary::create(parent, "log")?;
                let stderr = File::create(&log.0).map_err(|e| e.to_string())?;
                let mut command = command(if hardware {
                    "ffmpeg.exe"
                } else {
                    "ffmpeg-mf.exe"
                })?;
                command
                    .args([
                        "-hide_banner",
                        "-v",
                        "error",
                        "-nostdin",
                        "-y",
                        "-filter_threads",
                        "2",
                        "-ss",
                    ])
                    .arg(format!("{start:.9}"))
                    .arg("-i")
                    .arg(&source_path)
                    .args([
                        "-t",
                        &format!("{duration:.9}"),
                        "-map",
                        "0:v:0",
                        "-map",
                        "0:a?",
                    ]);
                if let Some(bitrate) = video_bps {
                    command.args(["-c:v", if hardware { "h264_nvenc" } else { "h264_mf" }]);
                    if hardware {
                        command.args(["-preset", "p5", "-rc", "cbr"]);
                    } else {
                        command.args([
                            "-pix_fmt",
                            "nv12",
                            "-profile:v",
                            "100",
                            "-hw_encoding",
                            "0",
                            "-rate_control",
                            "cbr",
                        ]);
                    }
                    command.args([
                        "-b:v",
                        &bitrate.to_string(),
                        "-maxrate",
                        &bitrate.to_string(),
                        "-bufsize",
                        &bitrate.saturating_mul(2).to_string(),
                    ]);
                } else if hardware {
                    command.args([
                        "-c:v",
                        "h264_nvenc",
                        "-preset",
                        "p5",
                        "-rc",
                        "vbr",
                        "-cq",
                        "22",
                        "-b:v",
                        "0",
                    ]);
                } else {
                    command.args([
                        "-c:v",
                        "h264_mf",
                        "-pix_fmt",
                        "nv12",
                        "-profile:v",
                        "100",
                        "-hw_encoding",
                        "0",
                        "-rate_control",
                        "quality",
                        "-quality",
                        "95",
                        "-b:v",
                        "20M",
                    ]);
                }
                let mut child = command
                    .args([
                        "-fps_mode",
                        "passthrough",
                        "-c:a",
                        "aac",
                        "-b:a",
                        if preset == ExportPreset::Discord {
                            "96k"
                        } else {
                            "192k"
                        },
                        "-movflags",
                        "+faststart",
                        "-progress",
                        "pipe:1",
                        "-nostats",
                        "-f",
                        "mp4",
                    ])
                    .arg(&temp.0)
                    .creation_flags(NO_WINDOW | 0x0000_4000)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::from(stderr))
                    .spawn()
                    .map_err(|e| format!("Could not start FFmpeg: {e}"))?;
                let stdout = child
                    .stdout
                    .take()
                    .ok_or("FFmpeg progress pipe unavailable")?;
                let progress_reader = Arc::clone(&progress);
                let reader = std::thread::spawn(move || {
                    use std::io::BufRead;
                    for line in std::io::BufReader::new(stdout)
                        .lines()
                        .map_while(Result::ok)
                    {
                        if let Some(value) = line
                            .strip_prefix("out_time_us=")
                            .and_then(|v| v.parse::<u64>().ok())
                        {
                            progress_reader.store(
                                ((value as f64 / 1_000_000.0 / duration) * 1000.0).clamp(0.0, 999.0)
                                    as u64,
                                Ordering::Relaxed,
                            );
                        }
                    }
                });
                let status = loop {
                    if cancel.load(Ordering::Acquire) {
                        let _ = child.kill();
                        let _ = child.wait();
                        let _ = reader.join();
                        return Err("Export cancelled.".into());
                    }
                    match child.try_wait() {
                        Ok(Some(status)) => break status,
                        Ok(None) => std::thread::sleep(std::time::Duration::from_millis(75)),
                        Err(e) => {
                            let _ = child.kill();
                            let _ = child.wait();
                            let _ = reader.join();
                            return Err(format!("FFmpeg failed: {e}"));
                        }
                    }
                };
                let _ = reader.join();
                if !status.success() {
                    let mut message = String::new();
                    if let Ok(file) = File::open(&log.0) {
                        let _ = file.take(8192).read_to_string(&mut message);
                    }
                    if hardware
                        && (message.contains("No capable devices")
                            || message.contains("Cannot load")
                            || message.contains("Error while opening encoder")
                            || message.contains("InitializeEncoder failed")
                            || message.contains("Unknown encoder"))
                    {
                        hardware = false;
                        continue;
                    }
                    return Err(format!("FFmpeg export failed: {}", message.trim()));
                }
                File::options()
                    .write(true)
                    .open(&temp.0)
                    .and_then(|f| f.sync_all())
                    .map_err(|e| format!("Could not flush export: {e}"))?;
                break;
            }
        }
        let bytes = fs::metadata(&temp.0)
            .map_err(|e| format!("Could not inspect export size: {e}"))?
            .len();
        if preset == ExportPreset::Discord && bytes >= DISCORD_LIMIT {
            if attempts >= 3 {
                return Err("Could not meet the 20 MB limit after three attempts. Shorten the selection and try again.".into());
            }
            let current = video_bps.unwrap_or(MIN_VIDEO_BPS);
            let next = ((current as f64 * DISCORD_TARGET as f64 / bytes as f64 * 0.90) as u64)
                .max(MIN_VIDEO_BPS);
            if next >= current {
                return Err(
                    "The minimum video bitrate cannot meet the 20 MB limit. Shorten the selection."
                        .into(),
                );
            }
            video_bps = Some(next);
            progress.store(0, Ordering::Relaxed);
            continue;
        }
        break bytes;
    };
    let processing = processing_start.elapsed();
    if cancel.load(Ordering::Acquire) {
        return Err("Export cancelled.".into());
    }
    let validation_start = std::time::Instant::now();
    let output = probe(&temp.0)?;
    validate_output(&output, media, duration)?;
    let validation = validation_start.elapsed();
    if cancel.load(Ordering::Acquire) {
        return Err("Export cancelled.".into());
    }
    if mode == ExportMode::Overwrite && identity(&source_path)? != original {
        return Err("The original clip changed during export; replacement was cancelled.".into());
    }
    let publication_start = std::time::Instant::now();
    if renamed {
        publish_renamed(&temp.0, source, destination)?;
    } else {
        publish(&temp.0, destination, mode)?;
    }
    progress.store(1000, Ordering::Release);
    Ok((
        destination.to_path_buf(),
        ExportMetrics {
            encoder,
            processing,
            validation,
            publication: publication_start.elapsed(),
            output_bytes,
        },
    ))
}

/// Bounded preview stream. FFmpeg decodes only while the editor requests it.
pub enum PreviewEvent {
    Frame {
        seconds: f64,
        width: u32,
        height: u32,
        bgra: Vec<u8>,
    },
    End,
    Error(String),
}
pub struct Preview {
    cancel: Arc<AtomicBool>,
    children: Arc<Mutex<Vec<std::process::Child>>>,
    pub events: std::sync::mpsc::Receiver<PreviewEvent>,
}
impl Drop for Preview {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Ok(mut children) = self.children.lock() {
            for child in children.iter_mut() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}
fn preview_dimensions(width: u32, height: u32) -> (u32, u32) {
    let scale = (480.0 / width.max(1) as f64).min(270.0 / height.max(1) as f64);
    (
        ((width as f64 * scale).round() as u32).max(1),
        ((height as f64 * scale).round() as u32).max(1),
    )
}
impl Preview {
    pub fn start(path: &Path, seconds: f64, playing: bool, media: &Media) -> Result<Self, String> {
        let (width, height) = preview_dimensions(media.width, media.height);
        let filter = if playing {
            format!("fps=24,scale={width}:{height}")
        } else {
            format!("scale={width}:{height}")
        };
        let mut cmd = command("ffmpeg.exe")?;
        cmd.args([
            "-v",
            "error",
            "-nostdin",
            "-filter_threads",
            "2",
            "-ss",
            &format!("{seconds:.9}"),
            "-i",
        ])
        .arg(path)
        .args(["-an", "-vf", &filter, "-pix_fmt", "bgra"]);
        if !playing {
            cmd.args(["-frames:v", "1"]);
        }
        cmd.args(["-threads", "1", "-f", "rawvideo", "pipe:1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Could not start preview: {e}"))?;
        let stdout = child.stdout.take().ok_or("Preview pipe unavailable")?;
        let mut processes = vec![child];
        if playing && media.audio {
            let player = command("ffplay.exe").and_then(|mut player| {
                player
                    .args([
                        "-nodisp",
                        "-autoexit",
                        "-loglevel",
                        "error",
                        "-ss",
                        &format!("{seconds:.9}"),
                        "-i",
                    ])
                    .arg(path)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .map_err(|e| format!("Could not start audio preview: {e}"))
            });
            match player {
                Ok(child) => processes.push(child),
                Err(error) => {
                    for child in &mut processes {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                    return Err(error);
                }
            }
        }
        let children = Arc::new(Mutex::new(processes));
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancel);
        let (tx, events) = std::sync::mpsc::sync_channel(2);
        std::thread::spawn(move || {
            let mut input = stdout;
            let mut index = 0u64;
            let clock = std::time::Instant::now();
            loop {
                if stop.load(Ordering::Acquire) {
                    break;
                }
                let mut raw = vec![0; width as usize * height as usize * 4];
                if input.read_exact(&mut raw).is_err() {
                    let mut event = if index == 0 {
                        PreviewEvent::Error("Could not decode a preview frame.".into())
                    } else {
                        PreviewEvent::End
                    };
                    loop {
                        match tx.try_send(event) {
                            Ok(()) => break,
                            Err(std::sync::mpsc::TrySendError::Full(e))
                                if !stop.load(Ordering::Acquire) =>
                            {
                                event = e;
                                std::thread::sleep(std::time::Duration::from_millis(10));
                            }
                            _ => return,
                        }
                    }
                    break;
                }
                if playing {
                    let due = std::time::Duration::from_secs_f64(index as f64 / 24.0);
                    while clock.elapsed() < due && !stop.load(Ordering::Acquire) {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                }
                let mut event = PreviewEvent::Frame {
                    seconds: seconds + index as f64 / 24.0,
                    width,
                    height,
                    bgra: raw,
                };
                loop {
                    match tx.try_send(event) {
                        Ok(()) => break,
                        Err(std::sync::mpsc::TrySendError::Full(e)) => {
                            if stop.load(Ordering::Acquire) {
                                return;
                            }
                            event = e;
                            std::thread::sleep(std::time::Duration::from_millis(10));
                        }
                        Err(_) => return,
                    }
                }
                index += 1;
                if !playing {
                    let _ = tx.send(PreviewEvent::End);
                    break;
                }
            }
        });
        Ok(Self {
            cancel,
            children,
            events,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn media(audio: bool) -> Media {
        Media {
            duration: 2.0,
            fps: 30.0,
            width: 160,
            height: 90,
            pixel_format: Some("yuv420p".into()),
            audio,
            audio_streams: usize::from(audio),
            av_start_delta: audio.then_some(0.0),
        }
    }

    #[test]
    fn software_fallback_rejects_lossy_format_conversion() {
        let mut m = media(false);
        assert!(validate_software_input(&m).is_ok());
        m.pixel_format = Some("nv12".into());
        assert!(validate_software_input(&m).is_ok());
        m.pixel_format = Some("yuv420p10le".into());
        assert!(validate_software_input(&m).is_err());
        m.pixel_format = None;
        assert!(validate_software_input(&m).is_err());
        m.pixel_format = Some("yuv420p".into());
        m.width = 159;
        assert!(validate_software_input(&m).is_err());
    }

    #[test]
    fn discord_budget_accounts_for_duration_audio_and_overhead() {
        let silent = discord_plan(60.0, 0).unwrap();
        let audio = discord_plan(60.0, 2).unwrap();
        assert_eq!(silent.video_bps - audio.video_bps, 192_000);
        assert!(audio.estimated_bytes < DISCORD_LIMIT);
        assert!(discord_plan(600.0, 1).unwrap().video_bps < audio.video_bps);
        assert!(discord_plan(100_000.0, 1).is_err());
        assert!(discord_plan(f64::NAN, 0).is_err());
        assert_eq!(discord_plan(0.01, 0).unwrap().video_bps, MAX_VIDEO_BPS);
    }

    #[test]
    fn discord_exports_disposable_audio_and_silent_sources() {
        let dir = folder();
        for (index, _size, fps, audio) in [(0, "320x180", 24, false), (1, "640x360", 60, true)] {
            let source = dir.join(format!("source-{index}.mp4"));
            let fixture = if audio {
                include_bytes!("../tests/fixtures/audio.mp4").as_slice()
            } else {
                include_bytes!("../tests/fixtures/silent.mp4").as_slice()
            };
            fs::write(&source, fixture).unwrap();
            let original = fs::read(&source).unwrap();
            let media = probe(&source).unwrap();
            let dest = dir.join(format!("discord-{index}.mp4"));
            let selection = Selection {
                start: 3,
                end: (fps * 3) as u64,
            };
            let (_, metrics) = export_measured_inner(
                &source,
                &dest,
                ExportMode::Duplicate,
                &media,
                selection,
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicU64::new(0)),
                ExportPreset::Discord,
                true,
            )
            .unwrap();
            assert_eq!(metrics.encoder, "h264_mf");
            let output = probe(&dest).unwrap();
            assert!(metrics.output_bytes < DISCORD_LIMIT);
            assert_eq!(metrics.output_bytes, fs::metadata(&dest).unwrap().len());
            assert_eq!(output.audio, audio);
            assert_eq!((output.width, output.height), (media.width, media.height));
            assert!((output.fps - media.fps).abs() < 0.1);
            assert!((output.duration - (3.0 - 3.0 / fps as f64)).abs() < 0.15);
            if audio {
                assert!(output.av_start_delta.unwrap_or(0.0).abs() < 0.15);
            }
            let decoded = command("ffmpeg.exe")
                .unwrap()
                .args(["-v", "error", "-i"])
                .arg(&dest)
                .args(["-c:v", "rawvideo", "-c:a", "pcm_s16le", "-f", "null", "NUL"])
                .output()
                .unwrap();
            assert!(
                decoded.status.success(),
                "{}",
                String::from_utf8_lossy(&decoded.stderr)
            );
            assert_eq!(fs::read(&source).unwrap(), original);
        }
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn software_encoder_failure_preserves_original_and_cleans_temporary_files() {
        let dir = folder();
        let source = dir.join("source.mp4");
        fs::write(&source, b"invalid disposable media").unwrap();
        let result = export_measured_inner(
            &source,
            &source,
            ExportMode::Overwrite,
            &media(false),
            Selection { start: 1, end: 20 },
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicU64::new(0)),
            ExportPreset::Normal,
            true,
        );
        assert!(result.is_err());
        assert_eq!(fs::read(&source).unwrap(), b"invalid disposable media");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn software_normal_trim_preserves_audio_and_source() {
        let dir = folder();
        let source = dir.join("source.mp4");
        let dest = dir.join("trimmed.mp4");
        let original = include_bytes!("../tests/fixtures/audio.mp4");
        fs::write(&source, original).unwrap();
        let media = probe(&source).unwrap();
        let selection = Selection { start: 7, end: 67 };
        let (_, metrics) = export_measured_inner(
            &source,
            &dest,
            ExportMode::Duplicate,
            &media,
            selection,
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicU64::new(0)),
            ExportPreset::Normal,
            true,
        )
        .unwrap();
        assert_eq!(metrics.encoder, "h264_mf");
        let output = probe(&dest).unwrap();
        assert!(output.audio);
        assert_eq!((output.width, output.height), (media.width, media.height));
        assert!((output.duration - 1.0).abs() < 0.1);
        assert!(output.av_start_delta.unwrap().abs() < 0.1);
        assert_eq!(fs::read(&source).unwrap().as_slice(), original);
        fs::remove_dir_all(dir).unwrap();
    }
    fn folder() -> PathBuf {
        let n = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("clippings-trim-test-{}-{n}", std::process::id()));
        fs::create_dir(&path).unwrap();
        path
    }
    fn run_export(
        source: &Path,
        destination: &Path,
        mode: ExportMode,
        media: &Media,
        selection: Selection,
        cancelled: bool,
    ) -> Result<PathBuf, String> {
        export(
            source,
            destination,
            mode,
            media,
            selection,
            Arc::new(AtomicBool::new(cancelled)),
            Arc::new(AtomicU64::new(0)),
        )
    }
    #[test]
    fn ranges_validate_short_full_and_inverted_selections() {
        let m = media(false);
        assert_eq!(Selection::full(&m), Selection { start: 0, end: 60 });
        assert!(Selection { start: 7, end: 8 }.validate(&m).is_ok());
        assert!(Selection { start: 8, end: 7 }.validate(&m).is_err());
        assert!(Selection { start: 8, end: 8 }.validate(&m).is_err());
        assert!(Selection { start: 0, end: 61 }.validate(&m).is_err());
        let short = Media {
            duration: 0.01,
            ..m
        };
        assert_eq!(Selection::full(&short).end, 1);
        assert_eq!(Selection::full(&short).seconds(&short), (0.0, 0.01));
    }
    #[test]
    fn probe_and_validation_check_audio_and_sync() {
        let json = serde_json::json!({"streams":[
             {"codec_type":"video","width":160,"height":90,"duration":"2.0","avg_frame_rate":"30/1","start_time":"0"},
             {"codec_type":"audio","start_time":"0.02"}]});
        let source = parse_probe(&json).unwrap();
        assert!(source.audio);
        assert!(validate_output(&source, &source, 2.0).is_ok());
        assert!(validate_output(&media(false), &source, 2.0).is_err());
        let bad_sync = Media {
            av_start_delta: Some(0.5),
            ..source.clone()
        };
        assert!(validate_output(&bad_sync, &source, 2.0).is_err());
        assert!(validate_output(&source, &source, 1.0).is_err());
        assert!(parse_probe(&serde_json::json!({"streams":[]})).is_err());
    }
    #[test]
    fn destination_lock_and_failed_publication_leave_files_intact() {
        let dir = folder();
        let source = dir.join("source.mp4");
        let temp = dir.join("temporary.partial");
        fs::write(&source, b"original").unwrap();
        fs::write(&temp, b"new").unwrap();
        let lock = Destination::acquire(&source).unwrap();
        assert!(Destination::acquire(&source).is_err());
        drop(lock);
        assert!(Destination::acquire(&source).is_ok());
        assert!(publish(&temp, &source, ExportMode::Duplicate).is_err());
        assert_eq!(fs::read(&source).unwrap(), b"original");
        assert!(
            publish(
                &temp,
                &dir.join("missing").join("source.mp4"),
                ExportMode::Overwrite
            )
            .is_err()
        );
        assert_eq!(fs::read(&source).unwrap(), b"original");
        {
            let t = Temporary::create(&dir, "partial").unwrap();
            assert!(t.0.exists());
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn failed_transcode_and_locked_replacement_preserve_original() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = folder();
        let source = dir.join("invalid.mp4");
        fs::write(&source, b"original bytes").unwrap();
        assert!(probe(&source).is_err());
        let m = media(false);
        assert!(
            run_export(
                &source,
                &dir.join("new.mp4"),
                ExportMode::Duplicate,
                &m,
                Selection { start: 1, end: 20 },
                false
            )
            .is_err()
        );
        assert!(!dir.join("new.mp4").exists());
        let replacement = dir.join("replacement.partial");
        fs::write(&replacement, b"replacement").unwrap();
        let lock = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&source)
            .unwrap();
        assert!(publish(&replacement, &source, ExportMode::Overwrite).is_err());
        drop(lock);
        assert_eq!(fs::read(&source).unwrap(), b"original bytes");
        assert!(fs::read_dir(&dir).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".clippings-trim-")
        }));
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn ffmpeg_non_keyframe_duplicate_overwrite_and_cancel() {
        let dir = folder();
        let source = dir.join("source.mp4");
        fs::write(&source, include_bytes!("../tests/fixtures/short.mp4")).unwrap();
        let original = fs::read(&source).unwrap();
        let m = probe(&source).unwrap();
        {
            let preview = Preview::start(&source, 0.25, false, &m).unwrap();
            match preview
                .events
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap()
            {
                PreviewEvent::Frame {
                    width,
                    height,
                    bgra,
                    ..
                } => {
                    assert_eq!((width, height), (480, 270));
                    assert_eq!(bgra.len(), 480 * 270 * 4);
                }
                _ => panic!("Expected a decoded preview frame"),
            }
        }
        {
            let preview = Preview::start(&source, 0.0, true, &m).unwrap();
            for _ in 0..2 {
                assert!(matches!(
                    preview
                        .events
                        .recv_timeout(std::time::Duration::from_secs(10))
                        .unwrap(),
                    PreviewEvent::Frame { .. }
                ));
            }
        }
        let dest = dir.join("trimmed.mp4");
        let selection = Selection { start: 7, end: 37 };
        run_export(&source, &dest, ExportMode::Duplicate, &m, selection, false).unwrap();
        let trimmed = probe(&dest).unwrap();
        assert!((trimmed.duration - 1.0).abs() < 0.15);
        assert!(!trimmed.audio);
        assert_eq!(fs::read(&source).unwrap(), original);
        assert!(run_export(&source, &dest, ExportMode::Duplicate, &m, selection, false).is_err());
        let copy = dir.join("full.mp4");
        run_export(
            &source,
            &copy,
            ExportMode::Duplicate,
            &m,
            Selection::full(&m),
            false,
        )
        .unwrap();
        assert_eq!(fs::read(&copy).unwrap(), original);
        let rename_source = dir.join("rename-source.mp4");
        fs::copy(&source, &rename_source).unwrap();
        let renamed = dir.join("renamed.mp4");
        assert!(
            run_export(
                &rename_source,
                &dest,
                ExportMode::Overwrite,
                &m,
                selection,
                false
            )
            .is_err()
        );
        assert!(
            run_export(
                &rename_source,
                &renamed,
                ExportMode::Overwrite,
                &m,
                selection,
                true
            )
            .is_err()
        );
        assert_eq!(fs::read(&rename_source).unwrap(), original);
        run_export(
            &rename_source,
            &renamed,
            ExportMode::Overwrite,
            &m,
            selection,
            false,
        )
        .unwrap();
        assert!(!rename_source.exists());
        assert!((probe(&renamed).unwrap().duration - 1.0).abs() < 0.15);
        assert_eq!(fs::read(&source).unwrap(), original);
        // Exercise consecutive non-keyframe exports and preview seeks using only
        // this test's disposable media.
        for (index, start) in [1, 11, 23, 37].into_iter().enumerate() {
            let preview = Preview::start(&source, start as f64 / m.fps, false, &m).unwrap();
            assert!(matches!(
                preview
                    .events
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .unwrap(),
                PreviewEvent::Frame { .. }
            ));
            drop(preview);
            let output = dir.join(format!("repeat-{index}.mp4"));
            let range = Selection {
                start,
                end: start + 8,
            };
            run_export(&source, &output, ExportMode::Duplicate, &m, range, false).unwrap();
            let result = probe(&output).unwrap();
            assert!((result.duration - 8.0 / m.fps).abs() < 0.15);
            assert_eq!(fs::read(&source).unwrap(), original);
        }
        assert!(run_export(&source, &source, ExportMode::Overwrite, &m, selection, true).is_err());
        assert_eq!(fs::read(&source).unwrap(), original);
        run_export(
            &source,
            &source,
            ExportMode::Overwrite,
            &m,
            selection,
            false,
        )
        .unwrap();
        assert!((probe(&source).unwrap().duration - 1.0).abs() < 0.15);
        assert!(probe(&dir.join("missing.mp4")).is_err());
        assert!(fs::read_dir(&dir).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".clippings-trim-")
        }));
        fs::remove_dir_all(dir).unwrap();
    }
}
