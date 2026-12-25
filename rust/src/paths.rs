use serde::Deserialize;
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::core::PCWSTR;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathPolicy {
    clip_directory: PathBuf,
    portable_mode: bool,
}

impl PathPolicy {
    pub fn new(configured_clip_directory: Option<&Path>) -> Result<Self, String> {
        Self::for_mode(configured_clip_directory, Self::portable_mode_enabled())
    }

    pub fn for_mode(
        configured_clip_directory: Option<&Path>,
        portable_mode: bool,
    ) -> Result<Self, String> {
        let clip_directory = match configured_clip_directory {
            Some(path) if path.is_absolute() => path.to_path_buf(),
            Some(_) => return Err("Clip folder must be an absolute Windows path.".into()),
            None if portable_mode => Self::portable_data_directory()?.join("Clips"),
            None => default_clip_directory()?,
        };
        Ok(Self {
            clip_directory,
            portable_mode,
        })
    }

    pub fn clip_directory(&self) -> &Path {
        &self.clip_directory
    }

    pub fn pins_metadata(&self) -> PathBuf {
        self.clip_directory.join(".clippings-pins.json")
    }

    pub fn diagnostics_directory(&self) -> PathBuf {
        self.clip_directory.join("diagnostics")
    }

    pub fn settings_path() -> Result<PathBuf, String> {
        Self::settings_path_for_mode(Self::portable_mode_enabled())
    }

    pub fn settings_path_for_mode(portable_mode: bool) -> Result<PathBuf, String> {
        if portable_mode {
            return Ok(Self::portable_data_directory()?.join("settings.json"));
        }
        let root = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .or_else(|| std::env::current_exe().ok()?.parent().map(PathBuf::from))
            .ok_or_else(|| "could not locate the application settings directory".to_string())?;
        Ok(root.join("clippings").join("settings.json"))
    }

    pub fn portable_mode_enabled() -> bool {
        Self::executable_directory()
            .map(|directory| directory.join("portable.mode").exists())
            .unwrap_or(false)
    }

    pub fn set_portable_mode(enabled: bool) -> Result<(), String> {
        let directory = Self::executable_directory()?;
        let marker = directory.join("portable.mode");
        if enabled {
            let data = directory.join("data");
            fs::create_dir_all(&data).map_err(|error| {
                format!(
                    "Could not create portable data folder {}: {error}",
                    data.display()
                )
            })?;
            let probe = data.join(format!(".write-check-{}", std::process::id()));
            fs::write(&probe, b"clippings").map_err(|error| {
                format!("Portable mode needs a writable application folder: {error}")
            })?;
            let _ = fs::remove_file(probe);
            fs::write(marker, b"portable\n")
                .map_err(|error| format!("Could not enable portable mode: {error}"))?;
        } else if marker.exists() {
            fs::remove_file(marker)
                .map_err(|error| format!("Could not disable portable mode: {error}"))?;
        }
        Ok(())
    }

    pub fn portable_data_directory() -> Result<PathBuf, String> {
        Ok(Self::executable_directory()?.join("data"))
    }

    fn executable_directory() -> Result<PathBuf, String> {
        std::env::current_exe()
            .map_err(|error| format!("Could not locate application folder: {error}"))?
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| "Could not locate application folder".into())
    }

    pub fn load_saved() -> Result<Self, String> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct SavedPath {
            clip_directory: Option<PathBuf>,
        }
        let configured = Self::settings_path()
            .ok()
            .and_then(|path| fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice::<SavedPath>(&bytes).ok())
            .and_then(|saved| saved.clip_directory);
        Self::for_mode(configured.as_deref(), Self::portable_mode_enabled())
    }

    pub fn assets_directory() -> Result<PathBuf, String> {
        std::env::current_exe()
            .map_err(|error| format!("Could not locate application assets: {error}"))?
            .parent()
            .map(|directory| directory.join("assets"))
            .ok_or_else(|| "Could not locate the application directory".into())
    }

    pub fn ensure_clip_directory(&self) -> Result<(), String> {
        fs::create_dir_all(&self.clip_directory).map_err(|error| {
            format!(
                "Could not create clip folder {}: {error}",
                self.clip_directory.display()
            )
        })?;
        let metadata = fs::metadata(&self.clip_directory)
            .map_err(|error| format!("Clip folder is unavailable: {error}"))?;
        if !metadata.is_dir() {
            return Err("The selected clip path is not a directory.".into());
        }
        self.available_free_bytes().map(|_| ())
    }

    pub fn available_free_bytes(&self) -> Result<u64, String> {
        volume_space(&self.clip_directory).map(|space| space.available)
    }

    pub fn volume_space(&self) -> Result<VolumeSpace, String> {
        volume_space(&self.clip_directory)
    }
}

pub fn default_clip_directory() -> Result<PathBuf, String> {
    let profile = std::env::var_os("USERPROFILE").ok_or("Windows user profile is unavailable")?;
    Ok(PathBuf::from(profile).join("Videos").join("clippings"))
}

#[derive(Clone, Copy, Debug)]
pub struct VolumeSpace {
    pub available: u64,
    pub total: u64,
}

pub fn volume_space(path: &Path) -> Result<VolumeSpace, String> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut available = 0u64;
    let mut total = 0u64;
    unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(wide.as_ptr()),
            Some(&mut available),
            Some(&mut total),
            None,
        )
    }
    .map_err(|error| {
        format!(
            "Could not check destination volume for {}: {error}",
            path.display()
        )
    })?;
    Ok(VolumeSpace { available, total })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir() -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "clippings-path-policy-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&directory).unwrap();
        directory
    }

    #[test]
    fn configured_and_default_path_resolution_are_centralized() {
        let custom = temp_dir().join("my clips");
        let policy = PathPolicy::new(Some(&custom)).unwrap();
        assert_eq!(policy.clip_directory(), custom);
        assert_eq!(policy.pins_metadata(), custom.join(".clippings-pins.json"));
        assert_eq!(policy.diagnostics_directory(), custom.join("diagnostics"));
        assert!(PathPolicy::new(Some(Path::new("relative\\clips"))).is_err());
        let default = PathPolicy::for_mode(None, false).unwrap();
        assert!(
            default
                .clip_directory()
                .ends_with(Path::new("Videos\\clippings"))
        );
        fs::remove_dir_all(custom.parent().unwrap()).unwrap();
    }

    #[test]
    fn directory_change_creates_only_the_selected_folder_and_reports_space() {
        let root = temp_dir();
        let selected = root.join("new collection");
        let policy = PathPolicy::new(Some(&selected)).unwrap();
        policy.ensure_clip_directory().unwrap();
        assert!(selected.is_dir());
        assert!(policy.available_free_bytes().unwrap() > 0);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn inaccessible_or_non_directory_paths_fail_without_redirecting() {
        let root = temp_dir();
        let blocking_file = root.join("not-a-folder");
        fs::write(&blocking_file, b"keep").unwrap();
        let impossible = blocking_file.join("clips");
        let policy = PathPolicy::new(Some(&impossible)).unwrap();
        assert!(policy.ensure_clip_directory().is_err());
        assert!(blocking_file.is_file());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn portable_paths_are_isolated_beside_the_executable() {
        let executable_directory = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let portable = PathPolicy::for_mode(None, true).unwrap();
        assert_eq!(
            portable.clip_directory(),
            executable_directory.join("data").join("Clips")
        );
        assert_eq!(
            PathPolicy::settings_path_for_mode(true).unwrap(),
            executable_directory.join("data").join("settings.json")
        );
        assert_ne!(
            PathPolicy::settings_path_for_mode(false).unwrap(),
            PathPolicy::settings_path_for_mode(true).unwrap()
        );
    }
}
