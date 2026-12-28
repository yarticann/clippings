use crate::paths::PathPolicy;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::Win32::Storage::FileSystem::{
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
use windows::core::PCWSTR;

const MIN_REPLAY_SECONDS: u32 = 30;
const MAX_REPLAY_SECONDS: u32 = 3_600;
const MIN_VIDEO_BITRATE_MBPS: u32 = 1;
const MAX_VIDEO_BITRATE_MBPS: u32 = 150;
pub const MIN_NEW_VIDEO_BITRATE_MBPS: u32 = 10;
pub const MIN_FRAME_RATE: u32 = 15;
pub const MAX_FRAME_RATE: u32 = 144;
pub const COMMON_FRAME_RATES: [u32; 7] = [15, 30, 45, 60, 90, 120, 144];

/// Preserve second-accurate legacy durations when displaying minutes.
pub fn replay_minutes(seconds: u32) -> String {
    let value = format!("{:.6}", f64::from(seconds) / 60.0);
    value.trim_end_matches('0').trim_end_matches('.').to_owned()
}

pub fn recording_input(minutes: &str, fps: &str, mbps: &str) -> Result<(u32, u32, u32), String> {
    let minutes: f64 = minutes
        .trim()
        .parse()
        .map_err(|_| "Enter a duration in minutes.".to_string())?;
    if !minutes.is_finite() || !(0.5..=60.0).contains(&minutes) {
        return Err("Replay duration must be between 0.5 and 60 minutes.".into());
    }
    let fps: u32 = fps
        .trim()
        .parse()
        .map_err(|_| "Enter a whole number of FPS.".to_string())?;
    if !(MIN_FRAME_RATE..=MAX_FRAME_RATE).contains(&fps) {
        return Err("Frame rate must be between 15 and 144 FPS.".into());
    }
    let mbps: u32 = mbps
        .trim()
        .parse()
        .map_err(|_| "Enter a whole number of Mbps.".to_string())?;
    if !(MIN_NEW_VIDEO_BITRATE_MBPS..=MAX_VIDEO_BITRATE_MBPS).contains(&mbps) {
        return Err("Video bitrate must be between 10 and 150 Mbps.".into());
    }
    Ok(((minutes * 60.0).round() as u32, fps, mbps))
}

pub const REPLAY_DURATION_PRESETS: [u32; 8] = [30, 60, 90, 120, 300, 600, 1_800, 3_600];

pub fn duration_label(seconds: u32) -> String {
    let minutes = seconds / 60;
    let remainder = seconds % 60;
    let mut parts = Vec::new();
    if minutes > 0 {
        parts.push(format!(
            "{minutes} minute{}",
            if minutes == 1 { "" } else { "s" }
        ));
    }
    if remainder > 0 || minutes == 0 {
        parts.push(format!(
            "{remainder} second{}",
            if remainder == 1 { "" } else { "s" }
        ));
    }
    parts.join(" ")
}

pub fn next_duration(current: u32, direction: i32) -> u32 {
    if direction < 0 {
        REPLAY_DURATION_PRESETS
            .iter()
            .rev()
            .copied()
            .find(|&v| v < current)
            .unwrap_or(REPLAY_DURATION_PRESETS[0])
    } else {
        REPLAY_DURATION_PRESETS
            .iter()
            .copied()
            .find(|&v| v > current)
            .unwrap_or(REPLAY_DURATION_PRESETS[7])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureResolution {
    Native,
    R1280x720,
    R1920x1080,
    R2560x1440,
    R3840x2160,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NvencPreset {
    Performance,
    Balanced,
    Quality,
}

impl NvencPreset {
    pub const ALL: [Self; 3] = [Self::Performance, Self::Balanced, Self::Quality];
    pub fn ffmpeg_value(self) -> &'static str {
        match self {
            Self::Performance => "p1",
            Self::Balanced => "p4",
            Self::Quality => "p7",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Performance => "Performance · P1",
            Self::Balanced => "Balanced · P4",
            Self::Quality => "Quality · P7",
        }
    }
    pub fn next(self, direction: i32) -> Self {
        let current = Self::ALL
            .iter()
            .position(|value| *value == self)
            .unwrap_or(1) as i32;
        Self::ALL[(current + direction).rem_euclid(Self::ALL.len() as i32) as usize]
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccentColor {
    #[default]
    Violet,
    Blue,
    Rose,
    Mint,
}

impl AccentColor {
    pub const ALL: [Self; 4] = [Self::Violet, Self::Blue, Self::Rose, Self::Mint];
    pub fn label(self) -> &'static str {
        match self {
            Self::Violet => "Violet",
            Self::Blue => "Blue",
            Self::Rose => "Rose",
            Self::Mint => "Mint",
        }
    }
    pub fn rgb(self) -> u32 {
        match self {
            Self::Violet => crate::palette::PURPLE,
            Self::Blue => 0x5b91ee,
            Self::Rose => 0xe36d99,
            Self::Mint => 0x56b99b,
        }
    }
    pub fn next(self) -> Self {
        let index = Self::ALL
            .iter()
            .position(|value| *value == self)
            .unwrap_or(0);
        Self::ALL[(index + 1) % Self::ALL.len()]
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(default)]
pub struct PlaybackDeviceSetting {
    pub device_id: String,
    pub enabled: bool,
    pub volume_percent: u32,
}

impl Default for PlaybackDeviceSetting {
    fn default() -> Self {
        Self {
            // Empty ID means the active Windows default playback endpoint.
            device_id: String::new(),
            enabled: true,
            volume_percent: 100,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(default)]
pub struct AudioSettings {
    pub playback_devices: Vec<PlaybackDeviceSetting>,
    pub microphone_device_id: Option<String>,
    pub fallback_microphone_device_id: Option<String>,
    pub microphone_volume_percent: u32,
    pub fallback_microphone_volume_percent: u32,
    pub monitoring_enabled: bool,
    /// `None` means the active Windows default playback endpoint.
    pub monitor_output_device_id: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyAction {
    SaveReplay,
    ToggleCapture,
    ToggleVisibility,
}

impl HotkeyAction {
    pub const ALL: [Self; 3] = [
        Self::SaveReplay,
        Self::ToggleCapture,
        Self::ToggleVisibility,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::SaveReplay => "Save replay",
            Self::ToggleCapture => "Start / stop capture",
            Self::ToggleVisibility => "Show / hide application",
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct HotkeyBinding {
    pub key: String,
    /// Windows MOD_* bit values: Alt=1, Control=2, Shift=4, Windows=8.
    pub modifiers: u32,
}

impl HotkeyBinding {
    pub fn unbound() -> Self {
        Self {
            key: String::new(),
            modifiers: 0,
        }
    }

    pub fn is_bound(&self) -> bool {
        !self.key.is_empty()
    }

    pub fn display(&self) -> String {
        if !self.is_bound() {
            return String::new();
        }
        let mut parts = Vec::new();
        if self.modifiers & 2 != 0 {
            parts.push("Ctrl");
        }
        if self.modifiers & 1 != 0 {
            parts.push("Alt");
        }
        if self.modifiers & 4 != 0 {
            parts.push("Shift");
        }
        if self.modifiers & 8 != 0 {
            parts.push("Win");
        }
        let key = self
            .key
            .strip_prefix("VK_")
            .and_then(|v| u32::from_str_radix(v, 16).ok())
            .and_then(|vk| {
                let value = unsafe {
                    windows::Win32::UI::Input::KeyboardAndMouse::MapVirtualKeyW(
                        vk,
                        windows::Win32::UI::Input::KeyboardAndMouse::MAPVK_VK_TO_CHAR,
                    )
                };
                char::from_u32(value & 0xffff)
                    .filter(|c| !c.is_control())
                    .map(|c| c.to_string())
            });
        parts.push(key.as_deref().unwrap_or(&self.key));
        parts.join("+")
    }

    /// Convert GPUI's key name to a Windows virtual key. Printable keys use
    /// the current keyboard layout, including shifted punctuation.
    pub fn from_keystroke(
        key: &str,
        control: bool,
        alt: bool,
        shift: bool,
        platform: bool,
    ) -> Result<Self, String> {
        let mut modifiers = u32::from(alt)
            | (u32::from(control) << 1)
            | (u32::from(shift) << 2)
            | (u32::from(platform) << 3);
        let lower = key.to_ascii_lowercase();
        let vk = if let Some(vk) = named_key(&lower) {
            vk
        } else if let Some(n) = lower
            .strip_prefix('f')
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|n| (1..=24).contains(n))
        {
            0x70 + n - 1
        } else if lower.chars().count() == 1 {
            let ch = lower.chars().next().unwrap();
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_uppercase() as u32
            } else {
                let mut units = [0u16; 2];
                let encoded = ch.encode_utf16(&mut units);
                if encoded.len() != 1 {
                    return Err("This key cannot be registered as a Windows shortcut.".into());
                }
                let scan =
                    unsafe { windows::Win32::UI::Input::KeyboardAndMouse::VkKeyScanW(encoded[0]) };
                if scan == -1 {
                    return Err("This key cannot be registered as a Windows shortcut.".into());
                }
                let state = (scan as u16 >> 8) as u32;
                if state & 1 != 0 {
                    modifiers |= 4;
                }
                if state & 2 != 0 {
                    modifiers |= 2;
                }
                if state & 4 != 0 {
                    modifiers |= 1;
                }
                u32::from(scan as u16 & 0xff)
            }
        } else {
            return Err("This key cannot be registered as a Windows shortcut.".into());
        };
        Ok(Self::from_virtual_key(vk, modifiers))
    }

    fn from_virtual_key(vk: u32, modifiers: u32) -> Self {
        let key = if (0x30..=0x39).contains(&vk) || (0x41..=0x5a).contains(&vk) {
            char::from_u32(vk).unwrap().to_string()
        } else if (0x70..=0x87).contains(&vk) {
            format!("F{}", vk - 0x70 + 1)
        } else if let Some((name, _)) = NAMED_KEYS.iter().find(|(_, value)| *value == vk) {
            (*name).to_string()
        } else {
            format!("VK_{vk:02X}")
        };
        Self { key, modifiers }
    }

    pub fn virtual_key(&self) -> Option<u32> {
        if self.key.len() == 1 && self.key.as_bytes()[0].is_ascii_alphanumeric() {
            return Some(self.key.as_bytes()[0].to_ascii_uppercase() as u32);
        }
        let lower = self.key.to_ascii_lowercase();
        if let Some(vk) = named_key(&lower) {
            return Some(vk);
        }
        if let Some(n) = lower
            .strip_prefix('f')
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|n| (1..=24).contains(n))
        {
            return Some(0x70 + n - 1);
        }
        let vk = u32::from_str_radix(lower.strip_prefix("vk_")?, 16).ok()?;
        // Exclude modifier keys and reserved values.
        (vk > 0 && vk <= 0xfe && !matches!(vk, 0x10..=0x12 | 0x5b..=0x5c | 0xa0..=0xa5))
            .then_some(vk)
    }
}

const NAMED_KEYS: &[(&str, u32)] = &[
    ("Space", 0x20),
    ("Backspace", 0x08),
    ("Enter", 0x0d),
    ("Tab", 0x09),
    ("Up", 0x26),
    ("Down", 0x28),
    ("Left", 0x25),
    ("Right", 0x27),
    ("Home", 0x24),
    ("End", 0x23),
    ("PageUp", 0x21),
    ("PageDown", 0x22),
    ("Escape", 0x1b),
    ("Insert", 0x2d),
    ("Delete", 0x2e),
    ("Menu", 0x5d),
    ("Back", 0xa6),
    ("Forward", 0xa7),
];

fn named_key(key: &str) -> Option<u32> {
    NAMED_KEYS
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(key))
        .map(|(_, vk)| *vk)
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(default)]
pub struct HotkeySettings {
    pub save_replay: HotkeyBinding,
    pub toggle_capture: HotkeyBinding,
    pub toggle_visibility: HotkeyBinding,
}

impl Default for HotkeySettings {
    fn default() -> Self {
        Self {
            save_replay: HotkeyBinding {
                key: "S".into(),
                modifiers: 3,
            },
            toggle_capture: HotkeyBinding {
                key: "R".into(),
                modifiers: 3,
            },
            toggle_visibility: HotkeyBinding {
                key: "H".into(),
                modifiers: 3,
            },
        }
    }
}

impl HotkeySettings {
    pub fn binding(&self, action: HotkeyAction) -> &HotkeyBinding {
        match action {
            HotkeyAction::SaveReplay => &self.save_replay,
            HotkeyAction::ToggleCapture => &self.toggle_capture,
            HotkeyAction::ToggleVisibility => &self.toggle_visibility,
        }
    }

    pub fn set_binding(&mut self, action: HotkeyAction, binding: HotkeyBinding) {
        match action {
            HotkeyAction::SaveReplay => self.save_replay = binding,
            HotkeyAction::ToggleCapture => self.toggle_capture = binding,
            HotkeyAction::ToggleVisibility => self.toggle_visibility = binding,
        }
    }

    pub fn conflict(&self) -> Option<(HotkeyAction, HotkeyAction)> {
        for (index, left) in HotkeyAction::ALL.iter().enumerate() {
            for right in HotkeyAction::ALL.iter().skip(index + 1) {
                let a = self.binding(*left);
                let b = self.binding(*right);
                if a.is_bound()
                    && b.is_bound()
                    && a.virtual_key().is_some()
                    && a.virtual_key() == b.virtual_key()
                    && a.modifiers == b.modifiers
                {
                    return Some((*left, *right));
                }
            }
        }
        None
    }
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            playback_devices: vec![PlaybackDeviceSetting::default()],
            microphone_device_id: None,
            fallback_microphone_device_id: None,
            microphone_volume_percent: 75,
            fallback_microphone_volume_percent: 75,
            monitoring_enabled: false,
            monitor_output_device_id: None,
        }
    }
}

impl Default for CaptureResolution {
    fn default() -> Self {
        Self::Native
    }
}

impl CaptureResolution {
    pub fn label(self) -> &'static str {
        match self {
            Self::Native => "Native display",
            Self::R1280x720 => "1280 × 720",
            Self::R1920x1080 => "1920 × 1080",
            Self::R2560x1440 => "2560 × 1440",
            Self::R3840x2160 => "3840 × 2160",
        }
    }

    pub fn output_dimensions(
        self,
        source_width: u32,
        source_height: u32,
    ) -> Result<(u32, u32), String> {
        if source_width == 0 || source_height == 0 {
            return Err("DXGI reported an invalid display size".into());
        }
        let output = match self {
            Self::Native => return Ok((source_width, source_height)),
            Self::R1280x720 => (1280, 720),
            Self::R1920x1080 => (1920, 1080),
            Self::R2560x1440 => (2560, 1440),
            Self::R3840x2160 => (3840, 2160),
        };
        if output.0 > source_width || output.1 > source_height {
            return Err(format!(
                "The selected {} output exceeds the captured display ({} × {}). Choose Native or a smaller resolution.",
                self.label(),
                source_width,
                source_height
            ));
        }
        Ok(output)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Settings {
    /// Last explicit capture request, independent of runtime failures and shutdown.
    pub capture_requested: bool,
    #[serde(default)]
    pub display_id: Option<String>,
    #[serde(default)]
    pub theme: crate::theme::ThemeMode,
    pub replay_duration_seconds: u32,
    pub video_bitrate_mbps: u32,
    #[serde(deserialize_with = "deserialize_resolution")]
    pub capture_resolution: CaptureResolution,
    #[serde(deserialize_with = "deserialize_frame_rate")]
    pub frame_rate: u32,
    pub audio: AudioSettings,
    pub hotkeys: HotkeySettings,
    /// `None` keeps the original `%USERPROFILE%\\Videos\\clippings` location.
    pub clip_directory: Option<PathBuf>,
    pub launch_at_startup: bool,
    /// Hide the main window on launch when the tray is available.
    pub start_minimized: bool,
    pub portable_mode: bool,
    #[serde(deserialize_with = "deserialize_nvenc_preset")]
    pub nvenc_preset: NvencPreset,
    #[serde(deserialize_with = "deserialize_accent_color")]
    pub accent_color: AccentColor,
    pub sound_effects_enabled: bool,
    pub notifications_enabled: bool,
    pub notify_clip_saved: bool,
    pub notify_buffer_state: bool,
    pub notify_errors: bool,
    pub notify_recovery: bool,
    pub clip_sound_enabled: bool,
    pub clip_sound_path: Option<PathBuf>,
    pub clip_sound_volume: u32,
    pub trim_preview_width: f32,
    pub trim_preview_position: [f32; 2],
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            capture_requested: false,
            display_id: None,
            theme: crate::theme::ThemeMode::default(),
            replay_duration_seconds: 120,
            video_bitrate_mbps: 12,
            capture_resolution: CaptureResolution::Native,
            frame_rate: 60,
            audio: AudioSettings::default(),
            hotkeys: HotkeySettings::default(),
            clip_directory: None,
            launch_at_startup: false,
            start_minimized: false,
            portable_mode: false,
            nvenc_preset: NvencPreset::Balanced,
            accent_color: AccentColor::Violet,
            sound_effects_enabled: true,
            notifications_enabled: true,
            notify_clip_saved: true,
            notify_buffer_state: true,
            notify_errors: true,
            notify_recovery: true,
            clip_sound_enabled: true,
            clip_sound_path: None,
            clip_sound_volume: 100,
            trim_preview_width: 480.0,
            trim_preview_position: [0.5, 0.5],
        }
    }
}

impl Settings {
    pub fn path_policy(&self) -> Result<PathPolicy, String> {
        PathPolicy::for_mode(self.clip_directory.as_deref(), self.portable_mode)
    }

    pub fn load() -> Self {
        let Ok(path) = settings_path() else {
            return Self::default();
        };
        let mut settings = Self::load_from(&path);
        settings.portable_mode = PathPolicy::portable_mode_enabled();
        settings
    }

    fn load_from(path: &Path) -> Self {
        let Ok(bytes) = fs::read(path) else {
            return Self::default();
        };
        let mut settings = serde_json::from_slice::<Self>(&bytes).unwrap_or_default();
        settings.validate();
        settings
    }

    pub fn save(&self) -> Result<(), String> {
        let path = PathPolicy::settings_path_for_mode(self.portable_mode)?;
        let mut normalized = self.clone();
        normalized.validate();
        normalized.save_to(&path)
    }

    fn save_to(&self, path: &Path) -> Result<(), String> {
        let parent = path
            .parent()
            .ok_or_else(|| "settings path has no parent directory".to_string())?;
        fs::create_dir_all(parent)
            .map_err(|error| format!("create settings directory: {error}"))?;
        let pending = path.with_extension("json.pending");
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|error| format!("serialize settings: {error}"))?;
        let mut file =
            File::create(&pending).map_err(|error| format!("create settings file: {error}"))?;
        file.write_all(&bytes)
            .map_err(|error| format!("write settings file: {error}"))?;
        file.sync_all()
            .map_err(|error| format!("flush settings file: {error}"))?;

        let source: Vec<u16> = pending.as_os_str().encode_wide().chain(Some(0)).collect();
        let destination: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        unsafe {
            MoveFileExW(
                PCWSTR(source.as_ptr()),
                PCWSTR(destination.as_ptr()),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        }
        .map_err(|error| format!("install settings file: {error}"))
    }

    pub fn validate(&mut self) {
        self.trim_preview_width = if self.trim_preview_width.is_finite() {
            self.trim_preview_width.clamp(160.0, 960.0)
        } else {
            480.0
        };
        for value in &mut self.trim_preview_position {
            *value = if value.is_finite() {
                value.clamp(0.0, 1.0)
            } else {
                0.5
            };
        }
        self.clip_sound_volume = self.clip_sound_volume.min(100);
        self.replay_duration_seconds = self
            .replay_duration_seconds
            .clamp(MIN_REPLAY_SECONDS, MAX_REPLAY_SECONDS);
        self.video_bitrate_mbps = self
            .video_bitrate_mbps
            .clamp(MIN_VIDEO_BITRATE_MBPS, MAX_VIDEO_BITRATE_MBPS);
        if !(MIN_FRAME_RATE..=MAX_FRAME_RATE).contains(&self.frame_rate) {
            self.frame_rate = 60;
        }
        self.audio.microphone_volume_percent = self.audio.microphone_volume_percent.min(200);
        self.audio.fallback_microphone_volume_percent =
            self.audio.fallback_microphone_volume_percent.min(200);
        for playback in &mut self.audio.playback_devices {
            playback.volume_percent = playback.volume_percent.min(200);
        }
        let mut ids = std::collections::HashSet::new();
        self.audio
            .playback_devices
            .retain(|device| ids.insert(device.device_id.clone()));
        if self.audio.microphone_device_id.as_deref() == Some("") {
            self.audio.microphone_device_id = None;
        }
        if self.audio.fallback_microphone_device_id.as_deref() == Some("")
            || self.audio.fallback_microphone_device_id == self.audio.microphone_device_id
        {
            self.audio.fallback_microphone_device_id = None;
        }
        if self.audio.monitor_output_device_id.as_deref() == Some("") {
            self.audio.monitor_output_device_id = None;
        }
        if self
            .clip_directory
            .as_ref()
            .is_some_and(|path| path.as_os_str().is_empty())
        {
            self.clip_directory = None;
        }
    }
}

fn deserialize_resolution<'de, D>(deserializer: D) -> Result<CaptureResolution, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(match value.as_str() {
        Some("r1280x720") => CaptureResolution::R1280x720,
        Some("r1920x1080") => CaptureResolution::R1920x1080,
        Some("r2560x1440") => CaptureResolution::R2560x1440,
        Some("r3840x2160") => CaptureResolution::R3840x2160,
        _ => CaptureResolution::Native,
    })
}

fn deserialize_frame_rate<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(match value.as_u64() {
        Some(value) if (u64::from(MIN_FRAME_RATE)..=u64::from(MAX_FRAME_RATE)).contains(&value) => {
            value as u32
        }
        _ => 60,
    })
}

fn deserialize_nvenc_preset<'de, D>(deserializer: D) -> Result<NvencPreset, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(match value.as_str() {
        Some("performance") => NvencPreset::Performance,
        Some("quality") => NvencPreset::Quality,
        _ => NvencPreset::Balanced,
    })
}

fn deserialize_accent_color<'de, D>(deserializer: D) -> Result<AccentColor, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(match value.as_str() {
        Some("blue") => AccentColor::Blue,
        Some("rose") => AccentColor::Rose,
        Some("mint") => AccentColor::Mint,
        _ => AccentColor::Violet,
    })
}

pub fn settings_path() -> Result<PathBuf, String> {
    PathPolicy::settings_path()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_validation_keep_settings_in_supported_ranges() {
        let mut settings = Settings::default();
        assert_eq!(settings.replay_duration_seconds, 120);
        assert_eq!(settings.video_bitrate_mbps, 12);
        assert_eq!(settings.capture_resolution, CaptureResolution::Native);
        assert_eq!(settings.frame_rate, 60);
        assert_eq!(settings.nvenc_preset, NvencPreset::Balanced);
        assert_eq!(settings.accent_color, AccentColor::Violet);
        assert!(settings.sound_effects_enabled);
        assert!(settings.notifications_enabled);
        assert!(settings.notify_clip_saved && settings.notify_buffer_state);
        assert!(settings.notify_errors && settings.notify_recovery);
        settings.replay_duration_seconds = u32::MAX;
        settings.video_bitrate_mbps = 0;
        settings.validate();
        assert_eq!(settings.replay_duration_seconds, MAX_REPLAY_SECONDS);
        assert_eq!(settings.video_bitrate_mbps, MIN_VIDEO_BITRATE_MBPS);
    }

    #[test]
    fn nvenc_presets_map_only_to_supported_quality_levels() {
        assert_eq!(NvencPreset::Performance.ffmpeg_value(), "p1");
        assert_eq!(NvencPreset::Balanced.ffmpeg_value(), "p4");
        assert_eq!(NvencPreset::Quality.ffmpeg_value(), "p7");
        assert_eq!(NvencPreset::Balanced.next(1), NvencPreset::Quality);
        assert_eq!(NvencPreset::Balanced.next(-1), NvencPreset::Performance);
    }

    #[test]
    fn capture_intent_survives_restarts_and_legacy_defaults_off() {
        let legacy: Settings = serde_json::from_str(r#"{"video_bitrate_mbps":42}"#).unwrap();
        assert!(!legacy.capture_requested);
        assert_eq!(legacy.video_bitrate_mbps, 42);
        let folder = std::env::temp_dir().join(format!(
            "clippings-capture-intent-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = folder.join("settings.json");
        let mut settings = legacy;
        for requested in [true, false, true] {
            settings.capture_requested = requested;
            settings.save_to(&path).unwrap();
            let mut restarted = Settings::load_from(&path);
            assert_eq!(restarted.capture_requested, requested);
            // A runtime failure can cause other settings to be saved. It must
            // leave the user's capture request intact.
            restarted.clip_sound_volume = 42;
            restarted.save_to(&path).unwrap();
            assert_eq!(Settings::load_from(&path).capture_requested, requested);
        }
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn start_minimized_is_independent_and_defaults_off_for_older_settings() {
        let old: Settings =
            serde_json::from_str(r#"{"launch_at_startup":true,"capture_requested":true}"#).unwrap();
        assert!(old.launch_at_startup && old.capture_requested);
        assert!(!old.start_minimized);
        let updated = Settings {
            start_minimized: true,
            launch_at_startup: false,
            ..old
        };
        let restored: Settings =
            serde_json::from_slice(&serde_json::to_vec(&updated).unwrap()).unwrap();
        assert!(restored.start_minimized && restored.capture_requested);
        assert!(!restored.launch_at_startup);
    }

    #[test]
    fn settings_round_trip_through_json() {
        let settings = Settings {
            capture_requested: true,
            display_id: None,
            theme: crate::theme::ThemeMode::Light,
            replay_duration_seconds: 300,
            video_bitrate_mbps: 25,
            capture_resolution: CaptureResolution::R1920x1080,
            frame_rate: 120,
            audio: AudioSettings::default(),
            hotkeys: HotkeySettings::default(),
            clip_directory: None,
            launch_at_startup: false,
            start_minimized: false,
            portable_mode: false,
            nvenc_preset: NvencPreset::Performance,
            accent_color: AccentColor::Rose,
            sound_effects_enabled: false,
            notifications_enabled: true,
            notify_clip_saved: true,
            notify_buffer_state: true,
            notify_errors: true,
            notify_recovery: true,
            clip_sound_enabled: false,
            clip_sound_path: Some(PathBuf::from("custom.wav")),
            clip_sound_volume: 37,
            trim_preview_width: 600.0,
            trim_preview_position: [0.2, 0.8],
        };
        let encoded = serde_json::to_vec(&settings).unwrap();
        assert_eq!(
            serde_json::from_slice::<Settings>(&encoded).unwrap(),
            settings
        );
    }

    #[test]
    fn persists_and_reloads_user_changes() {
        let folder = std::env::temp_dir().join(format!(
            "clippings-settings-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = folder.join("settings.json");
        let settings = Settings {
            capture_requested: true,
            display_id: Some("monitor-interface-id".into()),
            theme: crate::theme::ThemeMode::System,
            replay_duration_seconds: 600,
            video_bitrate_mbps: 25,
            capture_resolution: CaptureResolution::R2560x1440,
            frame_rate: 144,
            audio: AudioSettings {
                playback_devices: vec![
                    PlaybackDeviceSetting {
                        device_id: "playback-id-1".into(),
                        enabled: true,
                        volume_percent: 90,
                    },
                    PlaybackDeviceSetting {
                        device_id: "playback-id-2".into(),
                        enabled: true,
                        volume_percent: 130,
                    },
                ],
                microphone_device_id: Some("mic-id-1".into()),
                fallback_microphone_device_id: Some("mic-id-2".into()),
                microphone_volume_percent: 85,
                fallback_microphone_volume_percent: 35,
                monitoring_enabled: true,
                monitor_output_device_id: Some("monitor-id".into()),
            },
            hotkeys: HotkeySettings {
                save_replay: HotkeyBinding {
                    key: "F8".into(),
                    modifiers: 3,
                },
                ..HotkeySettings::default()
            },
            clip_directory: Some(folder.join("custom-clips")),
            launch_at_startup: true,
            start_minimized: true,
            portable_mode: true,
            nvenc_preset: NvencPreset::Quality,
            accent_color: AccentColor::Blue,
            sound_effects_enabled: true,
            notifications_enabled: true,
            notify_clip_saved: true,
            notify_buffer_state: true,
            notify_errors: true,
            notify_recovery: true,
            clip_sound_enabled: true,
            clip_sound_path: Some(folder.join("sound.wav")),
            clip_sound_volume: 73,
            trim_preview_width: 640.0,
            trim_preview_position: [0.1, 0.9],
        };
        settings.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path), settings);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn duration_labels_and_legacy_values_remain_exact() {
        assert_eq!(duration_label(30), "30 seconds");
        assert_eq!(duration_label(60), "1 minute");
        assert_eq!(duration_label(90), "1 minute 30 seconds");
        assert_eq!(duration_label(120), "2 minutes");
        assert_eq!(duration_label(600), "10 minutes");
        assert_eq!(duration_label(91), "1 minute 31 seconds");
        assert_eq!(next_duration(91, -1), 90);
        assert_eq!(next_duration(91, 1), 120);
        let settings: Settings =
            serde_json::from_str(r#"{"replay_duration_seconds":91,"setup_guide_completed":true}"#)
                .unwrap();
        assert_eq!(settings.replay_duration_seconds, 91);
        assert_eq!(settings.display_id, None);
    }

    #[test]
    fn legacy_setup_flag_does_not_change_saved_preferences() {
        let folder = std::env::temp_dir().join(format!(
            "clippings-setup-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = folder.join("settings.json");
        fs::create_dir_all(&folder).unwrap();
        fs::write(
            &path,
            r#"{"setup_guide_completed":true,"display_id":"display-id","replay_duration_seconds":91}"#,
        )
        .unwrap();
        let settings = Settings::load_from(&path);
        assert_eq!(settings.replay_duration_seconds, 91);
        settings.save_to(&path).unwrap();
        for _ in 0..3 {
            let loaded = Settings::load_from(&path);
            assert_eq!(loaded.display_id.as_deref(), Some("display-id"));
            assert_eq!(loaded.replay_duration_seconds, 91);
        }
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn existing_settings_migrate_without_losing_values() {
        let prior = br#"{"replay_duration_seconds":600,"video_bitrate_mbps":25}"#;
        let settings: Settings = serde_json::from_slice(prior).unwrap();
        assert_eq!(settings.replay_duration_seconds, 600);
        assert_eq!(settings.video_bitrate_mbps, 25);
        assert_eq!(settings.capture_resolution, CaptureResolution::Native);
        assert_eq!(settings.frame_rate, 60);
        assert_eq!(settings.audio, AudioSettings::default());
        assert_eq!(settings.hotkeys, HotkeySettings::default());
        assert!(!settings.launch_at_startup);
        assert!(!settings.portable_mode);
        assert_eq!(settings.nvenc_preset, NvencPreset::Balanced);
        assert_eq!(settings.accent_color, AccentColor::Violet);
        assert!(settings.sound_effects_enabled);

        let malformed = br#"{"replay_duration_seconds":300,"video_bitrate_mbps":10,"capture_resolution":"unsupported","frame_rate":145}"#;
        let settings: Settings = serde_json::from_slice(malformed).unwrap();
        assert_eq!(settings.replay_duration_seconds, 300);
        assert_eq!(settings.video_bitrate_mbps, 10);
        assert_eq!(settings.capture_resolution, CaptureResolution::Native);
        assert_eq!(settings.frame_rate, 60);
    }

    #[test]
    fn validates_output_resolution_without_silent_substitution() {
        assert_eq!(
            CaptureResolution::Native
                .output_dimensions(3440, 1440)
                .unwrap(),
            (3440, 1440)
        );
        assert_eq!(
            CaptureResolution::R1920x1080
                .output_dimensions(3440, 1440)
                .unwrap(),
            (1920, 1080)
        );
        assert!(
            CaptureResolution::R3840x2160
                .output_dimensions(2560, 1440)
                .is_err()
        );
    }

    #[test]
    fn recording_controls_validate_and_preserve_second_precision() {
        assert_eq!(recording_input("0.5", "15", "10").unwrap(), (30, 15, 10));
        assert_eq!(
            recording_input("60", "144", "150").unwrap(),
            (3600, 144, 150)
        );
        assert_eq!(recording_input("1.5", "45", "30").unwrap(), (90, 45, 30));
        for seconds in [30, 31, 59, 90, 121, 3599, 3600] {
            assert_eq!(
                recording_input(&replay_minutes(seconds), "60", "12")
                    .unwrap()
                    .0,
                seconds
            );
        }
        for (minutes, fps, bitrate) in [
            ("NaN", "60", "12"),
            ("0.49", "60", "12"),
            ("61", "60", "12"),
            ("1", "14", "12"),
            ("1", "145", "12"),
            ("1", "60.5", "12"),
            ("1", "60", "9"),
            ("1", "60", "151"),
            ("1", "60", "abc"),
        ] {
            assert!(recording_input(minutes, fps, bitrate).is_err());
        }
    }

    #[test]
    fn custom_and_cleared_hotkeys_round_trip() {
        let mut settings = Settings::default();
        settings.hotkeys.save_replay =
            HotkeyBinding::from_keystroke("f24", true, false, true, false).unwrap();
        settings.hotkeys.toggle_capture = HotkeyBinding::unbound();
        settings.hotkeys.toggle_visibility = HotkeyBinding::unbound();
        let folder = std::env::temp_dir().join(format!(
            "clippings-hotkey-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = folder.join("settings.json");
        settings.save_to(&path).unwrap();
        let restored = Settings::load_from(&path);
        assert_eq!(restored.hotkeys.save_replay.display(), "Ctrl+Shift+F24");
        assert_eq!(restored.hotkeys.toggle_capture.display(), "");
        assert_eq!(restored.hotkeys.toggle_visibility.display(), "");
        assert!(restored.hotkeys.conflict().is_none());
        assert_eq!(
            HotkeyBinding::from_keystroke("k", true, true, true, false)
                .unwrap()
                .virtual_key(),
            Some(b'K' as u32)
        );
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn duplicate_hotkeys_compare_virtual_keys_and_modifiers() {
        let mut hotkeys = HotkeySettings::default();
        hotkeys.save_replay = HotkeyBinding {
            key: "f18".into(),
            modifiers: 6,
        };
        hotkeys.toggle_capture = HotkeyBinding {
            key: "F18".into(),
            modifiers: 6,
        };
        assert_eq!(
            hotkeys.conflict(),
            Some((HotkeyAction::SaveReplay, HotkeyAction::ToggleCapture))
        );
        hotkeys.toggle_capture.modifiers = 2;
        assert!(hotkeys.conflict().is_none());
    }
}
