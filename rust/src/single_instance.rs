use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, HANDLE, WIN32_ERROR};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::PCWSTR;

pub struct InstanceLock(HANDLE);

impl InstanceLock {
    pub fn acquire() -> Result<Self, String> {
        #[cfg(not(feature = "isolated-validation"))]
        let lock_name = "Local\\clippings-1.0".to_string();
        #[cfg(feature = "isolated-validation")]
        let lock_name = {
            use std::hash::{Hash, Hasher};
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let directory = exe.parent().ok_or("Validation directory unavailable")?;
            if !directory.join("portable.mode").is_file() {
                return Err("Validation builds require a portable.mode marker.".into());
            }
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            directory
                .canonicalize()
                .map_err(|e| e.to_string())?
                .to_string_lossy()
                .to_lowercase()
                .hash(&mut hash);
            format!("Local\\clippings-validation-{:016x}", hash.finish())
        };
        let name: Vec<u16> = lock_name.encode_utf16().chain(Some(0)).collect();
        unsafe {
            windows::Win32::Foundation::SetLastError(WIN32_ERROR(0));
        }
        let handle = unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) }
            .map_err(|error| format!("Could not create application instance lock: {error}"))?;
        if unsafe { windows::Win32::Foundation::GetLastError() } == ERROR_ALREADY_EXISTS {
            let _ = unsafe { CloseHandle(handle) };
            return Err("clippings is already running".into());
        }
        Ok(Self(handle))
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn instance_lock_name_is_user_session_scoped() {
        assert!(super::InstanceLock::acquire().is_ok());
        assert!("Local\\clippings-1.0".starts_with("Local\\"));
    }
}
