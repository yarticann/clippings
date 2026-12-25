use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU8, Ordering};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_ROUTINE_FLAGS, RRF_RT_REG_DWORD, RegGetValueW,
};
use windows::core::w;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
    System,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolvedTheme {
    Dark,
    Light,
}

/// One atomic value keeps the tray's mode and resolved appearance in sync.
pub struct ThemeState(AtomicU8);

impl ThemeState {
    pub fn new(mode: ThemeMode, resolved: ResolvedTheme) -> Self {
        Self(AtomicU8::new(Self::encode(mode, resolved)))
    }
    fn encode(mode: ThemeMode, resolved: ResolvedTheme) -> u8 {
        match mode {
            ThemeMode::Dark => 0,
            ThemeMode::Light => 1,
            ThemeMode::System if resolved == ResolvedTheme::Light => 3,
            ThemeMode::System => 2,
        }
    }
    pub fn set(&self, mode: ThemeMode, resolved: ResolvedTheme) {
        self.0
            .store(Self::encode(mode, resolved), Ordering::Release);
    }
    pub fn resolved(&self) -> ResolvedTheme {
        if matches!(self.0.load(Ordering::Acquire), 1 | 3) {
            ResolvedTheme::Light
        } else {
            ResolvedTheme::Dark
        }
    }
    pub fn update_system(&self, resolved: ResolvedTheme) -> bool {
        let old = self.0.load(Ordering::Acquire);
        if old < 2 {
            return false;
        }
        let new = Self::encode(ThemeMode::System, resolved);
        self.0
            .compare_exchange(old, new, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
            && old != new
    }
}

impl ThemeMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::System => "Follow Windows",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::System,
            Self::System => Self::Dark,
        }
    }

    pub fn resolve(self) -> ResolvedTheme {
        match self {
            Self::Dark => ResolvedTheme::Dark,
            Self::Light => ResolvedTheme::Light,
            Self::System => resolve_system(apps_use_light_theme()),
        }
    }
}

fn resolve_system(light: Option<bool>) -> ResolvedTheme {
    if light == Some(true) {
        ResolvedTheme::Light
    } else {
        ResolvedTheme::Dark
    }
}

fn apps_use_light_theme() -> Option<bool> {
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            REG_ROUTINE_FLAGS(RRF_RT_REG_DWORD.0),
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
    };
    (result == ERROR_SUCCESS && size == 4).then_some(value != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_selection_and_system_fallback() {
        assert_eq!(ThemeMode::Dark.next().next().next(), ThemeMode::Dark);
        assert_eq!(ThemeMode::Dark.resolve(), ResolvedTheme::Dark);
        assert_eq!(ThemeMode::Light.resolve(), ResolvedTheme::Light);
        assert_eq!(resolve_system(Some(true)), ResolvedTheme::Light);
        assert_eq!(resolve_system(Some(false)), ResolvedTheme::Dark);
        assert_eq!(resolve_system(None), ResolvedTheme::Dark);
    }

    #[test]
    fn tray_theme_follows_selection_and_only_tracks_system_when_enabled() {
        let state = ThemeState::new(ThemeMode::Dark, ResolvedTheme::Dark);
        assert!(!state.update_system(ResolvedTheme::Light));
        state.set(ThemeMode::Light, ResolvedTheme::Light);
        assert_eq!(state.resolved(), ResolvedTheme::Light);
        state.set(ThemeMode::System, ResolvedTheme::Dark);
        assert!(state.update_system(ResolvedTheme::Light));
        assert_eq!(state.resolved(), ResolvedTheme::Light);
        assert!(!state.update_system(ResolvedTheme::Light));
    }
}
