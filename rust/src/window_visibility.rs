//! GPUI's Windows platform hide/activate application methods are no-ops.
//! Operate on the actual window instead, leaving the capture worker running.
use gpui::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    IsIconic, IsWindowVisible, SHOW_WINDOW_CMD, SW_HIDE, SW_RESTORE, SW_SHOW, ShowWindow,
};

pub fn start_hidden(start_minimized: bool, tray_available: bool, show_requested: bool) -> bool {
    start_minimized && tray_available && !show_requested
}

fn show_command(minimized: bool) -> SHOW_WINDOW_CMD {
    if minimized { SW_RESTORE } else { SW_SHOW }
}

fn hwnd(window: &Window) -> Result<HWND, String> {
    let handle = HasWindowHandle::window_handle(window).map_err(|e| e.to_string())?;
    match handle.as_raw() {
        RawWindowHandle::Win32(handle) => Ok(HWND(handle.hwnd.get() as *mut _)),
        _ => Err("The clippings window is not a Windows window".into()),
    }
}

pub fn hide(window: &Window) -> Result<(), String> {
    let hwnd = hwnd(window)?;
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    Ok(())
}

pub fn show(window: &Window) -> Result<(), String> {
    let hwnd = hwnd(window)?;
    show_hwnd(hwnd);
    window.activate_window();
    Ok(())
}

fn show_hwnd(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, show_command(IsIconic(hwnd).as_bool()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_hides_only_when_requested_and_tray_is_available() {
        assert!(start_hidden(true, true, false));
        assert!(!start_hidden(false, true, false));
        assert!(!start_hidden(true, false, false));
        assert!(!start_hidden(true, true, true));
    }

    #[test]
    fn tray_show_restores_minimized_and_reveals_hidden_without_unmaximizing() {
        assert_eq!(show_command(true), SW_RESTORE);
        assert_eq!(show_command(false), SW_SHOW);
    }

    #[test]
    fn native_window_can_be_shown_from_hidden_and_minimized() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SW_SHOWMINNOACTIVE, WINDOW_EX_STYLE,
            WS_OVERLAPPEDWINDOW,
        };
        use windows::core::w;

        struct TestWindow(HWND);
        impl Drop for TestWindow {
            fn drop(&mut self) {
                unsafe {
                    let _ = DestroyWindow(self.0);
                }
            }
        }
        let window = TestWindow(unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!("clippings test"),
                WS_OVERLAPPEDWINDOW,
                -32000,
                -32000,
                100,
                100,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        });
        unsafe {
            assert!(!IsWindowVisible(window.0).as_bool());
            show_hwnd(window.0);
            assert!(IsWindowVisible(window.0).as_bool());
            let _ = ShowWindow(window.0, SW_HIDE);
            show_hwnd(window.0);
            assert!(IsWindowVisible(window.0).as_bool());
            let _ = ShowWindow(window.0, SW_SHOWMINNOACTIVE);
            assert!(IsIconic(window.0).as_bool());
            show_hwnd(window.0);
            assert!(!IsIconic(window.0).as_bool());
            assert!(IsWindowVisible(window.0).as_bool());
        }
    }
}

pub fn toggle(window: &Window) -> Result<(), String> {
    let hwnd = hwnd(window)?;
    let visible = unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() };
    if visible { hide(window) } else { show(window) }
}
