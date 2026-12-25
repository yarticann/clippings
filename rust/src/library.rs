use crate::paths::PathPolicy;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;
use windows::Win32::Storage::FileSystem::{
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
use windows::core::PCWSTR;

const MAX_LIBRARY_CLIPS: usize = 2_000;
static PIN_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static PIN_WRITE_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[derive(Clone, Debug)]
pub struct Clip {
    pub path: PathBuf,
    pub title: String,
    pub created: Option<SystemTime>,
    pub bytes: u64,
    pub duration_seconds: Option<f64>,
    pub resolution: Option<(u32, u32)>,
    pub frame_rate: Option<f64>,
    pub nominal_frame_rate: Option<f64>,
    pub metadata_loaded: bool,
    pub pinned: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ScanReport {
    pub clips: Vec<Clip>,
    pub missing_pins: Vec<PathBuf>,
    pub errors: usize,
    pub limited: bool,
    pub pin_warning: Option<String>,
    pub directory_warning: Option<String>,
    pub available_free_bytes: Option<u64>,
    pub volume_total_bytes: Option<u64>,
    pub clip_bytes: Option<u64>,
    pub clip_count: Option<usize>,
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct PinMetadata {
    version: u32,
    pinned_paths: Vec<PathBuf>,
}

impl Default for PinMetadata {
    fn default() -> Self {
        Self {
            version: 1,
            pinned_paths: Vec::new(),
        }
    }
}

fn normalized(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn load_pins(paths: &PathPolicy) -> (HashSet<PathBuf>, Option<String>) {
    let path = paths.pins_metadata();
    match fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice::<PinMetadata>(&bytes) {
            Ok(metadata) if metadata.version == 1 => (
                metadata.pinned_paths.iter().map(|path| normalized(path)).collect(),
                None,
            ),
            Ok(_) => (HashSet::new(), Some("Pin metadata version is not supported; clips are safe and pins can be recreated.".into())),
            Err(error) => (HashSet::new(), Some(format!("Pin metadata could not be read ({error}); clips are safe and pins can be recreated."))),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => (HashSet::new(), None),
        Err(error) => (HashSet::new(), Some(format!("Pin metadata is unavailable ({error}); clips are still available."))),
    }
}

fn save_pins(paths: &PathPolicy, pins: &HashSet<PathBuf>) -> Result<(), String> {
    paths.ensure_clip_directory()?;
    let destination = paths.pins_metadata();
    let pin_file = destination
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let sequence = PIN_WRITE_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let pending = destination.with_file_name(format!(
        "{pin_file}.{}-{sequence}.pending",
        std::process::id()
    ));
    let metadata = PinMetadata {
        version: 1,
        pinned_paths: pins.iter().cloned().collect(),
    };
    let bytes = serde_json::to_vec_pretty(&metadata).map_err(|error| error.to_string())?;
    let mut file = File::create(&pending)
        .map_err(|error| format!("Could not create pin metadata: {error}"))?;
    file.write_all(&bytes)
        .map_err(|error| format!("Could not write pin metadata: {error}"))?;
    file.sync_all()
        .map_err(|error| format!("Could not flush pin metadata: {error}"))?;
    let source: Vec<u16> = pending.as_os_str().encode_wide().chain(Some(0)).collect();
    let target: Vec<u16> = destination
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    unsafe {
        MoveFileExW(
            PCWSTR(source.as_ptr()),
            PCWSTR(target.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|error| format!("Could not install pin metadata: {error}"))
}

pub fn toggle_pin(paths: &PathPolicy, clip: &Path) -> Result<bool, String> {
    let _guard = PIN_LOCK
        .lock()
        .map_err(|_| "Pin metadata lock is unavailable".to_string())?;
    let (mut pins, _) = load_pins(paths);
    let path = normalized(clip);
    let pinned = if pins.remove(&path) {
        false
    } else {
        pins.insert(path);
        true
    };
    save_pins(paths, &pins)?;
    Ok(pinned)
}

pub fn unpin_path(paths: &PathPolicy, clip: &Path) -> Result<(), String> {
    let _guard = PIN_LOCK
        .lock()
        .map_err(|_| "Pin metadata lock is unavailable".to_string())?;
    let (mut pins, _) = load_pins(paths);
    pins.remove(&normalized(clip));
    save_pins(paths, &pins)
}

pub fn update_pin_path(paths: &PathPolicy, old: &Path, new: &Path) -> Result<(), String> {
    let _guard = PIN_LOCK
        .lock()
        .map_err(|_| "Pin metadata lock is unavailable".to_string())?;
    let (mut pins, _) = load_pins(paths);
    if pins.remove(&normalized(old)) {
        pins.insert(normalized(new));
        save_pins(paths, &pins)?;
    }
    Ok(())
}

fn rate(value: &serde_json::Value) -> Option<f64> {
    let value = value.as_str()?;
    let (numerator, denominator) = value.split_once('/')?;
    let numerator = numerator.parse::<f64>().ok()?;
    let denominator = denominator.parse::<f64>().ok()?;
    let rate = numerator / denominator;
    (denominator > 0.0 && rate.is_finite() && rate > 0.0).then_some(rate)
}

type ProbeResult = (Option<f64>, Option<(u32, u32)>, Option<f64>, Option<f64>);

fn probe(path: &Path) -> ProbeResult {
    let executable = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|parent| parent.join("ffprobe.exe")));
    let Some(executable) = executable.filter(|path| path.exists()) else {
        return (None, None, None, None);
    };
    let Ok(output) = Command::new(executable)
        .args([
            "-v",
            "error",
            "-threads",
            "1",
            "-probesize",
            "2000000",
            "-analyzeduration",
            "2000000",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,avg_frame_rate,r_frame_rate:format=duration",
            "-of",
            "json",
        ])
        .arg(path)
        .creation_flags(0x0800_0000 | 0x0000_4000)
        .output()
    else {
        return (None, None, None, None);
    };
    if !output.status.success() {
        return (None, None, None, None);
    }
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
        return (None, None, None, None);
    };
    let stream = json
        .get("streams")
        .and_then(|streams| streams.as_array())
        .and_then(|streams| streams.first());
    let resolution = stream.and_then(|stream| {
        Some((
            stream.get("width")?.as_u64()? as u32,
            stream.get("height")?.as_u64()? as u32,
        ))
    });
    let frame_rate = stream.and_then(|stream| rate(stream.get("avg_frame_rate")?));
    let nominal_frame_rate = stream.and_then(|stream| rate(stream.get("r_frame_rate")?));
    let duration = json
        .get("format")
        .and_then(|format| format.get("duration"))
        .and_then(|value| value.as_str())
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value >= 0.0);
    (duration, resolution, frame_rate, nominal_frame_rate)
}

struct ClipFiles {
    files: Vec<(PathBuf, fs::Metadata)>,
    bytes: Option<u64>,
    count: Option<usize>,
    errors: usize,
    limited: bool,
}

// Bound traversal and avoid following junctions or links outside the library.
fn collect_clip_files(root: &Path) -> ClipFiles {
    const MAX_ENTRIES: usize = 100_000;
    const MAX_DEPTH: usize = 32;
    let mut result = ClipFiles {
        files: Vec::new(),
        bytes: Some(0),
        count: Some(0),
        errors: 0,
        limited: false,
    };
    let mut directories = vec![(root.to_path_buf(), 0)];
    let mut visited = 0usize;
    while let Some((directory, depth)) = directories.pop() {
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(_) => {
                result.errors += 1;
                continue;
            }
        };
        for entry in entries {
            visited += 1;
            if visited > MAX_ENTRIES {
                result.limited = true;
                result.errors += 1;
                result.bytes = None;
                result.count = None;
                return result;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => {
                    result.errors += 1;
                    continue;
                }
            };
            let path = entry.path();
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(_) => {
                    result.errors += 1;
                    continue;
                }
            };
            if metadata.file_attributes() & 0x400 != 0 {
                continue;
            }
            if metadata.is_dir() {
                if entry
                    .file_name()
                    .to_string_lossy()
                    .eq_ignore_ascii_case("diagnostics")
                {
                    continue;
                }
                if depth >= MAX_DEPTH {
                    result.errors += 1;
                    continue;
                }
                directories.push((path, depth + 1));
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if !metadata.is_file()
                || !name.ends_with(".mp4")
                || name.starts_with('~')
                || [".tmp.mp4", ".partial.mp4", ".pending.mp4"]
                    .iter()
                    .any(|suffix| name.ends_with(suffix))
            {
                continue;
            }
            result.bytes = result
                .bytes
                .and_then(|bytes| bytes.checked_add(metadata.len()));
            result.count = result.count.map(|count| count + 1);
            if result.files.len() < MAX_LIBRARY_CLIPS {
                result.files.push((path, metadata));
            } else {
                result.limited = true;
            }
        }
    }
    if result.errors > 0 || result.bytes.is_none() {
        result.bytes = None;
        result.count = None;
    }
    result
}

pub fn scan(paths: &PathPolicy) -> ScanReport {
    let directory = paths.clip_directory();
    let (pins, pin_warning) = load_pins(paths);
    let space = paths.volume_space();
    let mut report = ScanReport {
        pin_warning,
        available_free_bytes: space.as_ref().ok().map(|s| s.available),
        volume_total_bytes: space.as_ref().ok().map(|s| s.total),
        ..ScanReport::default()
    };
    if let Err(error) = space {
        report.directory_warning = Some(error);
    }
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            report.directory_warning = Some(format!(
                "Clip folder is unavailable: {}",
                directory.display()
            ));
            return report;
        }
        Err(error) => {
            report.directory_warning = Some(format!("Clip folder could not be read: {error}"));
            return report;
        }
    };
    drop(entries);
    let collected = collect_clip_files(directory);
    report.clip_bytes = collected.bytes;
    report.clip_count = collected.count;
    report.errors = collected.errors;
    report.limited = collected.limited;
    let mut found = HashSet::new();
    for (path, metadata) in collected.files {
        let identity = normalized(&path);
        let pinned = pins.contains(&identity);
        if pinned {
            found.insert(identity);
        }
        let title = path
            .file_stem()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Untitled clip".into());
        let created = metadata.created().or_else(|_| metadata.modified()).ok();
        report.clips.push(Clip {
            path,
            title,
            created,
            bytes: metadata.len(),
            duration_seconds: None,
            resolution: None,
            frame_rate: None,
            nominal_frame_rate: None,
            metadata_loaded: false,
            pinned,
        });
    }
    report.missing_pins = pins
        .difference(&found)
        .filter(|path| !path.is_file())
        .cloned()
        .collect();
    report.clips.sort_by(|left, right| {
        right
            .created
            .cmp(&left.created)
            .then_with(|| right.title.cmp(&left.title))
    });
    report
}

pub fn load_metadata(clip: &mut Clip) {
    let (duration, resolution, fps, nominal) = probe(&clip.path);
    clip.duration_seconds = duration;
    clip.resolution = resolution;
    clip.frame_rate = fps;
    clip.nominal_frame_rate = nominal;
    clip.metadata_loaded = true;
}

pub fn entry(path: &Path, pinned: bool) -> Result<Clip, String> {
    let metadata = fs::metadata(path).map_err(|e| format!("Clip unavailable: {e}"))?;
    if !metadata.is_file() {
        return Err("Clip is not a file.".into());
    }
    Ok(Clip {
        path: path.to_path_buf(),
        title: path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        created: metadata.created().or_else(|_| metadata.modified()).ok(),
        bytes: metadata.len(),
        duration_seconds: None,
        resolution: None,
        frame_rate: None,
        nominal_frame_rate: None,
        metadata_loaded: false,
        pinned,
    })
}

pub fn sort_clips(clips: &mut [Clip]) {
    clips.sort_by(|left, right| {
        right
            .created
            .cmp(&left.created)
            .then_with(|| right.title.cmp(&left.title))
    });
}

/// Replace only the affected entries. Returns the removed and added byte/count deltas.
pub fn update_entries(
    clips: &mut Vec<Clip>,
    old: Option<&Path>,
    entry: Option<Clip>,
) -> (u64, u64, usize, usize) {
    let new_path = entry.as_ref().map(|c| c.path.clone());
    let mut removed_bytes = 0u64;
    let mut removed_count = 0;
    clips.retain(|clip| {
        let remove = old.is_some_and(|p| clip.path == p)
            || new_path.as_ref().is_some_and(|p| clip.path == *p);
        if remove {
            removed_bytes = removed_bytes.saturating_add(clip.bytes);
            removed_count += 1;
        }
        !remove
    });
    let (added_bytes, added_count) = entry.as_ref().map_or((0, 0), |c| (c.bytes, 1));
    if let Some(entry) = entry {
        let index = clips
            .binary_search_by(|c| {
                entry
                    .created
                    .cmp(&c.created)
                    .then_with(|| entry.title.cmp(&c.title))
            })
            .unwrap_or_else(|i| i);
        clips.insert(index, entry);
    }
    (removed_bytes, added_bytes, removed_count, added_count)
}

pub(crate) fn safe_stem(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    let trimmed = if trimmed.to_ascii_lowercase().ends_with(".mp4") {
        &trimmed[..trimmed.len() - 4]
    } else {
        trimmed
    }
    .trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.ends_with('.')
        || trimmed.ends_with(' ')
        || trimmed
            .chars()
            .any(|character| character.is_control() || "<>:\"/\\|?*".contains(character))
    {
        return Err("Enter a valid Windows filename.".into());
    }
    let stem = trimmed
        .split('.')
        .next()
        .unwrap_or(trimmed)
        .to_ascii_uppercase();
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str())
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit())
    {
        return Err("That filename is reserved by Windows.".into());
    }
    Ok(trimmed.to_string())
}

pub fn rename_clip(source: &Path, new_name: &str) -> Result<PathBuf, String> {
    let stem = safe_stem(new_name)?;
    let target = source.with_file_name(format!("{stem}.mp4"));
    if normalized(source) == normalized(&target) {
        return Ok(source.to_path_buf());
    }
    if target.exists() {
        return Err("A clip with that filename already exists.".into());
    }
    fs::rename(source, &target).map_err(|error| format!("Could not rename clip: {error}"))?;
    Ok(target)
}

pub fn duplicate_clip(source: &Path) -> Result<PathBuf, String> {
    let stem = source
        .file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or("Clip filename is not valid Unicode")?;
    for index in 1..=10_000u32 {
        let suffix = if index == 1 {
            " (copy)".to_string()
        } else {
            format!(" (copy {index})")
        };
        let target = source.with_file_name(format!("{stem}{suffix}.mp4"));
        let mut destination = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("Could not create duplicate: {error}")),
        };
        let result = (|| -> io::Result<()> {
            let mut input = File::open(source)?;
            io::copy(&mut input, &mut destination)?;
            destination.sync_all()
        })();
        if let Err(error) = result {
            let _ = fs::remove_file(&target);
            return Err(format!("Could not duplicate clip: {error}"));
        }
        return Ok(target);
    }
    Err("Could not find an available duplicate filename.".into())
}

pub fn delete_clip(path: &Path) -> Result<(), String> {
    if !path.is_file() {
        return Err("Clip is missing or unavailable.".into());
    }
    fs::remove_file(path).map_err(|error| format!("Could not delete clip: {error}"))
}

pub fn open_clip(path: &Path) -> Result<(), String> {
    Command::new("explorer.exe")
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("Could not open clip: {error}"))
}

fn selection_path(path: &Path) -> Result<PathBuf, String> {
    if !path.is_file()
        || !path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
    {
        return Err("The selected clip is missing or unavailable.".into());
    }
    std::path::absolute(path).map_err(|e| format!("Invalid clip path: {e}"))
}

pub fn open_containing_folder(path: &Path) -> Result<(), String> {
    let path = selection_path(path)?;
    Command::new("explorer.exe")
        .raw_arg("/select,")
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("Could not select clip in Explorer: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_rate_metadata_rejects_invalid_rationals() {
        assert_eq!(rate(&serde_json::json!("60/1")), Some(60.0));
        assert_eq!(rate(&serde_json::json!("1380/37")), Some(1380.0 / 37.0));
        assert_eq!(rate(&serde_json::json!("0/0")), None);
        assert_eq!(rate(&serde_json::json!("0/1")), None);
    }

    fn temporary_directory() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "clippings-library-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn explorer_selection_uses_the_actual_clip_path() {
        let directory = temporary_directory();
        let nested = directory.join("nested clips");
        fs::create_dir(&nested).unwrap();
        let clip = nested.join("copy.mp4");
        fs::write(&clip, b"clip").unwrap();
        assert_eq!(selection_path(&clip).unwrap(), clip);
        assert!(selection_path(&directory.join("missing").join("clip.mp4")).is_err());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn incremental_updates_keep_one_entry_per_current_path() {
        let directory = temporary_directory();
        let original = directory.join("original.mp4");
        let duplicate = directory.join("duplicate.mp4");
        let renamed = directory.join("renamed.mp4");
        fs::write(&original, b"original").unwrap();
        let mut clips = vec![entry(&original, true).unwrap()];
        fs::write(&duplicate, b"copy").unwrap();
        update_entries(&mut clips, None, Some(entry(&duplicate, false).unwrap()));
        fs::rename(&original, &renamed).unwrap();
        update_entries(
            &mut clips,
            Some(&original),
            Some(entry(&renamed, true).unwrap()),
        );
        fs::write(&renamed, b"trim").unwrap();
        update_entries(
            &mut clips,
            Some(&renamed),
            Some(entry(&renamed, true).unwrap()),
        );
        assert_eq!(clips.len(), 2);
        assert!(
            clips
                .iter()
                .any(|c| c.path == renamed && c.pinned && c.bytes == 4)
        );
        assert!(!clips.iter().any(|c| c.path == original));
        fs::remove_file(&duplicate).unwrap();
        update_entries(&mut clips, Some(&duplicate), None);
        assert_eq!(clips.len(), 1);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn large_library_scan_defers_media_metadata_and_updates_one_entry() {
        let directory = temporary_directory();
        let paths = PathPolicy::new(Some(&directory)).unwrap();
        for i in 0..1000 {
            fs::write(directory.join(format!("clip-{i:04}.mp4")), b"test").unwrap();
        }
        let mut report = scan(&paths);
        assert_eq!(report.clips.len(), 1000);
        assert!(report.clips.iter().all(|clip| !clip.metadata_loaded));
        let added = directory.join("new.mp4");
        fs::write(&added, b"new").unwrap();
        for _ in 0..10 {
            update_entries(&mut report.clips, None, Some(entry(&added, false).unwrap()));
        }
        assert_eq!(report.clips.len(), 1001);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn pin_metadata_round_trips_and_missing_paths_are_preserved() {
        let directory = temporary_directory();
        let paths = PathPolicy::new(Some(&directory)).unwrap();
        let clip = directory.join("test.mp4");
        fs::write(&clip, b"not a real mp4").unwrap();
        assert!(toggle_pin(&paths, &clip).unwrap());
        let report = scan(&paths);
        assert_eq!(report.clips.len(), 1);
        assert!(report.clips[0].pinned);
        assert!(report.clips[0].duration_seconds.is_none());
        assert!(!toggle_pin(&paths, &clip).unwrap());
        assert!(!scan(&paths).clips[0].pinned);
        assert!(toggle_pin(&paths, &clip).unwrap());
        let pinned_path = normalized(&clip);
        fs::remove_file(&clip).unwrap();
        let missing = scan(&paths);
        assert!(missing.clips.is_empty());
        assert_eq!(missing.missing_pins, vec![pinned_path]);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn duplicate_rename_collision_and_delete_are_scoped_to_the_clip() {
        let directory = temporary_directory();
        let source = directory.join("source.mp4");
        let unrelated = directory.join("unrelated.txt");
        fs::write(&source, b"fake mp4 content").unwrap();
        fs::write(&unrelated, b"keep").unwrap();
        let first = duplicate_clip(&source).unwrap();
        let second = duplicate_clip(&source).unwrap();
        assert_ne!(first, second);
        let renamed = rename_clip(&first, "renamed clip").unwrap();
        assert!(rename_clip(&source, "renamed clip").is_err());
        delete_clip(&second).unwrap();
        assert!(source.exists());
        assert!(renamed.exists());
        assert_eq!(fs::read(unrelated).unwrap(), b"keep");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn corrupt_pin_metadata_does_not_hide_or_delete_clips() {
        let directory = temporary_directory();
        let paths = PathPolicy::new(Some(&directory)).unwrap();
        fs::write(paths.pins_metadata(), b"invalid json").unwrap();
        fs::write(directory.join("still-here.mp4"), b"data").unwrap();
        let report = scan(&paths);
        assert_eq!(report.clips.len(), 1);
        assert!(report.pin_warning.is_some());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn scan_finds_mp4_files_and_ignores_unrelated_files() {
        let directory = temporary_directory();
        let paths = PathPolicy::new(Some(&directory)).unwrap();
        fs::write(directory.join("saved.MP4"), b"mp4 bytes").unwrap();
        fs::write(directory.join("notes.txt"), b"not a clip").unwrap();
        let report = scan(&paths);
        assert_eq!(report.clips.len(), 1);
        assert_eq!(report.clips[0].title, "saved");
        assert_eq!(report.clips[0].bytes, 9);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn scan_reports_actual_clip_totals_and_destination_space() {
        let directory = temporary_directory();
        let paths = PathPolicy::new(Some(&directory)).unwrap();
        fs::write(directory.join("one.mp4"), b"12345").unwrap();
        fs::write(directory.join("two.mp4"), b"1234567").unwrap();
        let report = scan(&paths);
        assert_eq!(report.clips.len(), 2);
        assert_eq!(report.clips.iter().map(|clip| clip.bytes).sum::<u64>(), 12);
        assert!(report.available_free_bytes.is_some_and(|bytes| bytes > 0));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn clip_totals_include_nested_mp4s_and_exclude_temporary_and_metadata_files() {
        let root = temporary_directory();
        let nested = root.join("nested");
        let diagnostics = root.join("diagnostics");
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir_all(&diagnostics).unwrap();
        fs::write(root.join("a.mp4"), b"123").unwrap();
        fs::write(nested.join("b.MP4"), b"12345").unwrap();
        fs::write(nested.join("a.tmp.mp4"), b"ignore").unwrap();
        fs::write(diagnostics.join("unrelated.mp4"), b"ignore").unwrap();
        fs::write(root.join("pins.json"), b"ignore").unwrap();
        let result = collect_clip_files(&root);
        assert_eq!(result.bytes, Some(8));
        assert_eq!(result.count, Some(2));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_scan_does_not_report_zero_bytes() {
        let root = temporary_directory();
        let result = collect_clip_files(&root.join("missing"));
        assert!(result.errors > 0);
        assert_eq!(result.bytes, None);
        assert_eq!(result.count, None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pins_are_scoped_to_the_selected_library_and_switch_does_not_move_clips() {
        let root = temporary_directory();
        let old_directory = root.join("old");
        let new_directory = root.join("new");
        fs::create_dir_all(&old_directory).unwrap();
        let old_paths = PathPolicy::new(Some(&old_directory)).unwrap();
        let clip = old_directory.join("keep.mp4");
        fs::write(&clip, b"clip").unwrap();
        assert!(toggle_pin(&old_paths, &clip).unwrap());

        let new_paths = PathPolicy::new(Some(&new_directory)).unwrap();
        new_paths.ensure_clip_directory().unwrap();
        assert!(clip.exists());
        assert!(!new_paths.pins_metadata().exists());
        assert!(scan(&new_paths).clips.is_empty());
        assert!(scan(&old_paths).clips[0].pinned);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unavailable_library_path_is_reported_without_redirecting() {
        let root = temporary_directory();
        let blocker = root.join("file");
        fs::write(&blocker, b"unchanged").unwrap();
        let unavailable = blocker.join("clips");
        let paths = PathPolicy::new(Some(&unavailable)).unwrap();
        let report = scan(&paths);
        assert!(report.directory_warning.is_some());
        assert!(report.clips.is_empty());
        assert_eq!(fs::read(blocker).unwrap(), b"unchanged");
        fs::remove_dir_all(root).unwrap();
    }
}
