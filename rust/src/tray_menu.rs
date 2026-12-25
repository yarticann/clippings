//! A borderless Win32 popup. Windows' native menu frame is not owner-drawn.
use crate::{palette, theme::ThemeState};
use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, Ordering};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, ReleaseCapture, SetCapture, SetFocus,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PCWSTR;

const CLASS: &str = "clippings.tray.popup\0";
const IDS: [usize; 5] = [1, 2, 3, 4, 5];

#[link(name = "user32")]
unsafe extern "system" {
    fn GetDpiForWindow(hwnd: HWND) -> u32;
    fn GetDpiForSystem() -> u32;
}
#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmSetWindowAttribute(hwnd: HWND, attribute: u32, value: *const c_void, size: u32) -> i32;
}

fn label(index: usize, capturing: bool) -> &'static str {
    match index {
        0 => "Show/hide window",
        1 => crate::tray::capture_menu_label(capturing),
        2 => "Save replay",
        3 => "Open Library",
        4 => "Exit",
        _ => "",
    }
}

fn colorref(rgb: u32) -> COLORREF {
    COLORREF(((rgb & 0xff) << 16) | (rgb & 0xff00) | ((rgb >> 16) & 0xff))
}

#[derive(Clone, Copy)]
struct Layout {
    width: i32,
    height: i32,
    row: i32,
    pad: i32,
    gap: i32,
    radius: i32,
}
impl Layout {
    fn new(dpi: u32) -> Self {
        let scale = |n: i32| ((n as i64 * i64::from(dpi.max(96)) + 48) / 96) as i32;
        let (row, pad, gap) = (scale(28), scale(5), scale(7));
        Self {
            width: scale(190),
            height: 2 * pad + 5 * row + gap,
            row,
            pad,
            gap,
            radius: scale(8),
        }
    }
    fn rect(self, index: usize) -> RECT {
        let top = self.pad + index as i32 * self.row + if index == 4 { self.gap } else { 0 };
        RECT {
            left: self.pad,
            right: self.width - self.pad,
            top,
            bottom: top + self.row,
        }
    }
    fn hit(self, x: i32, y: i32) -> Option<usize> {
        (0..5).find(|&i| {
            let r = self.rect(i);
            x >= r.left && x < r.right && y >= r.top && y < r.bottom
        })
    }
}

struct Popup {
    layout: Cell<Layout>,
    selected: Cell<Option<usize>>,
    pressed: Cell<Option<usize>>,
    result: Cell<Option<usize>>,
    theme: *const ThemeState,
    capturing: bool,
    font: Cell<HFONT>,
}

unsafe fn rounded(dc: HDC, rect: RECT, radius: i32, color: u32, border: Option<u32>) {
    let brush = unsafe { CreateSolidBrush(colorref(color)) };
    if brush.is_invalid() {
        return;
    }
    let pen = border.map(|c| unsafe { CreatePen(PS_SOLID, 1, colorref(c)) });
    let old_brush = unsafe { SelectObject(dc, brush.into()) };
    let old_pen =
        unsafe { SelectObject(dc, pen.map_or_else(|| GetStockObject(NULL_PEN), Into::into)) };
    unsafe {
        let _ = RoundRect(
            dc,
            rect.left,
            rect.top,
            rect.right,
            rect.bottom,
            radius,
            radius,
        );
        SelectObject(dc, old_pen);
        SelectObject(dc, old_brush);
        let _ = DeleteObject(brush.into());
        if let Some(pen) = pen {
            let _ = DeleteObject(pen.into());
        }
    }
}

unsafe fn paint(dc: HDC, popup: &Popup) {
    let theme = unsafe { &*popup.theme }.resolved();
    let layout = popup.layout.get();
    let outer = RECT {
        left: 0,
        top: 0,
        right: layout.width,
        bottom: layout.height,
    };
    let surface = palette::color_for(theme, palette::SURFACE);
    let background = unsafe { CreateSolidBrush(colorref(surface)) };
    if !background.is_invalid() {
        unsafe {
            FillRect(dc, &outer, background);
            let _ = DeleteObject(background.into());
        }
    }
    unsafe {
        rounded(
            dc,
            outer,
            layout.radius,
            surface,
            Some(palette::color_for(theme, palette::BORDER_STRONG)),
        )
    };
    for i in 0..5 {
        let mut rect = layout.rect(i);
        if popup.selected.get() == Some(i) {
            unsafe {
                rounded(
                    dc,
                    rect,
                    layout.radius,
                    palette::color_for(theme, palette::SELECTED),
                    None,
                )
            };
        }
        rect.left += layout.pad + 4;
        let mut text: Vec<u16> = label(i, popup.capturing).encode_utf16().collect();
        unsafe {
            let old_mode = SetBkMode(dc, TRANSPARENT);
            let old_color = SetTextColor(dc, colorref(palette::color_for(theme, palette::TEXT)));
            let font = popup.font.get();
            let old_font = SelectObject(
                dc,
                if font.is_invalid() {
                    GetStockObject(DEFAULT_GUI_FONT)
                } else {
                    font.into()
                },
            );
            DrawTextW(
                dc,
                &mut text,
                &mut rect,
                DT_LEFT | DT_SINGLELINE | DT_VCENTER,
            );
            SelectObject(dc, old_font);
            SetTextColor(dc, old_color);
            SetBkMode(dc, BACKGROUND_MODE(old_mode as u32));
        }
    }
    let y = layout.rect(4).top - layout.gap / 2;
    let line = RECT {
        left: layout.pad * 2,
        right: layout.width - layout.pad * 2,
        top: y,
        bottom: y + 1,
    };
    let brush = unsafe { CreateSolidBrush(colorref(palette::color_for(theme, palette::BORDER))) };
    if !brush.is_invalid() {
        unsafe {
            FillRect(dc, &line, brush);
            let _ = DeleteObject(brush.into());
        }
    }
}

fn point_from_lparam(lparam: LPARAM) -> (i32, i32) {
    (
        (lparam.0 as u16 as i16) as i32,
        ((lparam.0 >> 16) as u16 as i16) as i32,
    )
}

fn next_selection(current: Option<usize>, forward: bool) -> usize {
    match (current, forward) {
        (None, true) => 0,
        (None, false) => 4,
        (Some(i), true) => (i + 1) % 5,
        (Some(i), false) => (i + 4) % 5,
    }
}

unsafe extern "system" fn popup_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::LRESULT;
    if msg == WM_NCCREATE {
        let create = unsafe { &*(l.0 as *const CREATESTRUCTW) };
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        return LRESULT(1);
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Popup;
    if let Some(popup) = unsafe { ptr.as_ref() } {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = unsafe { BeginPaint(hwnd, &mut ps) };
                unsafe {
                    paint(dc, popup);
                    let _ = EndPaint(hwnd, &ps);
                }
                return LRESULT(0);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_MOUSEMOVE => {
                let (x, y) = point_from_lparam(l);
                let selection = popup.layout.get().hit(x, y);
                if popup.selected.replace(selection) != selection {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                let (x, y) = point_from_lparam(l);
                let hit = popup.layout.get().hit(x, y);
                popup.pressed.set(hit);
                // Captured clicks outside the popup dismiss it.
                if x < 0 || y < 0 || x >= popup.layout.get().width || y >= popup.layout.get().height
                {
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                let (x, y) = point_from_lparam(l);
                let hit = popup.layout.get().hit(x, y);
                if hit.is_some() && hit == popup.pressed.get() {
                    popup.result.set(hit);
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                return LRESULT(0);
            }
            WM_RBUTTONDOWN | WM_KILLFOCUS | WM_CANCELMODE | WM_CLOSE => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return LRESULT(0);
            }
            WM_KEYDOWN => {
                let key = w.0 as u32;
                match key {
                    0x1b => unsafe {
                        let _ = DestroyWindow(hwnd);
                    },
                    0x26 | 0x28 | 0x24 | 0x23 => {
                        let selection = match key {
                            0x24 => 0,
                            0x23 => 4,
                            _ => next_selection(popup.selected.get(), key == 0x28),
                        };
                        popup.selected.set(Some(selection));
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    0x0d | 0x20 => {
                        if popup.selected.get().is_some() {
                            popup.result.set(popup.selected.get());
                            unsafe {
                                let _ = DestroyWindow(hwnd);
                            }
                        }
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_NCDESTROY => unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                use windows::Win32::System::Threading::GetCurrentThreadId;
                let _ = PostThreadMessageW(GetCurrentThreadId(), WM_NULL, WPARAM(0), LPARAM(0));
            },
            _ => {}
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

/// Run a short modal message loop on the existing tray thread.
pub unsafe fn show(
    owner: HWND,
    theme: &ThemeState,
    capturing: bool,
    active: &AtomicIsize,
) -> Option<usize> {
    let class: Vec<u16> = CLASS.encode_utf16().collect();
    let wc = WNDCLASSW {
        lpfnWndProc: Some(popup_proc),
        lpszClassName: PCWSTR(class.as_ptr()),
        ..Default::default()
    };
    // Re-registering the same class returns ERROR_CLASS_ALREADY_EXISTS.
    if unsafe { RegisterClassW(&wc) } == 0 {
        let error = unsafe { windows::Win32::Foundation::GetLastError() };
        if error != windows::Win32::Foundation::ERROR_CLASS_ALREADY_EXISTS {
            return None;
        }
    }
    let mut point = POINT::default();
    if unsafe { GetCursorPos(&mut point) }.is_err() {
        return None;
    }
    let popup = Box::new(Popup {
        layout: Cell::new(Layout::new(96)),
        selected: Cell::new(None),
        pressed: Cell::new(None),
        result: Cell::new(None),
        theme,
        capturing,
        font: Cell::new(HFONT::default()),
    });
    unsafe {
        let _ = SetForegroundWindow(owner);
    }
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            PCWSTR(class.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            point.x,
            point.y,
            1,
            1,
            Some(owner),
            None,
            None,
            Some((&*popup as *const Popup).cast::<c_void>()),
        )
    }
    .ok()?;
    active.store(hwnd.0 as isize, Ordering::Release);
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let layout = Layout::new(dpi);
    popup.layout.set(layout);
    let mut metrics = NONCLIENTMETRICSW {
        cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32,
        ..Default::default()
    };
    if unsafe {
        SystemParametersInfoW(
            SPI_GETNONCLIENTMETRICS,
            metrics.cbSize,
            Some((&mut metrics as *mut NONCLIENTMETRICSW).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .is_ok()
    {
        let system_dpi = unsafe { GetDpiForSystem() }.max(1) as i32;
        metrics.lfMenuFont.lfHeight = metrics.lfMenuFont.lfHeight * dpi as i32 / system_dpi;
        metrics.lfMenuFont.lfWidth = metrics.lfMenuFont.lfWidth * dpi as i32 / system_dpi;
        popup
            .font
            .set(unsafe { CreateFontIndirectW(&metrics.lfMenuFont) });
    }
    // Suppress any DWM border on Windows versions that support this attribute.
    let no_border = 0xffff_fffeu32;
    unsafe {
        DwmSetWindowAttribute(hwnd, 34, (&no_border as *const u32).cast(), 4);
    }
    let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        let work = info.rcWork;
        point.x = point
            .x
            .clamp(work.left, (work.right - layout.width).max(work.left));
        if point.y + layout.height > work.bottom {
            point.y -= layout.height;
        }
        point.y = point
            .y
            .clamp(work.top, (work.bottom - layout.height).max(work.top));
    }
    unsafe {
        let region = CreateRoundRectRgn(
            0,
            0,
            layout.width + 1,
            layout.height + 1,
            layout.radius,
            layout.radius,
        );
        if !region.is_invalid() && SetWindowRgn(hwnd, Some(region), false) == 0 {
            let _ = DeleteObject(region.into());
        }
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            point.x,
            point.y,
            layout.width,
            layout.height,
            SWP_NOACTIVATE,
        );
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        if IsWindow(Some(hwnd)).as_bool() {
            SetCapture(hwnd);
        }
    }
    let mut message = MSG::default();
    while unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        let got = unsafe { GetMessageW(&mut message, None, 0, 0) };
        if got.0 <= 0 {
            unsafe {
                let _ = DestroyWindow(hwnd);
                if got.0 == 0 {
                    PostQuitMessage(message.wParam.0 as i32);
                }
            }
            break;
        }
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    active.store(0, Ordering::Release);
    if unsafe { GetCapture() } == hwnd {
        unsafe {
            let _ = ReleaseCapture();
        }
    }
    if !popup.font.get().is_invalid() {
        unsafe {
            let _ = DeleteObject(popup.font.get().into());
        }
    }
    popup.result.get().map(|index| IDS[index])
}

pub fn refresh(active: &AtomicIsize) {
    let raw = active.load(Ordering::Acquire);
    if raw != 0 {
        unsafe {
            let _ = InvalidateRect(Some(HWND(raw as *mut c_void)), None, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn layout_scales_and_separator_is_not_clickable() {
        for dpi in [96, 144, 192] {
            let l = Layout::new(dpi);
            for i in 0..5 {
                let r = l.rect(i);
                assert_eq!(l.hit(r.left + 1, r.top + 1), Some(i));
            }
            assert_eq!(l.hit(l.pad + 1, l.rect(4).top - 1), None);
            assert_eq!(l.hit(-1, 0), None);
        }
        assert!(Layout::new(144).width > Layout::new(96).width);
    }
    #[test]
    fn keyboard_wraps_and_labels_track_capture() {
        assert_eq!(next_selection(None, false), 4);
        assert_eq!(next_selection(Some(4), true), 0);
        assert_eq!(next_selection(Some(0), false), 4);
        assert_eq!(label(1, true), "Stop capture");
        assert_eq!(label(1, false), "Start capture");
        assert_eq!(colorref(0x123456).0, 0x563412);
    }
}
