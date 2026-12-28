use crate::theme::{ResolvedTheme, ThemeMode, ThemeState};
use futures::channel::mpsc::UnboundedSender;
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, WPARAM};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconFromResourceEx, CreateWindowExW, DestroyIcon, DestroyWindow, DispatchMessageW,
    GWLP_USERDATA, GetMessageW, GetWindowLongPtrW, LR_DEFAULTCOLOR, MSG, RegisterClassW,
    SetWindowLongPtrW, TranslateMessage, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NCCREATE, WM_RBUTTONUP,
    WM_SETTINGCHANGE, WM_USER, WNDCLASSW,
};
use windows::core::PCWSTR;

const CALLBACK_MESSAGE: u32 = WM_USER + 42;
const CMD_SHOW: usize = 1;
const CMD_CAPTURE: usize = 2;
const CMD_SAVE: usize = 3;
const CMD_LIBRARY: usize = 4;
const CMD_EXIT: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseDisposition {
    HideToTray,
    Quit,
}

pub fn close_disposition(tray_available: bool) -> CloseDisposition {
    if tray_available {
        CloseDisposition::HideToTray
    } else {
        CloseDisposition::Quit
    }
}

pub fn capture_menu_label(capturing: bool) -> &'static str {
    if capturing {
        "Stop capture"
    } else {
        "Start capture"
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayAction {
    Show,
    ShowHide,
    ToggleCapture,
    SaveReplay,
    OpenLibrary,
    Exit,
    SystemThemeChanged(ResolvedTheme),
}

fn tray_click_action(message: u32) -> Option<TrayAction> {
    match message {
        WM_LBUTTONUP | WM_LBUTTONDBLCLK => Some(TrayAction::Show),
        _ => None,
    }
}

struct TrayContext {
    events: UnboundedSender<crate::runtime_health::Command<TrayAction>>,
    capturing: AtomicBool,
    theme: ThemeState,
    popup: AtomicIsize,
}

pub struct TrayManager {
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
    context: Arc<TrayContext>,
}

impl TrayManager {
    pub fn start(
        events: UnboundedSender<crate::runtime_health::Command<TrayAction>>,
        theme: ThemeMode,
    ) -> Result<Self, String> {
        let context = Arc::new(TrayContext {
            events,
            capturing: AtomicBool::new(false),
            theme: ThemeState::new(theme, theme.resolve()),
            popup: AtomicIsize::new(0),
        });
        let thread_context = Arc::clone(&context);
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("clippings-system-tray".into())
            .spawn(move || {
                let mut health =
                    crate::runtime_health::WorkerGuard::enter(crate::runtime_health::Loop::Tray);
                let result = unsafe { initialize_tray(&thread_context) };
                match result {
                    Ok((thread_id, window, icon, data, context_ptr)) => {
                        crate::runtime_health::tray_window(window.0 as isize);
                        let _ = ready_tx.send(Ok(thread_id));
                        let mut message = MSG::default();
                        loop {
                            let got = unsafe { GetMessageW(&mut message, None, 0, 0) };
                            if got.0 <= 0 {
                                if got.0 < 0 {
                                    health.fail("Tray GetMessageW failed");
                                }
                                break;
                            }
                            unsafe {
                                let _ = TranslateMessage(&message);
                                let _ = DispatchMessageW(&message);
                            }
                        }
                        crate::runtime_health::tray_window(0);
                        unsafe {
                            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
                            let _ = DestroyIcon(icon);
                            let _ = DestroyWindow(window);
                            drop(Arc::from_raw(context_ptr));
                        }
                    }
                    Err(error) => {
                        health.fail(&format!("Tray initialization: {error}"));
                        let _ = ready_tx.send(Err(error));
                    }
                }
            })
            .map_err(|error| format!("Could not start system tray thread: {error}"))?;
        let thread_id = match ready_rx.recv() {
            Ok(Ok(thread_id)) => thread_id,
            Ok(Err(error)) => {
                let _ = thread.join();
                return Err(error);
            }
            Err(_) => {
                let _ = thread.join();
                return Err("System tray thread did not start".into());
            }
        };
        Ok(Self {
            thread_id,
            thread: Some(thread),
            context,
        })
    }

    pub fn set_capture_running(&self, running: bool) {
        self.context.capturing.store(running, Ordering::Relaxed);
    }

    pub fn set_theme(&self, mode: ThemeMode, resolved: ResolvedTheme) {
        self.context.theme.set(mode, resolved);
        crate::tray_menu::refresh(&self.context.popup);
    }
}

impl Drop for TrayManager {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                self.thread_id,
                windows::Win32::UI::WindowsAndMessaging::WM_QUIT,
                WPARAM(0),
                LPARAM(0),
            );
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

unsafe fn initialize_tray(
    context: &Arc<TrayContext>,
) -> Result<
    (
        u32,
        HWND,
        windows::Win32::UI::WindowsAndMessaging::HICON,
        NOTIFYICONDATAW,
        *const TrayContext,
    ),
    String,
> {
    use windows::Win32::System::Threading::GetCurrentThreadId;
    let thread_id = unsafe { GetCurrentThreadId() };
    let class_name: Vec<u16> = "clippings.tray.host\0".encode_utf16().collect();
    let class = WNDCLASSW {
        lpfnWndProc: Some(tray_window_proc),
        hInstance: HINSTANCE::default(),
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    if unsafe { RegisterClassW(&class) } == 0 {
        return Err("Could not register the tray message window".into());
    }
    let context_ptr = Arc::into_raw(Arc::clone(context));
    let window = match unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(class_name.as_ptr()),
            PCWSTR::null(),
            Default::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            Some(context_ptr.cast::<c_void>()),
        )
    } {
        Ok(window) => window,
        Err(error) => {
            unsafe {
                drop(Arc::from_raw(context_ptr));
            }
            return Err(format!("Could not create the tray message window: {error}"));
        }
    };
    let icon = match make_clippings_icon() {
        Ok(icon) => icon,
        Err(error) => {
            let _ = unsafe { DestroyWindow(window) };
            unsafe {
                drop(Arc::from_raw(context_ptr));
            }
            return Err(error);
        }
    };
    let mut tip = [0u16; 128];
    let brand: Vec<u16> = "clippings".encode_utf16().collect();
    tip[..brand.len()].copy_from_slice(&brand);
    let data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: CALLBACK_MESSAGE,
        hIcon: icon,
        szTip: tip,
        ..Default::default()
    };
    if !unsafe { Shell_NotifyIconW(NIM_ADD, &data) }.as_bool() {
        let _ = unsafe { DestroyIcon(icon) };
        let _ = unsafe { DestroyWindow(window) };
        unsafe {
            drop(Arc::from_raw(context_ptr));
        }
        return Err("Windows could not add the clippings notification-area icon".into());
    }
    Ok((thread_id, window, icon, data, context_ptr))
}

unsafe extern "system" fn tray_window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{CREATESTRUCTW, DefWindowProcW};
    if message == WM_NCCREATE {
        let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        unsafe {
            SetWindowLongPtrW(window, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        return windows::Win32::Foundation::LRESULT(1);
    }
    let pointer = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *const TrayContext;
    if !pointer.is_null() {
        let context = unsafe { &*pointer };
        match message {
            crate::runtime_health::PING => {
                crate::runtime_health::acknowledge_ping(crate::runtime_health::Loop::Tray);
                return windows::Win32::Foundation::LRESULT(0);
            }
            WM_SETTINGCHANGE => {
                if context.theme.update_system(ThemeMode::System.resolve()) {
                    crate::tray_menu::refresh(&context.popup);
                    let command = crate::runtime_health::command(
                        "tray",
                        TrayAction::SystemThemeChanged(context.theme.resolved()),
                    );
                    crate::runtime_health::dispatch(&context.events, "tray", command);
                }
            }
            _ => {}
        }
    }
    if message == CALLBACK_MESSAGE {
        let pointer = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *const TrayContext;
        if pointer.is_null() {
            return windows::Win32::Foundation::LRESULT(0);
        }
        let context = unsafe { &*pointer };
        if let Some(action) = tray_click_action(lparam.0 as u32) {
            let command = crate::runtime_health::command("tray", action);
            crate::runtime_health::dispatch(&context.events, "tray", command);
            return windows::Win32::Foundation::LRESULT(0);
        }
        if lparam.0 as u32 == WM_RBUTTONUP {
            unsafe {
                show_tray_menu(window, context);
            }
            return windows::Win32::Foundation::LRESULT(0);
        }
    }
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

unsafe fn show_tray_menu(window: HWND, context: &TrayContext) {
    if context.popup.load(Ordering::Acquire) != 0 {
        return;
    }
    let selected = unsafe {
        crate::tray_menu::show(
            window,
            &context.theme,
            context.capturing.load(Ordering::Relaxed),
            &context.popup,
        )
    }
    .unwrap_or(0);
    let action = match selected {
        CMD_SHOW => Some(TrayAction::ShowHide),
        CMD_CAPTURE => Some(TrayAction::ToggleCapture),
        CMD_SAVE => Some(TrayAction::SaveReplay),
        CMD_LIBRARY => Some(TrayAction::OpenLibrary),
        CMD_EXIT => Some(TrayAction::Exit),
        _ => None,
    };
    if let Some(action) = action {
        let command = crate::runtime_health::command("tray", action);
        crate::runtime_health::trace(command.id, "tray", &format!("{action:?}"), "menu_returned");
        crate::runtime_health::dispatch(&context.events, "tray", command);
    }
}

fn make_clippings_icon() -> Result<windows::Win32::UI::WindowsAndMessaging::HICON, String> {
    unsafe {
        CreateIconFromResourceEx(
            include_bytes!("../assets/clippings-tray.png"),
            true,
            0x0003_0000,
            32,
            32,
            LR_DEFAULTCOLOR,
        )
    }
    .map_err(|error| format!("Could not create clippings tray icon: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn left_click_always_shows_and_right_click_keeps_menu() {
        assert_eq!(tray_click_action(WM_LBUTTONUP), Some(TrayAction::Show));
        assert_eq!(tray_click_action(WM_LBUTTONDBLCLK), Some(TrayAction::Show));
        assert_eq!(tray_click_action(WM_RBUTTONUP), None);
    }
    #[test]
    fn tray_actions_are_stable_and_distinct() {
        assert_ne!(CMD_SHOW, CMD_CAPTURE);
        assert_ne!(CMD_SAVE, CMD_LIBRARY);
        assert_ne!(CMD_LIBRARY, CMD_EXIT);
    }

    #[test]
    fn close_hides_only_when_tray_exists_and_menu_tracks_capture_state() {
        assert_eq!(close_disposition(true), CloseDisposition::HideToTray);
        assert_eq!(close_disposition(false), CloseDisposition::Quit);
        assert_eq!(capture_menu_label(false), "Start capture");
        assert_eq!(capture_menu_label(true), "Stop capture");
    }
}
