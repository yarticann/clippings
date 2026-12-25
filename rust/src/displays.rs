//! Resolve saved display identities at capture startup. Display handles are
//! short lived and are never persisted.
use windows::Win32::Graphics::Gdi::{DISPLAY_DEVICEW, EnumDisplayDevicesW};
use windows::core::PCWSTR;
use windows_capture::monitor::Monitor;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayInfo {
    pub id: String,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

fn identity(monitor: Monitor) -> Result<String, String> {
    let name = monitor.device_name().map_err(|e| e.to_string())?;
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let mut device = DISPLAY_DEVICEW {
        cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
        ..Default::default()
    };
    // EDD_GET_DEVICE_INTERFACE_NAME returns the monitor interface path.
    let ok = unsafe { EnumDisplayDevicesW(PCWSTR(wide.as_ptr()), 0, &mut device, 1) }.as_bool();
    let end = device
        .DeviceID
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(device.DeviceID.len());
    if ok && end > 0 {
        Ok(String::from_utf16_lossy(&device.DeviceID[..end]).to_ascii_lowercase())
    } else {
        Ok(format!("gdi:{}", name.to_ascii_lowercase()))
    }
}

fn enumerate_handles() -> Result<Vec<(DisplayInfo, Monitor)>, String> {
    let primary = Monitor::primary().map_err(|e| format!("Primary display unavailable: {e}"))?;
    let monitors =
        Monitor::enumerate().map_err(|e| format!("Could not enumerate displays: {e}"))?;
    let mut result = Vec::new();
    for monitor in monitors {
        let id = identity(monitor)?;
        let name = monitor
            .name()
            .or_else(|_| monitor.device_name())
            .unwrap_or_else(|_| id.clone());
        let width = monitor
            .width()
            .map_err(|e| format!("Could not read display resolution: {e}"))?;
        let height = monitor
            .height()
            .map_err(|e| format!("Could not read display resolution: {e}"))?;
        result.push((
            DisplayInfo {
                id,
                name,
                width,
                height,
                primary: monitor == primary,
            },
            monitor,
        ));
    }
    if result.is_empty() {
        return Err("No connected displays were found.".into());
    }
    result.sort_by_key(|(info, _)| !info.primary);
    Ok(result)
}

pub fn enumerate() -> Result<Vec<DisplayInfo>, String> {
    Ok(enumerate_handles()?
        .into_iter()
        .map(|(info, _)| info)
        .collect())
}

fn selected_index(displays: &[DisplayInfo], selected: Option<&str>) -> Option<(usize, bool)> {
    if let Some(id) = selected {
        if let Some(index) = displays.iter().position(|d| d.id == id) {
            return Some((index, false));
        }
    }
    displays
        .iter()
        .position(|d| d.primary)
        .map(|index| (index, selected.is_some()))
}

pub fn resolve(selected: Option<&str>) -> Result<(Monitor, DisplayInfo, bool), String> {
    let handles = enumerate_handles()?;
    let infos: Vec<_> = handles.iter().map(|(info, _)| info.clone()).collect();
    let (index, fallback) =
        selected_index(&infos, selected).ok_or("No primary display is available.")?;
    let (info, monitor) = &handles[index];
    Ok((*monitor, info.clone(), fallback))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn display(id: &str, primary: bool) -> DisplayInfo {
        DisplayInfo {
            id: id.into(),
            name: id.into(),
            width: 1920,
            height: 1080,
            primary,
        }
    }
    #[test]
    fn selection_uses_identity_and_falls_back_only_when_missing() {
        let displays = vec![display("secondary", false), display("primary", true)];
        assert_eq!(selected_index(&displays, None), Some((1, false)));
        assert_eq!(
            selected_index(&displays, Some("secondary")),
            Some((0, false))
        );
        assert_eq!(
            selected_index(&displays, Some("unplugged")),
            Some((1, true))
        );
        assert_eq!(selected_index(&[], Some("unplugged")), None);
    }
}
