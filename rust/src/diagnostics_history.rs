use crate::paths::PathPolicy;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_FILE_BYTES: u64 = 512 * 1024;
const MAX_ENTRIES: usize = 250;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Warning,
    Error,
    Recovery,
}

impl Severity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Info => "Info",
            Self::Warning => "Warning",
            Self::Error => "Error",
            Self::Recovery => "Recovery",
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub timestamp_ms: u128,
    pub severity: Severity,
    pub description: String,
}

fn file_path(paths: &PathPolicy) -> PathBuf {
    paths.diagnostics_directory().join("app-events.jsonl")
}

pub fn record(
    paths: &PathPolicy,
    severity: Severity,
    description: impl Into<String>,
) -> Result<Entry, String> {
    let directory = paths.diagnostics_directory();
    fs::create_dir_all(&directory)
        .map_err(|error| format!("Could not create diagnostics folder: {error}"))?;
    let path = file_path(paths);
    let mut description = description.into();
    if description.len() > 4_096 {
        let mut boundary = 4_096;
        while !description.is_char_boundary(boundary) {
            boundary -= 1;
        }
        description.truncate(boundary);
    }
    let entry = Entry {
        timestamp_ms: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
        severity,
        description,
    };
    let mut encoded = serde_json::to_vec(&entry)
        .map_err(|error| format!("Could not encode diagnostics history: {error}"))?;
    encoded.push(b'\n');
    let length = fs::metadata(&path)
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    if length.saturating_add(encoded.len() as u64) > MAX_FILE_BYTES {
        OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&path)
            .map_err(|error| format!("Could not bound diagnostics history: {error}"))?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| format!("Could not write diagnostics history: {error}"))?;
    file.write_all(&encoded)
        .map_err(|error| format!("Could not finish diagnostics history: {error}"))?;
    Ok(entry)
}

pub fn read(paths: &PathPolicy) -> Result<Vec<Entry>, String> {
    let path = file_path(paths);
    let Ok(file) = File::open(path) else {
        return Ok(Vec::new());
    };
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Could not read diagnostics history: {error}"))?;
    let mut entries = bytes
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<Entry>(line).ok())
        .collect::<Vec<_>>();
    if entries.len() > MAX_ENTRIES {
        entries.drain(..entries.len() - MAX_ENTRIES);
    }
    entries.reverse();
    Ok(entries)
}

pub fn clear(paths: &PathPolicy) -> Result<(), String> {
    match fs::remove_file(file_path(paths)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("Could not clear diagnostics history: {error}")),
    }
}

pub fn open_folder(paths: &PathPolicy) -> Result<(), String> {
    let directory = paths.diagnostics_directory();
    fs::create_dir_all(&directory)
        .map_err(|error| format!("Could not open diagnostics folder: {error}"))?;
    Command::new("explorer.exe")
        .arg(directory)
        .creation_flags(0x0800_0000 | 0x0000_4000)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("Could not open diagnostics folder: {error}"))
}

pub fn format_timestamp(timestamp_ms: u128) -> String {
    let seconds = (timestamp_ms / 1000).min(u64::MAX as u128) as u64;
    let days = (seconds / 86_400) as i64;
    let day_seconds = seconds % 86_400;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_prime + 2) / 5 + 1) as u32;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        day_seconds / 3600,
        day_seconds / 60 % 60,
        day_seconds % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn paths() -> (PathBuf, PathPolicy) {
        let root = std::env::temp_dir().join(format!(
            "clippings-events-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let policy = PathPolicy::new(Some(&root)).unwrap();
        (root, policy)
    }

    #[test]
    fn history_round_trips_in_order_and_clear_only_removes_event_log() {
        let (root, paths) = paths();
        record(&paths, Severity::Info, "capture initialized").unwrap();
        record(&paths, Severity::Error, "export failed").unwrap();
        fs::write(paths.diagnostics_directory().join("session.jsonl"), b"keep").unwrap();
        let entries = read(&paths).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].description, "export failed");
        assert_eq!(entries[0].severity, Severity::Error);
        assert!(format_timestamp(entries[0].timestamp_ms).contains(':'));
        clear(&paths).unwrap();
        assert!(read(&paths).unwrap().is_empty());
        assert!(paths.diagnostics_directory().join("session.jsonl").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn history_reader_is_bounded_to_recent_entries() {
        let (root, paths) = paths();
        for index in 0..(MAX_ENTRIES + 20) {
            record(&paths, Severity::Info, format!("event {index}")).unwrap();
        }
        let entries = read(&paths).unwrap();
        assert_eq!(entries.len(), MAX_ENTRIES);
        assert_eq!(
            entries.first().unwrap().description,
            format!("event {}", MAX_ENTRIES + 19)
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn history_file_size_is_capped_and_long_descriptions_are_truncated() {
        let (root, paths) = paths();
        for _ in 0..160 {
            record(&paths, Severity::Warning, "x".repeat(4_500)).unwrap();
        }
        let path = file_path(&paths);
        assert!(fs::metadata(&path).unwrap().len() <= MAX_FILE_BYTES);
        assert!(
            read(&paths)
                .unwrap()
                .iter()
                .all(|entry| entry.description.len() <= 4_096)
        );
        fs::remove_dir_all(root).unwrap();
    }
}
