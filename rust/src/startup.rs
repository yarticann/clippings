use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, WIN32_ERROR};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize, IPersistFile, STGM_READ,
};
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::core::{Interface, PCWSTR, w};

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const VALUE: PCWSTR = w!("clippings 1.0");
const PREVIOUS_VALUE: PCWSTR = w!("clippings");

struct Key(HKEY);
impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}
fn key() -> Result<Key, String> {
    let mut handle = HKEY::default();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_QUERY_VALUE | KEY_SET_VALUE,
            None,
            &mut handle,
            None,
        )
    };
    if status != WIN32_ERROR(0) {
        return Err(format!("Windows startup registry: {status:?}"));
    }
    Ok(Key(handle))
}
pub fn command_value(executable: &Path) -> String {
    format!("\"{}\"", executable.display())
}
fn registered(key: &Key, value: PCWSTR) -> Result<Option<String>, String> {
    let mut kind = REG_VALUE_TYPE::default();
    let mut len = 0u32;
    let status =
        unsafe { RegQueryValueExW(key.0, value, None, Some(&mut kind), None, Some(&mut len)) };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if status != WIN32_ERROR(0) || kind != REG_SZ || len > 65536 || len % 2 != 0 {
        return Err(format!(
            "Invalid clippings startup registration: {status:?}"
        ));
    }
    let mut bytes = vec![0u8; len as usize];
    let status = unsafe {
        RegQueryValueExW(
            key.0,
            value,
            None,
            Some(&mut kind),
            Some(bytes.as_mut_ptr()),
            Some(&mut len),
        )
    };
    if status != WIN32_ERROR(0) {
        return Err(format!("Read Windows startup: {status:?}"));
    }
    let wide: Vec<u16> = bytes[..len as usize]
        .chunks_exact(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .take_while(|c| *c != 0)
        .collect();
    String::from_utf16(&wide)
        .map(Some)
        .map_err(|e| format!("Invalid startup path: {e}"))
}
fn same_command(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}
fn command_path(command: &str) -> Option<PathBuf> {
    command
        .strip_prefix('"')?
        .strip_suffix('"')
        .map(PathBuf::from)
}
fn current_command() -> Result<String, String> {
    std::env::current_exe()
        .map(|p| command_value(&p))
        .map_err(|e| format!("Locate clippings: {e}"))
}
// Recognize the legacy Startup shortcut only if it points at this executable.
fn legacy_link_path() -> Option<PathBuf> {
    Some(
        PathBuf::from(std::env::var_os("APPDATA")?)
            .join("Microsoft/Windows/Start Menu/Programs/Startup/clippings.lnk"),
    )
}
pub fn inherited_startup() -> bool {
    let Some(path) = legacy_link_path().filter(|p| p.is_file()) else {
        return false;
    };
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    let target = (|| -> windows::core::Result<String> {
        let link: IShellLinkW =
            unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)? };
        let persist: IPersistFile = link.cast()?;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        unsafe { persist.Load(PCWSTR(wide.as_ptr()), STGM_READ)? };
        let mut target = vec![0u16; 32768];
        unsafe { link.GetPath(&mut target, std::ptr::null_mut(), 0)? };
        let end = target.iter().position(|c| *c == 0).unwrap_or(target.len());
        Ok(String::from_utf16_lossy(&target[..end]))
    })();
    if initialized {
        unsafe { CoUninitialize() };
    }
    target.is_ok_and(|target| target.eq_ignore_ascii_case(&exe.to_string_lossy()))
}
pub fn is_enabled() -> Result<bool, String> {
    let current = current_command()?;
    let key = key()?;
    Ok(inherited_startup()
        || registered(&key, VALUE)?.is_some_and(|value| same_command(&value, &current))
        || registered(&key, PREVIOUS_VALUE)?.is_some_and(|value| same_command(&value, &current)))
}
fn remove_previous_if_owned(key: &Key, command: &str) -> Result<(), String> {
    if registered(key, PREVIOUS_VALUE)?.is_some_and(|old| same_command(&old, command)) {
        let status = unsafe { RegDeleteValueW(key.0, PREVIOUS_VALUE) };
        if status != WIN32_ERROR(0) && status != ERROR_FILE_NOT_FOUND {
            return Err(format!(
                "Remove previous clippings startup entry: {status:?}"
            ));
        }
    }
    Ok(())
}
fn remove_duplicate_run_if_owned(key: &Key, command: &str) -> Result<(), String> {
    if registered(key, VALUE)?.is_some_and(|value| same_command(&value, command)) {
        let status = unsafe { RegDeleteValueW(key.0, VALUE) };
        if status != WIN32_ERROR(0) && status != ERROR_FILE_NOT_FOUND {
            return Err(format!(
                "Remove duplicate clippings startup entry: {status:?}"
            ));
        }
    }
    Ok(())
}
pub fn set_enabled(enabled: bool, executable: &Path) -> Result<(), String> {
    let key = key()?;
    let command = command_value(executable);
    if enabled {
        if inherited_startup() {
            remove_duplicate_run_if_owned(&key, &command)?;
            remove_previous_if_owned(&key, &command)?;
            return Ok(());
        }
        let bytes: Vec<u8> = command
            .encode_utf16()
            .chain(Some(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        let status = unsafe { RegSetValueExW(key.0, VALUE, None, REG_SZ, Some(&bytes)) };
        if status != WIN32_ERROR(0) {
            return Err(format!("Register Windows startup: {status:?}"));
        }
        remove_previous_if_owned(&key, &command)?;
    } else {
        if inherited_startup() {
            std::fs::remove_file(legacy_link_path().ok_or("Startup folder unavailable")?)
                .map_err(|e| format!("Remove clippings startup shortcut: {e}"))?;
        }
        remove_previous_if_owned(&key, &command)?;
        if let Some(existing) = registered(&key, VALUE)? {
            let stale = command_path(&existing).is_some_and(|p| !p.exists());
            if !same_command(&existing, &command) && !stale {
                return Err("Startup belongs to another clippings installation. Its registration was left unchanged.".into());
            }
            let status = unsafe { RegDeleteValueW(key.0, VALUE) };
            if status != WIN32_ERROR(0) && status != ERROR_FILE_NOT_FOUND {
                return Err(format!("Remove Windows startup: {status:?}"));
            }
        }
    }
    Ok(())
}
/// Repair a moved portable copy only when the user opted in.
pub fn reconcile(enabled: bool) -> Result<(), String> {
    if !enabled {
        return Ok(());
    }
    if inherited_startup() {
        let key = key()?;
        let command = current_command()?;
        remove_duplicate_run_if_owned(&key, &command)?;
        return remove_previous_if_owned(&key, &command);
    }
    let key = key()?;
    let current = current_command()?;
    match registered(&key, VALUE)? {
        Some(existing) if same_command(&existing, &current) => remove_previous_if_owned(&key, &current),
        Some(existing) if command_path(&existing).is_some_and(|p| p.exists()) =>
            Err("Windows startup points to another clippings installation. Toggle startup here to use this copy.".into()),
        _ => set_enabled(true, &std::env::current_exe().map_err(|e| e.to_string())?),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quotes_paths_and_recognizes_moved_installations() {
        let command = command_value(Path::new(r"C:\Program Files\clippings\clippings.exe"));
        assert_eq!(command, r#""C:\Program Files\clippings\clippings.exe""#);
        assert_eq!(
            command_path(&command).unwrap(),
            Path::new(r"C:\Program Files\clippings\clippings.exe")
        );
        assert!(command_path("unquoted.exe").is_none());
        assert!(same_command(&command, &command.to_uppercase()));
    }
    #[test]
    fn registry_payload_is_unicode_and_terminated() {
        let data: Vec<u8> = "\"C:\\音声\\clippings.exe\""
            .encode_utf16()
            .chain(Some(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(&data[data.len() - 2..], &[0, 0]);
    }
}
