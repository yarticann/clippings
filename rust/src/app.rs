use crate::palette;
use crate::text_field::TextField;
use crate::theme::{ResolvedTheme, ThemeMode};
use crate::window_visibility;
use futures::StreamExt;
use gpui::PathPromptOptions;
use gpui::SystemNotification;
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyWindowHandle, App, AppContext, Bounds, Context, Div, InteractiveElement, IntoElement,
    ParentElement, QuitMode, Render, StatefulInteractiveElement, Styled, TaskExt, TitlebarOptions,
    Window, WindowBounds, WindowOptions, div, px, rgb, size,
};
use gpui_platform::application;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::capture::ffmpeg_d3d11::FfmpegD3d11Worker;
use crate::diagnostics_history::{self, Entry as DiagnosticEntry, Severity as DiagnosticSeverity};
use crate::hotkeys::{HotkeyEvent, HotkeyManager};
use crate::icons::{self, Icon};
use crate::library::{self, Clip, ScanReport};
use crate::replay::audio_capture::CaptureKind;
use crate::replay::audio_devices::{AudioEndpointInfo, enumerate_audio_endpoints};
use crate::replay::session::ReplaySession;
use crate::settings::{CaptureResolution, HotkeyAction, PlaybackDeviceSetting, Settings};
use crate::tray::{TrayAction, TrayManager};

mod dialog_keys;
mod scrollbar;
mod trim_model;
mod trim_ui;
mod window_layout;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Library,
    Pins,
    Settings,
    Diagnostics,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CapturePhase {
    Stopped,
    Initializing,
    Active,
    Failed,
}

impl CapturePhase {
    fn observe_worker_status(&mut self, status: &str) {
        if status.starts_with("Capture active") {
            *self = Self::Active;
        } else if status.starts_with("Capture error:") {
            *self = Self::Failed;
        } else if status == "Capture stopped" {
            *self = Self::Stopped;
        }
    }
}

fn can_start_capture(worker_present: bool, running: bool) -> bool {
    !worker_present && !running
}

#[derive(Clone, Copy)]
enum SettingControl {
    Resolution,
    NvencPreset,
    AccentColor,
    Theme,
    SoundToggle,
}

enum AudioAction {
    TogglePlayback(String),
    AdjustPlaybackVolume(String, i32),
    CycleMicrophone(i32),
    CycleFallbackMicrophone(i32),
    AdjustMicrophoneVolume(i32),
    AdjustFallbackVolume(i32),
    ToggleMonitoring,
    CycleMonitorOutput(i32),
    RefreshDevices,
    UseDefaultMicrophone,
}

#[derive(Clone, Copy)]
enum ClipAction {
    Play,
    Trim,
    TogglePin,
    Rename,
    Duplicate,
    Delete,
    OpenFolder,
}

struct ClipDragVisual(PathBuf);
impl Render for ClipDragVisual {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_2()
            .rounded_md()
            .bg(rgb(palette::color(palette::SURFACE)))
            .text_color(rgb(palette::color(palette::TEXT)))
            .child(
                self.0
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            )
    }
}

#[derive(Clone, Copy)]
enum LifecycleAction {
    ToggleStartup,
    ToggleStartMinimized,
    TogglePortable,
}

#[derive(Clone)]
enum ConfirmAction {
    DeleteClip(PathBuf),
    ClearHistory,
}

fn short_device_id(device_id: &str) -> String {
    let short: String = device_id.chars().take(12).collect();
    if device_id.chars().count() > 12 {
        format!("{short}…")
    } else {
        short
    }
}

struct ClippingsShell {
    page: Page,
    buffer_running: bool,
    capture_phase: CapturePhase,
    capture_status: String,
    capture_worker_status: Option<Arc<Mutex<String>>>,
    replay: Arc<Mutex<ReplaySession>>,
    capture_worker: Option<FfmpegD3d11Worker>,
    settings: Settings,
    resolved_theme: ResolvedTheme,
    displays: Vec<crate::displays::DisplayInfo>,
    display_error: Option<String>,
    capture_selected_display: bool,
    playback_endpoints: Vec<AudioEndpointInfo>,
    microphone_endpoints: Vec<AudioEndpointInfo>,
    audio_devices_loaded: bool,
    audio_devices_error: Option<String>,
    audio_change_notice: Option<String>,
    microphone_monitor: Option<crate::microphone_monitor::MicrophoneMonitor>,
    monitor_settings: Option<crate::settings::AudioSettings>,
    monitor_status: String,
    monitor_generation: u64,
    hotkey_manager: Option<HotkeyManager>,
    tray_manager: Option<TrayManager>,
    lifecycle_status: String,
    hotkey_status: String,
    listening_hotkey: Option<HotkeyAction>,
    hotkey_focus: gpui::FocusHandle,
    hotkey_blur: Option<gpui::Subscription>,
    last_save_at: Option<std::time::Instant>,
    save_in_progress: bool,
    capture_stopping: bool,
    exit_requested: bool,
    window_handle: AnyWindowHandle,
    clips: Vec<Clip>,
    thumbnails: HashMap<PathBuf, Arc<gpui::RenderImage>>,
    thumbnail_generation: u64,
    missing_pins: Vec<PathBuf>,
    library_status: String,
    library_scanning: bool,
    library_scanned: bool,
    library_rescan_pending: bool,
    search_query: String,
    search_field: gpui::Entity<TextField>,
    rename_target: Option<PathBuf>,
    rename_error: Option<String>,
    rename_busy: bool,
    trim_editor: Option<trim_ui::TrimEditor>,
    trim_request: u64,
    rename_field: gpui::Entity<TextField>,
    recording_fields: [gpui::Entity<TextField>; 3],
    recording_change_id: u64,
    recording_pending_apply: bool,
    recording_error: Option<String>,
    recording_success: Option<u64>,
    recording_notice_id: u64,
    clip_sound_active: Option<Arc<crate::clip_sound::PreparedSound>>,
    clip_sound_draft: Option<Arc<crate::clip_sound::PreparedSound>>,
    clip_sound_draft_path: Option<PathBuf>,
    clip_sound_busy: bool,
    clip_sound_request: u64,
    clip_sound_status: String,
    default_clip_sound: Option<Arc<crate::clip_sound::PreparedSound>>,
    default_sound_loading: bool,
    clip_volume_draft: u32,
    volume_dragging: bool,
    volume_bounds: std::rc::Rc<std::cell::Cell<Option<Bounds<gpui::Pixels>>>>,
    volume_focus: gpui::FocusHandle,
    page_scroll: gpui::ScrollHandle,
    scrollbar_drag: Option<f32>,
    library_page_index: usize,
    available_free_bytes: Option<u64>,
    volume_total_bytes: Option<u64>,
    clip_storage_bytes: Option<u64>,
    clip_storage_count: Option<usize>,
    storage_warning: Option<String>,
    diagnostics_entries: Vec<DiagnosticEntry>,
    diagnostics_status: String,
    notification_times: HashMap<String, std::time::Instant>,
    had_capture_failure: bool,
    last_audio_warning: Option<String>,
    pending_confirmation: Option<ConfirmAction>,
}

impl ClippingsShell {
    fn scrollbar_geometry(&self) -> scrollbar::ScrollbarGeometry {
        scrollbar::ScrollbarGeometry::new(
            f32::from(self.page_scroll.bounds().size.height),
            f32::from(self.page_scroll.max_offset().y),
            f32::from(self.page_scroll.offset().y),
        )
    }

    fn move_scrollbar(&mut self, pointer_y: gpui::Pixels, cx: &mut Context<Self>) {
        if let Some(grab) = self.scrollbar_drag {
            let geometry = self.scrollbar_geometry();
            let y = f32::from(pointer_y - self.page_scroll.bounds().top());
            let mut offset = self.page_scroll.offset();
            offset.y = px(geometry.offset_at(y, grab));
            self.page_scroll.set_offset(offset);
            cx.notify();
        }
    }

    fn render_scrollbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let geometry = self.scrollbar_geometry();
        div()
            .id("page-scrollbar")
            .relative()
            .w(px(12.))
            .h_full()
            .flex_none()
            .bg(rgb(palette::color(palette::BACKGROUND)))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|view, event: &gpui::MouseDownEvent, _, cx| {
                    let geometry = view.scrollbar_geometry();
                    if geometry.max_offset > 0.0 {
                        let y = f32::from(event.position.y - view.page_scroll.bounds().top());
                        view.scrollbar_drag = Some(geometry.grab_at(y));
                        view.move_scrollbar(event.position.y, cx);
                    }
                }),
            )
            .child(
                div()
                    .absolute()
                    .right(px(3.))
                    .top(px(geometry.thumb_top))
                    .w(px(6.))
                    .h(px(geometry.thumb_height))
                    .rounded_full()
                    .bg(rgb(palette::color(if self.scrollbar_drag.is_some() {
                        palette::HIGHLIGHT
                    } else {
                        palette::BORDER_STRONG
                    }))),
            )
    }

    fn new(
        settings: Settings,
        hotkey_manager: Option<HotkeyManager>,
        tray_manager: Option<TrayManager>,
        lifecycle_status: String,
        hotkey_status: String,
        window_handle: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_field = cx.new(|cx| TextField::new("Search clips by filename...", cx));
        cx.observe(&search_field, |view: &mut Self, field, cx| {
            let value = field.read(cx).value().to_owned();
            if view.search_query != value {
                view.search_query = value;
                view.library_page_index = 0;
                view.load_visible_thumbnails(cx);
                cx.notify();
            }
        })
        .detach();
        let rename_field = cx.new(|cx| TextField::new("Clip name", cx));
        let recording_fields = [
            (
                "Minutes",
                crate::settings::replay_minutes(settings.replay_duration_seconds),
            ),
            ("FPS", settings.frame_rate.to_string()),
            ("Mbps", settings.video_bitrate_mbps.to_string()),
        ]
        .map(|(placeholder, value)| {
            cx.new(|cx| {
                let mut field = TextField::new(placeholder, cx);
                field.set_text(value, cx);
                field
            })
        });
        for field in &recording_fields {
            cx.observe(field, |view: &mut Self, _, cx| {
                view.recording_change_id = view.recording_change_id.wrapping_add(1);
                let change_id = view.recording_change_id;
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(650))
                        .await;
                    let _ = this.update(cx, |view, cx| {
                        if view.recording_change_id == change_id {
                            view.apply_recording_settings(cx);
                        }
                    });
                })
                .detach();
            })
            .detach();
        }
        let resolved_theme = settings.theme.resolve();
        let (displays, display_error) = match crate::displays::enumerate() {
            Ok(displays) => (displays, None),
            Err(error) => (Vec::new(), Some(error)),
        };
        let clip_sound_draft_path = settings.clip_sound_path.clone();
        let clip_volume_draft = settings.clip_sound_volume;
        let mut shell = Self {
            page: Page::Library,
            buffer_running: false,
            capture_phase: CapturePhase::Stopped,
            capture_status: "Capture stopped".into(),
            capture_worker_status: None,
            replay: Arc::new(Mutex::new(ReplaySession::new(
                i64::from(settings.replay_duration_seconds) * 1_000_000,
                2 * 1024 * 1024 * 1024usize,
            ))),
            capture_worker: None,
            settings,
            resolved_theme,
            displays,
            display_error,
            capture_selected_display: false,
            playback_endpoints: Vec::new(),
            microphone_endpoints: Vec::new(),
            audio_devices_loaded: false,
            audio_devices_error: None,
            audio_change_notice: None,
            microphone_monitor: None,
            monitor_settings: None,
            monitor_status: String::new(),
            monitor_generation: 0,
            hotkey_manager,
            tray_manager,
            lifecycle_status,
            hotkey_status,
            listening_hotkey: None,
            hotkey_focus: cx.focus_handle(),
            hotkey_blur: None,
            last_save_at: None,
            save_in_progress: false,
            capture_stopping: false,
            exit_requested: false,
            window_handle,
            clips: Vec::new(),
            thumbnails: HashMap::new(),
            thumbnail_generation: 0,
            missing_pins: Vec::new(),
            library_status: "Scanning saved clips…".into(),
            library_scanning: false,
            library_scanned: false,
            library_rescan_pending: false,
            search_query: String::new(),
            search_field,
            rename_target: None,
            rename_error: None,
            rename_busy: false,
            trim_editor: None,
            trim_request: 0,
            rename_field,
            recording_fields,
            recording_change_id: 0,
            recording_pending_apply: false,
            recording_error: None,
            recording_success: None,
            recording_notice_id: 0,
            clip_sound_active: None,
            clip_sound_draft: None,
            clip_sound_draft_path,
            clip_sound_busy: false,
            clip_sound_request: 0,
            clip_sound_status: String::new(),
            default_clip_sound: None,
            default_sound_loading: false,
            clip_volume_draft,
            volume_dragging: false,
            volume_bounds: Default::default(),
            volume_focus: cx.focus_handle(),
            page_scroll: gpui::ScrollHandle::new(),
            scrollbar_drag: None,
            library_page_index: 0,
            available_free_bytes: None,
            volume_total_bytes: None,
            clip_storage_bytes: None,
            clip_storage_count: None,
            storage_warning: None,
            diagnostics_entries: Vec::new(),
            diagnostics_status: String::new(),
            notification_times: HashMap::new(),
            had_capture_failure: false,
            last_audio_warning: None,
            pending_confirmation: None,
        };
        if crate::paths::PathPolicy::portable_mode_enabled()
            && shell.settings.clip_directory.is_none()
        {
            if let Err(error) = shell
                .settings
                .path_policy()
                .and_then(|paths| paths.ensure_clip_directory())
            {
                shell.lifecycle_status = error;
            }
        }
        if let Ok(paths) = shell.settings.path_policy() {
            match diagnostics_history::read(&paths) {
                Ok(entries) => shell.diagnostics_entries = entries,
                Err(error) => shell.diagnostics_status = error,
            }
        }
        if !shell.lifecycle_status.is_empty() {
            if crate::paths::PathPolicy::portable_mode_enabled()
                && shell.settings.clip_directory.is_none()
            {
                if let Err(error) = shell
                    .settings
                    .path_policy()
                    .and_then(|paths| paths.ensure_clip_directory())
                {
                    shell.lifecycle_status = error;
                }
            }
            if let Ok(paths) = shell.settings.path_policy() {
                let _ = diagnostics_history::record(
                    &paths,
                    DiagnosticSeverity::Warning,
                    shell.lifecycle_status.clone(),
                );
                shell.diagnostics_entries = diagnostics_history::read(&paths).unwrap_or_default();
            }
        }
        shell.sync_microphone_monitor(cx);
        shell
    }

    fn nav_button(
        &self,
        glyph: &'static str,
        page: Page,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let active = self.page == page;
        let accent = palette::accent(self.settings.accent_color.rgb());
        div()
            .id(glyph)
            .w(px(42.))
            .h(px(42.))
            .rounded_lg()
            .when(active, |element| {
                element.bg(rgb(palette::accent(self.settings.accent_color.rgb())))
            })
            .text_color(if active {
                rgb(palette::color(palette::LAVENDER))
            } else {
                rgb(palette::color(palette::SUBTLE))
            })
            .text_lg()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |style| {
                style.bg(if active {
                    rgb(accent)
                } else {
                    rgb(palette::color(palette::RAISED))
                })
            })
            .on_click(cx.listener(move |view, _, _, cx| {
                if view.page != page {
                    view.page_scroll = gpui::ScrollHandle::new();
                }
                view.page = page;
                view.load_visible_thumbnails(cx);
                if page == Page::Settings {
                    view.refresh_audio_devices();
                    view.refresh_displays();
                }
                if page == Page::Library {
                    if !view.library_scanned && !view.library_scanning {
                        view.refresh_library(cx);
                    }
                }
                if page == Page::Diagnostics {
                    view.refresh_diagnostics(cx);
                }
                cx.notify();
            }))
            .child(icons::icon(
                match page {
                    Page::Library => Icon::Library,
                    Page::Pins => Icon::Pin,
                    Page::Settings => Icon::Settings,
                    Page::Diagnostics => Icon::Diagnostics,
                },
                21.,
                if active {
                    palette::LAVENDER
                } else {
                    palette::TEXT
                },
            ))
    }

    fn save_replay(&mut self, cx: &mut Context<Self>) {
        let now = std::time::Instant::now();
        if self.exit_requested
            || self.save_in_progress
            || self
                .last_save_at
                .is_some_and(|last| now.duration_since(last) < Duration::from_millis(900))
        {
            return;
        }
        self.save_in_progress = true;
        // Give immediate feedback as soon as the save hotkey is accepted.
        // Export runs asynchronously; do not make the user wait for MP4 encoding.
        self.record_event(
            DiagnosticSeverity::Info,
            "Replay clip save requested.",
            Some((
                "export-success",
                "clippings · saving clip",
                "Your replay clip is being saved.",
            )),
            cx,
        );
        let settings = self.settings.clone();
        let replay = Arc::clone(&self.replay);
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move {
                let _health = crate::runtime_health::WorkerGuard::enter(crate::runtime_health::Loop::Export);

            (|| -> Result<(PathBuf, usize, crate::replay::session::VideoCadence), String> {
                let paths = settings.path_policy()?;
                paths.ensure_clip_directory()?;
                let output_dir = paths.clip_directory();
                let stamp = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                let (snapshot, replay_stats) = {
                    let lock_start = std::time::Instant::now();
                    let locked = replay.lock();
                    crate::runtime_health::lock_wait(crate::runtime_health::Loop::Export, lock_start.elapsed());
                    let session = locked
                        .map_err(|_| "Replay session lock was poisoned".to_string())?;
                    let stats = session.stats();
                    let snapshot = session.snapshot_last(
                        i64::from(settings.replay_duration_seconds) * 1_000_000,
                    )?;
                    (snapshot, stats)
                };
                let available = paths.available_free_bytes()?;
                let estimated = (u64::from(settings.video_bitrate_mbps)
                    .saturating_mul(1_000_000)
                    .saturating_mul(u64::try_from(replay_stats.duration_us.max(0)).unwrap_or(0))
                    / 8_000_000)
                    .max(replay_stats.bytes as u64)
                    .saturating_mul(11)
                    / 10;
                if available < estimated {
                    return Err(format!(
                        "Not enough free space in {} ({} available; about {} needed). Choose another clip folder or free space.",
                        output_dir.display(),
                        format_size(available),
                        format_size(estimated)
                    ));
                }
                let path = output_dir.join(snapshot.session_id().clip_filename(stamp));
                let cadence = snapshot.video_cadence();
                crate::runtime_health::progress(crate::runtime_health::Loop::Export);
                let count = snapshot.write_mp4(&path)?;
                Ok((path, count, cadence))
            })()
            }).await;
            let _ = this.update(cx, |view, cx| {
                view.save_in_progress = false;
                view.last_save_at = Some(std::time::Instant::now());
        match result {
            Ok((path, count, cadence)) => {
                view.library_changed(None, Some(path.clone()), cx);
                view.capture_status = format!("Saved {count} packets to {}", path.display());
                view.record_event(
                    DiagnosticSeverity::Info,
                    format!(
                        "Exported clip {} · {} video packets · packet PTS cadence {} · max interval {:.3} ms",
                        path.file_name().unwrap_or_default().to_string_lossy(),
                        cadence.packets,
                        cadence.timestamp_fps.map_or_else(|| "unavailable".into(), |fps| format!("{fps:.2} FPS")),
                        cadence.max_interval_us as f64 / 1000.0
                    ),
                    None,
                    cx,
                );
            }
            Err(error) => {
                view.capture_status = format!("Save failed: {error}");
                view.record_event(
                    DiagnosticSeverity::Error,
                    format!("Export failed: {error}"),
                    Some(("export-failure", "clippings · export failed", &error)),
                    cx,
                );
            }
        }

                if view.recording_pending_apply {
                    view.recording_pending_apply = false;
                    view.apply_recording_settings(cx);
                }
                view.finish_exit_if_ready(cx);
                cx.notify();
            });
        }).detach();
    }

    fn record_event(
        &mut self,
        severity: DiagnosticSeverity,
        description: impl Into<String>,
        notification: Option<(&str, &str, &str)>,
        cx: &mut Context<Self>,
    ) {
        let description = description.into();
        if let Some((key, title, body)) = notification {
            let category_enabled = self.settings.notifications_enabled
                && match key {
                    "export-success" => self.settings.notify_clip_saved,
                    "buffer-state" => self.settings.notify_buffer_state,
                    "export-failure" | "capture-failure" | "capture-preference" => {
                        self.settings.notify_errors
                    }
                    "capture-recovered" => self.settings.notify_recovery,
                    _ => true,
                };
            let now = std::time::Instant::now();
            let allowed = category_enabled
                && self.notification_times.get(key).is_none_or(|previous| {
                    now.duration_since(*previous) >= Duration::from_millis(850)
                });
            if allowed {
                self.notification_times.insert(key.to_owned(), now);
                self.notification_times
                    .retain(|_, at| now.duration_since(*at) < Duration::from_secs(60));
                cx.show_system_notification(SystemNotification {
                    tag: format!("clippings-{key}").into(),
                    title: title.into(),
                    body: body.into(),
                    actions: Vec::new(),
                });
                if self.settings.sound_effects_enabled {
                    if key == "export-success" {
                        let volume = self.settings.clip_sound_volume;
                        if self.settings.clip_sound_enabled && volume > 0 {
                            let result = if self.settings.clip_sound_path.is_some() {
                                self.clip_sound_active.as_ref()
                                    .ok_or_else(|| "Configured clip sound is unavailable. Browse to the file in Settings.".to_string())
                                    .and_then(|sound| sound.play_at_volume(volume))
                            } else if volume == 100 {
                                unsafe {
                                    let _ = windows::Win32::System::Diagnostics::Debug::MessageBeep(
                                        windows::Win32::UI::WindowsAndMessaging::MB_ICONASTERISK,
                                    );
                                }
                                Ok(())
                            } else {
                                self.default_clip_sound.as_ref()
                                    .ok_or_else(|| "Windows information sound is unavailable for volume adjustment.".to_string())
                                    .and_then(|sound| sound.play_at_volume(volume))
                            };
                            if let Err(error) = result {
                                self.clip_sound_status = error.clone();
                                let _ = self.settings.path_policy().and_then(|paths| {
                                    diagnostics_history::record(
                                        &paths,
                                        DiagnosticSeverity::Warning,
                                        &error,
                                    )
                                });
                            }
                        }
                        cx.notify();
                        return;
                    }
                    let tone = if severity == DiagnosticSeverity::Error {
                        windows::Win32::UI::WindowsAndMessaging::MB_ICONERROR
                    } else {
                        windows::Win32::UI::WindowsAndMessaging::MB_ICONASTERISK
                    };
                    let _ =
                        unsafe { windows::Win32::System::Diagnostics::Debug::MessageBeep(tone) };
                }
            }
        }
        if let Ok(paths) = self.settings.path_policy() {
            if let Err(error) = diagnostics_history::record(&paths, severity, description) {
                self.diagnostics_status = error;
            }
            match diagnostics_history::read(&paths) {
                Ok(entries) => self.diagnostics_entries = entries,
                Err(error) => self.diagnostics_status = error,
            }
        } else {
            self.diagnostics_status =
                "Diagnostics folder is unavailable for the current storage mode".into();
        }
        cx.notify();
    }

    fn refresh_diagnostics(&mut self, cx: &mut Context<Self>) {
        let result = self
            .settings
            .path_policy()
            .and_then(|paths| diagnostics_history::read(&paths));
        match result {
            Ok(entries) => {
                self.diagnostics_entries = entries;
                self.diagnostics_status.clear();
            }
            Err(error) => self.diagnostics_status = error,
        }
        cx.notify();
    }

    fn open_diagnostics_folder(&mut self, cx: &mut Context<Self>) {
        match self
            .settings
            .path_policy()
            .and_then(|paths| diagnostics_history::open_folder(&paths))
        {
            Ok(()) => self.diagnostics_status = "Opened the diagnostics folder".into(),
            Err(error) => self.diagnostics_status = error,
        }
        cx.notify();
    }

    fn clear_diagnostics_history(&mut self, cx: &mut Context<Self>) {
        self.pending_confirmation = Some(ConfirmAction::ClearHistory);
        cx.notify();
    }

    fn cancel_confirmation(&mut self, cx: &mut Context<Self>) {
        self.pending_confirmation = None;
        cx.notify();
    }

    fn confirm_pending_action(&mut self, cx: &mut Context<Self>) {
        let Some(action) = self.pending_confirmation.take() else {
            return;
        };
        cx.notify();
        match action {
            ConfirmAction::DeleteClip(path) => {
                let removed = path.clone();
                let paths = self.settings.path_policy();
                cx.spawn(async move |this, cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            library::delete_clip(&path)?;
                            let paths = paths?;
                            library::unpin_path(&paths, &path)?;
                            Ok::<(), String>(())
                        })
                        .await;
                    this.update(cx, |view, cx| {
                        let deleted = result.is_ok() || !removed.exists();
                        view.library_status =
                            result.map_or_else(|error| error, |_| "Clip deleted".into());
                        if deleted {
                            view.library_changed(Some(removed), None, cx);
                        }
                    })
                    .ok();
                })
                .detach();
            }
            ConfirmAction::ClearHistory => {
                match self
                    .settings
                    .path_policy()
                    .and_then(|paths| diagnostics_history::clear(&paths))
                {
                    Ok(()) => {
                        self.diagnostics_entries.clear();
                        self.diagnostics_status =
                            "Application history cleared. Recording session diagnostics were kept."
                                .into();
                    }
                    Err(error) => self.diagnostics_status = error,
                }
            }
        }
        cx.notify();
    }

    fn refresh_library(&mut self, cx: &mut Context<Self>) {
        if self.library_scanning {
            self.library_rescan_pending = true;
            return;
        }
        let paths = match self.settings.path_policy() {
            Ok(paths) => paths,
            Err(error) => {
                self.library_status = error;
                cx.notify();
                return;
            }
        };
        self.library_scanning = true;
        self.library_page_index = 0;
        self.library_status = "Scanning saved clips…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let report = cx
                .background_executor()
                .spawn(async move {
                    let _health = crate::runtime_health::WorkerGuard::enter(
                        crate::runtime_health::Loop::Library,
                    );
                    library::scan(&paths)
                })
                .await;
            this.update(cx, |view, cx| {
                view.library_status = format_scan_status(&report);
                view.storage_warning = report.directory_warning.clone().or_else(|| {
                    (report.errors > 0).then(|| {
                        format!(
                            "Storage scan was incomplete ({} errors). Clip totals are unavailable.",
                            report.errors
                        )
                    })
                });
                view.library_scanning = false;
                view.library_scanned = true;
                view.clips = report.clips;
                view.thumbnails.clear();
                view.load_visible_thumbnails(cx);
                view.missing_pins = report.missing_pins;
                view.available_free_bytes = report.available_free_bytes;
                view.volume_total_bytes = report.volume_total_bytes;
                view.clip_storage_bytes = report.clip_bytes;
                view.clip_storage_count = report.clip_count;
                if view.library_rescan_pending {
                    view.library_rescan_pending = false;
                    view.refresh_library(cx);
                } else {
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn library_changed(
        &mut self,
        old: Option<PathBuf>,
        new: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if self.library_scanning {
            self.library_rescan_pending = true;
            return;
        }
        let pinned = old
            .as_ref()
            .and_then(|p| self.clips.iter().find(|c| c.path == *p))
            .is_some_and(|c| c.pinned);
        cx.spawn(async move |this, cx| {
            let entry = if let Some(path) = new.clone() {
                cx.background_executor()
                    .spawn(async move { library::entry(&path, pinned) })
                    .await
                    .map(Some)
            } else {
                Ok(None)
            };
            let _ = this.update(cx, |view, cx| {
                match entry {
                    Ok(entry) => {
                        for path in old.iter().chain(new.iter()) {
                            view.thumbnails.remove(path);
                        }
                        let (removed, added, count_removed, count_added) =
                            library::update_entries(&mut view.clips, old.as_deref(), entry);
                        view.clip_storage_bytes = view
                            .clip_storage_bytes
                            .map(|n| n.saturating_sub(removed).saturating_add(added));
                        view.clip_storage_count = view
                            .clip_storage_count
                            .map(|n| n.saturating_sub(count_removed).saturating_add(count_added));
                        view.load_visible_thumbnails(cx);
                    }
                    Err(error) => view.library_status = error,
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn choose_clip_directory(&mut self, cx: &mut Context<Self>) {
        if self.buffer_running {
            self.capture_status = "Stop capture before changing the clip folder".into();
            cx.notify();
            return;
        }
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose where new clips will be saved".into()),
        });
        cx.spawn(async move |this, cx| {
            let selected = match receiver.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Ok(None)) => None,
                Ok(Err(error)) => {
                    this.update(cx, |view, cx| {
                        view.library_status = format!("Could not choose clip folder: {error}");
                        cx.notify();
                    }).ok();
                    return;
                }
                Err(_) => return,
            };
            let Some(selected) = selected else { return };
            let prepared = cx.background_executor().spawn(async move {
            let paths = crate::paths::PathPolicy::new(Some(&selected))?;
                paths.ensure_clip_directory()?;
                Ok::<_, String>(paths.clip_directory().to_path_buf())
            }).await;
            this.update(cx, |view, cx| {
                if view.buffer_running {
                    view.library_status = "Capture started; clip folder was not changed".into();
                } else {
                    match prepared {
                        Ok(directory) => {
                            view.settings.clip_directory = Some(directory.clone());
                            match view.settings.save() {
                                Ok(()) => {
                                    view.library_status = format!("Clip folder changed to {}. Existing clips remain in their old folder.", directory.display());
                                    view.record_event(DiagnosticSeverity::Recovery, "Clip storage folder changed; existing clips were left in place", None, cx);
                                    view.refresh_library(cx);
                                    view.refresh_diagnostics(cx);
                                }
                                Err(error) => view.library_status = format!("Could not save clip folder: {error}"),
                            }
                        }
                        Err(error) => view.library_status = format!("Clip folder unavailable: {error}"),
                    }
                }
                cx.notify();
            }).ok();
        }).detach();
    }

    fn reset_clip_directory(&mut self, cx: &mut Context<Self>) {
        if self.buffer_running {
            self.library_status = "Stop capture before changing the clip folder".into();
            cx.notify();
            return;
        }
        let previous = self.settings.clip_directory.clone();
        self.settings.clip_directory = None;
        match self.settings.save() {
            Ok(()) => {
                let default = self
                    .settings
                    .path_policy()
                    .map(|paths| paths.clip_directory().to_path_buf());
                self.library_status = match default {
                    Ok(path) => format!(
                        "Using default clip folder: {}. Existing clips remain in their old folder.",
                        path.display()
                    ),
                    Err(error) => format!("Default clip folder unavailable: {error}"),
                };
                self.refresh_library(cx);
                self.refresh_diagnostics(cx);
            }
            Err(error) => {
                self.settings.clip_directory = previous;
                self.library_status = format!("Could not save clip folder: {error}");
            }
        }
        cx.notify();
    }

    fn set_launch_at_startup(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let executable = match std::env::current_exe() {
            Ok(path) => path,
            Err(error) => {
                self.lifecycle_status = format!("Could not locate clippings.exe: {error}");
                cx.notify();
                return;
            }
        };
        let previous_saved = self.settings.launch_at_startup;
        let previous_registered = crate::startup::is_enabled().unwrap_or(previous_saved);
        match crate::startup::set_enabled(enabled, &executable) {
            Ok(()) => {
                self.settings.launch_at_startup = enabled;
                match self.settings.save() {
                    Ok(()) => {
                        self.lifecycle_status = if enabled {
                            "Launch at Windows startup enabled".into()
                        } else {
                            "Launch at Windows startup disabled".into()
                        }
                    }
                    Err(error) => {
                        let _ = crate::startup::set_enabled(previous_registered, &executable);
                        self.settings.launch_at_startup = previous_saved;
                        self.lifecycle_status = format!("Could not save startup setting: {error}");
                    }
                }
            }
            Err(error) => self.lifecycle_status = error,
        }
        cx.notify();
    }

    fn set_start_minimized(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let previous = self.settings.start_minimized;
        self.settings.start_minimized = enabled;
        self.lifecycle_status = match self.settings.save() {
            Ok(()) => if enabled {
                "Start minimized enabled"
            } else {
                "Start minimized disabled"
            }
            .into(),
            Err(error) => {
                self.settings.start_minimized = previous;
                format!("Could not save Start minimized: {error}")
            }
        };
        cx.notify();
    }

    fn switch_portable_mode(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.buffer_running {
            self.lifecycle_status = "Stop capture before changing storage mode".into();
            cx.notify();
            return;
        }
        match crate::paths::PathPolicy::set_portable_mode(enabled) {
            Ok(()) => {
                self.settings = Settings::load();
                self.sync_recording_fields(cx);
                self.reload_clip_sound(cx);
                self.sync_microphone_monitor(cx);
                self.apply_theme();
                let mut mode_warning = String::new();
                if let Ok(registered) = crate::startup::is_enabled() {
                    self.settings.launch_at_startup = registered;
                    if let Err(error) = self.settings.save() {
                        mode_warning = format!(" Startup preference could not be saved: {error}");
                    }
                }
                self.page = Page::Library;
                if let Some(manager) = &self.hotkey_manager {
                    if let Err(error) = manager.apply(self.settings.hotkeys.clone()) {
                        self.hotkey_status =
                            format!("Could not load shortcuts for this storage mode: {error}");
                    }
                }
                self.replay.lock().ok().map(|mut replay| {
                    replay.set_retention(
                        i64::from(self.settings.replay_duration_seconds) * 1_000_000,
                        2 * 1024 * 1024 * 1024usize,
                    )
                });
                let mode_message = if enabled {
                    "Portable mode is active. Settings and clips use the executable-adjacent data folder; normal settings remain separate."
                } else {
                    "Normal storage mode is active. Portable data remains in the executable-adjacent data folder."
                };
                self.lifecycle_status = format!("{mode_message}{mode_warning}");
                self.refresh_library(cx);
                self.refresh_diagnostics(cx);
            }
            Err(error) => self.lifecycle_status = error,
        }
        cx.notify();
    }

    fn run_clip_action(
        &mut self,
        action: ClipAction,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ClipAction::Trim => self.open_trim_editor(path, cx),
            ClipAction::Play => match library::open_clip(&path) {
                Ok(()) => self.library_status = format!("Opened {}", path.display()),
                Err(error) => self.library_status = error,
            },
            ClipAction::OpenFolder => match library::open_containing_folder(&path) {
                Ok(()) => self.library_status = "Opened clip location".into(),
                Err(error) => self.library_status = error,
            },
            ClipAction::Rename => {
                let name = path
                    .file_stem()
                    .map(|v| v.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.rename_field.update(cx, |field, cx| {
                    field.set_text(name, cx);
                    field.select_all(cx);
                });
                self.rename_target = Some(path);
                self.rename_error = None;
                let focus = self.rename_field.read(cx).focus.clone();
                window.focus(&focus, cx);
            }
            ClipAction::TogglePin => {
                let paths = self.settings.path_policy();
                let selected_path = path.clone();
                cx.spawn(async move |this, cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            let paths = paths?;
                            library::toggle_pin(&paths, &path)
                        })
                        .await;
                    this.update(cx, |view, cx| {
                        match result {
                            Ok(pinned) => {
                                if let Some(clip) = view
                                    .clips
                                    .iter_mut()
                                    .find(|clip| clip.path == selected_path)
                                {
                                    clip.pinned = pinned;
                                }
                                view.missing_pins.retain(|path| path != &selected_path);
                                view.library_status =
                                    if pinned { "Clip pinned" } else { "Pin removed" }.into();
                                if view.library_scanning {
                                    view.library_rescan_pending = true;
                                }
                            }
                            Err(error) => view.library_status = error,
                        }
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            }
            ClipAction::Duplicate => {
                cx.spawn(async move |this, cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move { library::duplicate_clip(&path) })
                        .await;
                    this.update(cx, |view, cx| {
                        if let Ok(path) = &result {
                            view.library_changed(None, Some(path.clone()), cx);
                        }
                        view.library_status = result.map_or_else(
                            |error| error,
                            |path| {
                                format!(
                                    "Created {}",
                                    path.file_name().unwrap_or_default().to_string_lossy()
                                )
                            },
                        );
                    })
                    .ok();
                })
                .detach();
            }
            ClipAction::Delete => {
                self.pending_confirmation = Some(ConfirmAction::DeleteClip(path));
                cx.notify();
            }
        }
        cx.notify();
    }

    fn commit_rename(&mut self, cx: &mut Context<Self>) {
        if self.rename_busy {
            return;
        }
        let Some(source) = self.rename_target.clone() else {
            return;
        };
        let name = self.rename_field.read(cx).value().to_owned();
        if let Err(error) = library::safe_stem(&name) {
            self.rename_error = Some(error);
            cx.notify();
            return;
        }
        self.rename_busy = true;
        self.rename_error = None;
        cx.notify();
        let previous = source.clone();
        let paths = self.settings.path_policy();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let paths = paths?;
                    let target = library::rename_clip(&source, &name)?;
                    let pin_warning = library::update_pin_path(&paths, &source, &target).err();
                    Ok::<_, String>((target, pin_warning))
                })
                .await;
            this.update(cx, |view, cx| {
                view.rename_busy = false;
                if let Err(error) = &result {
                    view.rename_error = Some(error.clone());
                    cx.notify();
                    return;
                }
                view.rename_target = None;
                if let Ok((path, _)) = &result {
                    view.library_changed(Some(previous), Some(path.clone()), cx);
                }
                view.library_status = result.map_or_else(
                    |error| error,
                    |(path, warning)| {
                        if let Some(error) = warning {
                            return format!(
                                "Renamed to {}. Pin metadata could not be updated: {error}",
                                path.display()
                            );
                        }
                        format!(
                            "Renamed to {}",
                            path.file_name().unwrap_or_default().to_string_lossy()
                        )
                    },
                );
            })
            .ok();
        })
        .detach();
    }

    fn adjust_library_page(&mut self, delta: i32, page_count: usize, cx: &mut Context<Self>) {
        self.library_page_index = if delta < 0 {
            self.library_page_index.saturating_sub(1)
        } else {
            (self.library_page_index + 1).min(page_count.saturating_sub(1))
        };
        self.load_visible_thumbnails(cx);
        cx.notify();
    }

    fn load_visible_thumbnails(&mut self, cx: &mut Context<Self>) {
        self.thumbnail_generation = self.thumbnail_generation.wrapping_add(1);
        let generation = self.thumbnail_generation;
        if !matches!(self.page, Page::Library | Page::Pins) {
            return;
        }
        let query = self.search_query.trim().to_lowercase();
        let paths = self
            .clips
            .iter()
            .filter(|clip| {
                (self.page != Page::Pins || clip.pinned)
                    && (query.is_empty()
                        || clip.title.to_lowercase().contains(&query)
                        || clip.path.to_string_lossy().to_lowercase().contains(&query))
            })
            .skip(self.library_page_index * 48)
            .take(48)
            .filter(|clip| !clip.metadata_loaded || !self.thumbnails.contains_key(&clip.path))
            .map(|clip| clip.path.clone())
            .collect::<Vec<_>>();
        if self.thumbnails.len() + paths.len() > 96 {
            self.thumbnails.clear();
        }
        cx.spawn(async move |this, cx| {
            for path in paths {
                let current = this
                    .update(cx, |view, _| view.thumbnail_generation == generation)
                    .unwrap_or(false);
                if !current {
                    break;
                }
                let source = path.clone();
                let decoded = cx
                    .background_executor()
                    .spawn(async move {
                        let mut entry = library::entry(&source, false).ok()?;
                        library::load_metadata(&mut entry);
                        Some((entry, crate::trim::thumbnail(&source).ok()))
                    })
                    .await;
                let _ = this.update(cx, |view, cx| {
                    if view.thumbnail_generation != generation {
                        return;
                    }
                    if let Some((entry, bytes)) = decoded {
                        if let Some(clip) = view.clips.iter_mut().find(|clip| clip.path == path) {
                            clip.duration_seconds = entry.duration_seconds;
                            clip.resolution = entry.resolution;
                            clip.frame_rate = entry.frame_rate;
                            clip.nominal_frame_rate = entry.nominal_frame_rate;
                            clip.metadata_loaded = true;
                        }
                        if let Some(bytes) = bytes {
                            if let Some(buffer) = image::RgbaImage::from_raw(320, 180, bytes) {
                                view.thumbnails.insert(
                                    path,
                                    Arc::new(gpui::RenderImage::new([image::Frame::new(buffer)])),
                                );
                                cx.notify();
                            }
                        }
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn toggle_capture(&mut self, cx: &mut Context<Self>) {
        if self.capture_stopping || self.exit_requested {
            return;
        }
        let requested = !self.buffer_running && self.capture_worker.is_none();
        self.save_capture_request(requested, cx);
        self.set_capture_running(requested, cx);
    }

    fn save_capture_request(&mut self, requested: bool, cx: &mut Context<Self>) {
        // Only an explicit user action changes the persisted intent. A worker
        // failure, display recovery, or application shutdown must not change it.
        self.settings.capture_requested = requested;
        if let Err(error) = self.settings.save() {
            self.record_event(
                DiagnosticSeverity::Error,
                format!("Could not save capture preference: {error}"),
                Some((
                    "capture-preference",
                    "clippings · settings save failed",
                    &error,
                )),
                cx,
            );
        }
    }

    fn finish_exit_if_ready(&mut self, cx: &mut Context<Self>) {
        if self.exit_requested
            && !self.capture_stopping
            && !self.save_in_progress
            && self.capture_worker.is_none()
        {
            cx.quit();
        }
    }

    fn set_capture_running(&mut self, running: bool, cx: &mut Context<Self>) {
        if self.capture_stopping
            || (running
                && (self.exit_requested
                    || !can_start_capture(self.capture_worker.is_some(), self.buffer_running)))
        {
            return;
        }
        if !running {
            self.capture_phase = CapturePhase::Stopped;
            self.buffer_running = false;
            let Some(worker) = self.capture_worker.take() else {
                if let Some(tray) = &self.tray_manager {
                    tray.set_capture_running(false);
                }
                self.finish_exit_if_ready(cx);
                cx.notify();
                return;
            };
            self.capture_stopping = true;
            self.capture_worker_status = None;
            self.capture_status = "Stopping capture…".into();
            if let Some(tray) = &self.tray_manager {
                tray.set_capture_running(false);
            }
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move { worker.stop() })
                    .await;
                let _ = this.update(cx, |view, cx| {
                    view.capture_stopping = false;
                    match result {
                        Ok(()) => {
                            view.capture_status = "Capture stopped".into();
                            view.record_event(
                                DiagnosticSeverity::Info,
                                "Replay buffer stopped",
                                Some((
                                    "buffer-state",
                                    "clippings · buffer stopped",
                                    "Replay capture is off.",
                                )),
                                cx,
                            );
                        }
                        Err(error) => {
                            view.capture_phase = CapturePhase::Failed;
                            view.capture_status = format!("Stopped with error: {error}");
                            view.had_capture_failure = true;
                            view.record_event(
                                DiagnosticSeverity::Error,
                                format!("Capture shutdown failed: {error}"),
                                Some((
                                    "capture-failure",
                                    "clippings · capture shutdown failed",
                                    &error,
                                )),
                                cx,
                            );
                        }
                    }
                    view.finish_exit_if_ready(cx);
                    cx.notify();
                });
            })
            .detach();
            cx.notify();
            return;
        } else {
            self.refresh_displays();
            self.capture_selected_display = self
                .settings
                .display_id
                .as_ref()
                .is_some_and(|id| self.displays.iter().any(|display| &display.id == id));
            if self.settings.display_id.is_some()
                && !self.capture_selected_display
                && self.display_error.is_none()
            {
                self.record_event(
                    DiagnosticSeverity::Warning,
                    "Selected display is unavailable. Capture will use the primary display.",
                    None,
                    cx,
                );
            }
            match FfmpegD3d11Worker::start(
                Arc::clone(&self.replay),
                i64::from(self.settings.video_bitrate_mbps) * 1_000_000,
                self.settings.capture_resolution,
                self.settings.frame_rate,
                self.settings.audio.clone(),
                self.settings.nvenc_preset,
                self.settings.display_id.clone(),
            ) {
                Ok(worker) => {
                    let status = worker.status();
                    self.capture_worker_status = Some(Arc::clone(&status));
                    self.capture_worker = Some(worker);
                    self.buffer_running = true;
                    self.capture_phase = CapturePhase::Initializing;
                    self.capture_status = "Starting DXGI + NVENC capture…".into();
                    self.record_event(
                        DiagnosticSeverity::Info,
                        "Capture initialization started",
                        None,
                        cx,
                    );
                    cx.spawn(async move |this, cx| {
                        loop {
                            cx.background_executor()
                                .timer(Duration::from_millis(250))
                                .await;
                            let Some(latest) = status.lock().ok().map(|value| value.clone()) else {
                                continue;
                            };
                            let keep_polling = this
                                .update(cx, |view, cx| {
                                    if !view.buffer_running
                                        || !view.capture_worker_status.as_ref().is_some_and(|current| Arc::ptr_eq(current, &status))
                                    {
                                        return false;
                                    }
                                    let became_active = latest.starts_with("Capture active")
                                        && view.capture_phase != CapturePhase::Active;
                                    if let Some((_, warning)) = latest.split_once(" · Audio warning: ") {
                                        let warning = warning.split(" · video ").next().unwrap_or(warning);
                                        if view.last_audio_warning.as_deref() != Some(warning) {
                                            view.last_audio_warning = Some(warning.to_owned());
                                            view.record_event(DiagnosticSeverity::Warning, warning.to_owned(), None, cx);
                                        }
                                    }
                                    view.capture_phase.observe_worker_status(&latest);
                                    if view.capture_status != latest {
                                        view.capture_status = latest.clone();
                                        cx.notify();
                                    }
                                    if became_active {
                                        if view.had_capture_failure {
                                            view.had_capture_failure = false;
                                            view.record_event(
                                                DiagnosticSeverity::Recovery,
                                                "Capture recovered after restart",
                                                Some((
                                                    "capture-recovered",
                                                    "clippings · capture recovered",
                                                    "Capture is active again.",
                                                )),
                                                cx,
                                            );
                                        } else {
                                            view.record_event(
                                                DiagnosticSeverity::Info,
                                                "Capture initialized successfully",
                                                Some(("buffer-state", "clippings · buffer running", "Replay capture is active.")),
                                                cx,
                                            );
                                        }
                                    }
                                    if latest.starts_with("Capture error:") {
                                        view.refresh_displays();
                                        let use_primary = view.capture_selected_display
                                            && view.display_error.is_none()
                                            && view.displays.iter().any(|d| d.primary)
                                            && view.settings.display_id.as_ref().is_some_and(|id|
                                                !view.displays.iter().any(|d| &d.id == id));
                                        view.buffer_running = false;
                                        view.capture_worker.take();
                                        view.capture_worker_status = None;
                                        view.had_capture_failure = true;
                                        view.record_event(
                                            DiagnosticSeverity::Error,
                                            latest.clone(),
                                            Some((
                                                "capture-failure",
                                                "clippings · capture failed",
                                                &latest,
                                            )),
                                            cx,
                                        );
                                        if let Some(tray) = &view.tray_manager {
                                            tray.set_capture_running(false);
                                        }
                                        if use_primary {
                                            view.record_event(DiagnosticSeverity::Warning,
                                                "Selected display disconnected. Restarting capture on the primary display. The replay buffer will start a new session.", None, cx);
                                            view.set_capture_running(true, cx);
                                        }
                                    }
                                    if latest == "Capture stopped" {
                                        view.buffer_running = false;
                                        view.capture_worker.take();
                                        view.capture_worker_status = None;
                                        if let Some(tray) = &view.tray_manager {
                                            tray.set_capture_running(false);
                                        }
                                        cx.notify();
                                    }
                                    !latest.starts_with("Capture error:")
                                        && latest != "Capture stopped"
                                })
                                .unwrap_or(false);
                            if !keep_polling {
                                break;
                            }
                        }
                    })
                    .detach();
                }
                Err(error) => {
                    self.buffer_running = false;
                    self.capture_phase = CapturePhase::Failed;
                    self.capture_status = format!("Could not start: {error}");
                    self.had_capture_failure = true;
                    self.record_event(
                        DiagnosticSeverity::Error,
                        format!("Capture initialization failed: {error}"),
                        Some(("capture-failure", "clippings · capture failed", &error)),
                        cx,
                    );
                }
            }
        }
        if let Some(tray) = &self.tray_manager {
            tray.set_capture_running(self.buffer_running);
        }
        cx.notify();
    }

    fn hotkey_trigger(&mut self, action: HotkeyAction, cx: &mut Context<Self>) {
        if let Some(target) = self.listening_hotkey {
            let binding = self.settings.hotkeys.binding(action).clone();
            self.set_hotkey(target, binding, cx);
            return;
        }
        match action {
            HotkeyAction::SaveReplay => self.save_replay(cx),
            HotkeyAction::ToggleCapture => self.toggle_capture(cx),
            HotkeyAction::ToggleVisibility => {
                match cx.update_window(self.window_handle, |_, window, _| {
                    window_visibility::toggle(window)
                }) {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => crate::runtime_health::note("window", &error),
                    Err(error) => crate::runtime_health::note("window", &error.to_string()),
                }
            }
        }
    }

    fn tray_action(&mut self, action: TrayAction, cx: &mut Context<Self>) {
        match action {
            TrayAction::Show => {
                match self
                    .window_handle
                    .update(cx, |_, window, _| window_visibility::show(window))
                {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => crate::runtime_health::note("window", &error),
                    Err(error) => crate::runtime_health::note("window", &error.to_string()),
                }
            }
            TrayAction::ShowHide => self.hotkey_trigger(HotkeyAction::ToggleVisibility, cx),
            TrayAction::ToggleCapture => self.hotkey_trigger(HotkeyAction::ToggleCapture, cx),
            TrayAction::SaveReplay => self.hotkey_trigger(HotkeyAction::SaveReplay, cx),
            TrayAction::OpenLibrary => {
                self.page = Page::Library;
                match self
                    .window_handle
                    .update(cx, |_, window, _| window_visibility::show(window))
                {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => crate::runtime_health::note("window", &error),
                    Err(error) => crate::runtime_health::note("window", &error.to_string()),
                }
                self.refresh_library(cx);
            }
            TrayAction::Exit => {
                self.exit_requested = true;
                if self.capture_worker.is_some() && !self.capture_stopping {
                    self.set_capture_running(false, cx);
                }
                self.finish_exit_if_ready(cx);
            }
            TrayAction::SystemThemeChanged(theme) => {
                if self.settings.theme == ThemeMode::System {
                    self.resolved_theme = theme;
                    cx.notify();
                }
            }
        }
        cx.notify();
    }

    fn listen_hotkey(&mut self, action: HotkeyAction, window: &mut Window, cx: &mut Context<Self>) {
        self.listening_hotkey = Some(action);
        self.hotkey_status = "Press the desired shortcut. Escape cancels.".into();
        let focus = self.hotkey_focus.clone();
        self.hotkey_blur = Some(cx.on_blur(&focus, window, |view, _, cx| {
            if view.listening_hotkey.take().is_some() {
                view.hotkey_status = "Shortcut listening cancelled.".into();
                cx.notify();
            }
        }));
        window.focus(&focus, cx);
        cx.notify();
    }

    fn set_hotkey(
        &mut self,
        action: HotkeyAction,
        binding: crate::settings::HotkeyBinding,
        cx: &mut Context<Self>,
    ) {
        self.listening_hotkey = None;
        let mut candidate = self.settings.clone();
        candidate.hotkeys.set_binding(action, binding);
        if let Some((left, right)) = candidate.hotkeys.conflict() {
            self.hotkey_status = format!(
                "{} conflicts with {}. Choose another shortcut.",
                left.label(),
                right.label()
            );
            cx.notify();
            return;
        }
        if let Some(manager) = &self.hotkey_manager {
            if let Err(error) = manager.apply(candidate.hotkeys.clone()) {
                self.hotkey_status = error;
                cx.notify();
                return;
            }
        } else if candidate.hotkeys.binding(action).is_bound() {
            self.hotkey_status = "Windows hotkey registration is unavailable.".into();
            cx.notify();
            return;
        }
        if let Err(error) = candidate.save() {
            let restore = self
                .hotkey_manager
                .as_ref()
                .map(|manager| manager.apply(self.settings.hotkeys.clone()));
            self.hotkey_status =
                format!("Could not save shortcut: {error}. Restore result: {restore:?}");
        } else {
            self.settings = candidate;
            self.hotkey_status = if self.settings.hotkeys.binding(action).is_bound() {
                format!("{} shortcut saved and registered.", action.label())
            } else {
                format!("{} shortcut cleared.", action.label())
            };
        }
        cx.notify();
    }

    fn capture_hotkey(&mut self, event: &gpui::KeyDownEvent, cx: &mut Context<Self>) {
        let Some(action) = self.listening_hotkey else {
            return;
        };
        cx.stop_propagation();
        if event.is_held {
            return;
        }
        let stroke = &event.keystroke;
        if stroke.key.eq_ignore_ascii_case("escape") && !stroke.modifiers.modified() {
            self.listening_hotkey = None;
            self.hotkey_status = "Shortcut listening cancelled.".into();
            cx.notify();
            return;
        }
        let mods = &stroke.modifiers;
        match crate::settings::HotkeyBinding::from_keystroke(
            &stroke.key,
            mods.control,
            mods.alt,
            mods.shift,
            mods.platform,
        ) {
            Ok(binding) => self.set_hotkey(action, binding, cx),
            Err(error) => {
                self.hotkey_status = error;
                cx.notify();
            }
        }
    }

    fn sidebar_link(
        &self,
        title: &'static str,
        subtitle: &'static str,
        page: Page,
        _glyph: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let active = self.page == page;
        div()
            .id(title)
            .w_full()
            .p_3()
            .rounded_lg()
            .bg(if active {
                rgb(palette::color(palette::RAISED))
            } else {
                rgb(palette::color(palette::SIDEBAR))
            })
            .cursor_pointer()
            .on_click(cx.listener(move |view, _, _, cx| {
                if view.page != page {
                    view.page_scroll = gpui::ScrollHandle::new();
                }
                view.page = page;
                view.load_visible_thumbnails(cx);
                if page == Page::Settings {
                    view.refresh_audio_devices();
                    view.refresh_displays();
                }
                cx.notify();
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .w(px(28.))
                            .h(px(28.))
                            .rounded_md()
                            .bg(if active {
                                rgb(palette::color(palette::SELECTED))
                            } else {
                                rgb(palette::color(palette::RAISED))
                            })
                            .text_color(if active {
                                rgb(palette::color(palette::PURPLE))
                            } else {
                                rgb(palette::color(palette::MUTED))
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icons::icon(
                                match page {
                                    Page::Library => Icon::Library,
                                    Page::Pins => Icon::Pin,
                                    Page::Settings => Icon::Settings,
                                    Page::Diagnostics => Icon::Diagnostics,
                                },
                                17.,
                                if active {
                                    palette::PURPLE
                                } else {
                                    palette::TEXT
                                },
                            )),
                    )
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(if active {
                                        rgb(palette::color(palette::TEXT))
                                    } else {
                                        rgb(palette::color(palette::SECONDARY))
                                    })
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(palette::color(palette::SUBTLE)))
                                    .child(subtitle),
                            ),
                    ),
            )
    }

    fn clip_action_button(
        &self,
        path: PathBuf,
        action: ClipAction,
        label: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = format!("clip-action-{label}-{}", path.to_string_lossy());
        let icon = match action {
            ClipAction::Play => Icon::Play,
            ClipAction::Trim => Icon::Trim,
            ClipAction::TogglePin => Icon::Pin,
            ClipAction::Rename => Icon::Edit,
            ClipAction::Duplicate => Icon::Copy,
            ClipAction::Delete => Icon::Trash,
            ClipAction::OpenFolder => Icon::Folder,
        };
        div()
            .id(id)
            .px_2()
            .py_1()
            .rounded_md()
            .bg(rgb(palette::color(palette::RAISED)))
            .text_color(rgb(palette::color(palette::SECONDARY)))
            .text_xs()
            .flex()
            .items_center()
            .gap_1()
            .cursor_pointer()
            .on_click(cx.listener(move |view, _, window, cx| {
                view.run_clip_action(action, path.clone(), window, cx)
            }))
            .child(icons::icon(icon, 15., palette::TEXT))
            .child(label)
    }

    fn clip_card(&self, clip: Clip, width: f32, cx: &mut Context<Self>) -> Div {
        let path = clip.path.clone();
        let pinned = clip.pinned;
        let duration = format_duration(clip.duration_seconds);
        let date = format_created(clip.created);
        let size = format_size(clip.bytes);
        let video_info = match (clip.resolution, clip.frame_rate) {
            (Some((width, height)), Some(fps)) => match clip.nominal_frame_rate {
                Some(nominal) => {
                    format!("{width} × {height} · {fps:.1} avg / {nominal:.1} nominal FPS")
                }
                None => format!("{width} × {height} · {fps:.1} avg FPS"),
            },
            (Some((width, height)), None) => format!("{width} × {height} · FPS unavailable"),
            (None, Some(fps)) => format!("Resolution unavailable · {fps:.1} FPS"),
            (None, None) => "Video details unavailable".into(),
        };
        let header = if let Some(image) = self.thumbnails.get(&path) {
            div()
                .relative()
                .w_full()
                .h(px(174.))
                .overflow_hidden()
                .child(gpui::img(image.clone()).w_full().h_full())
                .child(
                    div()
                        .absolute()
                        .right(px(6.))
                        .bottom(px(6.))
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .bg(rgb(palette::color(palette::RAIL)))
                        .text_xs()
                        .text_color(rgb(palette::color(palette::TEXT)))
                        .child(duration),
                )
        } else {
            div()
                .h(px(78.))
                .w_full()
                .bg(rgb(palette::color(palette::RAISED)))
                .p_3()
                .flex()
                .flex_col()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette::color(palette::HIGHLIGHT)))
                        .child("MP4 CLIP"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette::color(palette::TEXT)))
                        .child(duration),
                )
        };
        div()
            .w(px(width))
            .flex_none()
            .rounded_lg()
            .bg(rgb(palette::color(palette::SURFACE)))
            .border_1()
            .border_color(rgb(palette::color(palette::BORDER)))
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(header.id(format!("clip-drag:{}", path.display())).on_drag(
                path.clone(),
                |path, _, window, cx| {
                    let source = path.clone();
                    window.defer(cx, move |window, cx| {
                        cx.stop_active_drag(window);
                        let result = crate::native_drag::drag(&source);
                        if let Err(error) = result {
                            if let Ok(paths) = crate::paths::PathPolicy::load_saved() {
                                let _ = diagnostics_history::record(
                                    &paths,
                                    DiagnosticSeverity::Warning,
                                    error,
                                );
                            }
                        }
                    });
                    cx.new(|_| ClipDragVisual(path.clone()))
                },
            ))
            .child(
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(palette::color(palette::TEXT)))
                            .child(clip.title),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette::color(palette::MUTED)))
                            .child(date),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette::color(palette::MUTED)))
                            .child(video_info),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette::color(palette::MUTED)))
                            .child(size),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .child(self.clip_action_button(
                                path.clone(),
                                ClipAction::Play,
                                "Play",
                                cx,
                            ))
                            .child(self.clip_action_button(
                                path.clone(),
                                ClipAction::Trim,
                                "Trim",
                                cx,
                            ))
                            .child(self.clip_action_button(
                                path.clone(),
                                ClipAction::TogglePin,
                                if pinned { "Unpin" } else { "Pin" },
                                cx,
                            ))
                            .child(self.clip_action_button(
                                path.clone(),
                                ClipAction::Rename,
                                "Rename",
                                cx,
                            ))
                            .child(self.clip_action_button(
                                path.clone(),
                                ClipAction::Duplicate,
                                "Duplicate",
                                cx,
                            ))
                            .child(self.clip_action_button(
                                path.clone(),
                                ClipAction::OpenFolder,
                                "Folder",
                                cx,
                            ))
                            .child(self.clip_action_button(path, ClipAction::Delete, "Delete", cx)),
                    ),
            )
    }

    fn render_rename_editor(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        self.rename_target.as_ref()?;
        let accent = palette::accent(self.settings.accent_color.rgb());
        let panel = div()
            .w(px(440.))
            .p_5()
            .rounded_lg()
            .bg(rgb(palette::color(palette::SURFACE)))
            .border_1()
            .border_color(rgb(palette::color(palette::BORDER_STRONG)))
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_xl()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(palette::color(palette::TEXT)))
                    .child("Rename clip"),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(palette::color(palette::MUTED)))
                    .child("Enter a new filename. The MP4 extension is preserved."),
            )
            .child(self.rename_field.clone())
            .when_some(self.rename_error.clone(), |el, error| {
                el.child(
                    div()
                        .text_sm()
                        .text_color(rgb(palette::color(palette::ERROR)))
                        .child(error),
                )
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        div()
                            .id("rename-cancel")
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgb(palette::color(palette::RAISED)))
                            .text_sm()
                            .cursor_pointer()
                            .on_click(cx.listener(|view, _, _, cx| {
                                if !view.rename_busy {
                                    view.rename_target = None;
                                    view.rename_error = None;
                                    cx.notify();
                                }
                            }))
                            .child("Cancel"),
                    )
                    .child(
                        div()
                            .id("rename-save")
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgb(accent))
                            .text_sm()
                            .when(!self.rename_busy, |el| {
                                el.cursor_pointer()
                                    .hover(move |s| s.bg(rgb(accent)))
                                    .on_click(cx.listener(|view, _, _, cx| view.commit_rename(cx)))
                            })
                            .child(if self.rename_busy {
                                "Saving..."
                            } else {
                                "Save"
                            }),
                    ),
            );
        Some(
            div()
                .id("rename-overlay")
                .absolute()
                .top(px(0.))
                .left(px(0.))
                .size_full()
                .occlude()
                .bg(gpui::rgba(0x100b18aa))
                .flex()
                .items_center()
                .justify_center()
                .capture_key_down(cx.listener(|view, event: &gpui::KeyDownEvent, _, cx| {
                    match dialog_keys::dialog_key(
                        &event.keystroke.key,
                        event.keystroke.modifiers.modified(),
                        event.is_held,
                    ) {
                        dialog_keys::DialogKey::Submit => {
                            cx.stop_propagation();
                            view.commit_rename(cx);
                        }
                        dialog_keys::DialogKey::Cancel => {
                            cx.stop_propagation();
                            if !view.rename_busy {
                                view.rename_target = None;
                                view.rename_error = None;
                                cx.notify();
                            }
                        }
                        dialog_keys::DialogKey::ConsumeRepeat => cx.stop_propagation(),
                        dialog_keys::DialogKey::Other => {}
                    }
                }))
                .child(panel),
        )
    }

    fn stat_card(
        &self,
        title: &'static str,
        value: String,
        detail: &'static str,
        icon: Icon,
        target: Option<Page>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        div()
            .when(title == "BUFFER STATUS", |card| {
                card.w(px(340.)).flex_none()
            })
            .when(title != "BUFFER STATUS", |card| {
                card.w(px(220.)).flex_none()
            })
            .h(px(112.))
            .p_3()
            .rounded_lg()
            .bg(rgb(palette::color(palette::SURFACE)))
            .border_1()
            .border_color(rgb(palette::color(palette::BORDER)))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette::color(palette::MUTED)))
                            .child(title),
                    )
                    .child(icons::icon(icon, 18., palette::TEXT)),
            )
            .child(
                div()
                    .mt_2()
                    .text_xl()
                    .text_color(rgb(palette::color(palette::TEXT)))
                    .child(value),
            )
            .child(
                div()
                    .mt_1()
                    .text_xs()
                    .text_color(rgb(palette::color(palette::SUBTLE)))
                    .child(detail),
            )
            .when(target.is_some(), |card| {
                let page = target.expect("clickable stat card has a target");
                div()
                    .w_full()
                    .child(card.id(title).cursor_pointer().on_click(cx.listener(
                        move |view, _, _, cx| {
                            if view.page != page {
                                view.page_scroll = gpui::ScrollHandle::new();
                            }
                            view.page = page;
                            view.load_visible_thumbnails(cx);
                            if matches!(page, Page::Library | Page::Pins)
                                && !view.library_scanned
                                && !view.library_scanning
                            {
                                view.refresh_library(cx);
                            }
                            cx.notify();
                        },
                    )))
            })
    }

    fn render_rail(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        div()
            .w(px(window_layout::RAIL))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .items_center()
            .gap_3()
            .py_4()
            .bg(rgb(palette::color(palette::RAIL)))
            .border_1()
            .border_color(rgb(palette::color(palette::BORDER)))
            .child(gpui::img(crate::branding::logo()).w(px(40.)).h(px(40.)))
            .child(div().h(px(12.)))
            .child(self.nav_button("L", Page::Library, cx))
            .child(self.nav_button("P", Page::Pins, cx))
            .child(self.nav_button("i", Page::Diagnostics, cx))
            .child(div().flex_1())
            .child(self.nav_button("S", Page::Settings, cx))
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let clip_storage = self
            .clip_storage_bytes
            .map(format_size)
            .unwrap_or_else(|| "Unavailable".into());
        let page_label = match self.page {
            Page::Library => "LIBRARY",
            Page::Pins => "YOUR COLLECTION",
            Page::Settings => "PREFERENCES",
            Page::Diagnostics => "DIAGNOSTICS",
        };
        div()
            .w(px(window_layout::SIDEBAR))
            .flex_none()
            .h_full()
            .p_4()
            .flex()
            .flex_col()
            .gap_4()
            .bg(rgb(palette::color(palette::SIDEBAR)))
            .border_1()
            .border_color(rgb(palette::color(palette::BORDER)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_lg()
                            .text_color(rgb(palette::color(palette::TEXT)))
                            .child("clippings"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette::color(palette::SUBTLE)))
                            .child("INSTANT REPLAY"),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(palette::color(palette::SUBTLE)))
                    .child(page_label),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(self.sidebar_link(
                        "All clips",
                        "Everything you saved",
                        Page::Library,
                        "▤",
                        cx,
                    ))
                    .child(self.sidebar_link(
                        "Pinned clips",
                        "Your saved favorites",
                        Page::Pins,
                        "☆",
                        cx,
                    )),
            )
            .child(div().flex_1())
            .child(
                div()
                    .p_3()
                    .rounded_lg()
                    .bg(rgb(palette::color(palette::RAISED)))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette::color(palette::MUTED)))
                            .child("CLIP STORAGE"),
                    )
                    .child(
                        div()
                            .mt_2()
                            .text_sm()
                            .text_color(rgb(palette::color(palette::TEXT)))
                            .child(clip_storage),
                    ),
            )
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (title, subtitle) = match self.page {
            Page::Library => ("Your library", "Every moment worth keeping, in one place."),
            Page::Pins => ("Pinned clips", "The moments you want close at hand."),
            Page::Settings => ("Settings", "Make clippings work the way you do."),
            Page::Diagnostics => (
                "Diagnostics",
                "Recent capture, export, and recovery events.",
            ),
        };
        div()
            .flex()
            .justify_between()
            .items_center()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_2xl()
                            .text_color(rgb(palette::color(palette::TEXT)))
                            .child(title),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(palette::color(palette::SUBTLE)))
                            .child(subtitle),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("save-replay")
                            .px_4()
                            .py_2()
                            .rounded_lg()
                            .bg(rgb(palette::color(palette::RAISED)))
                            .border_1()
                            .border_color(rgb(palette::color(palette::BORDER_STRONG)))
                            .text_color(rgb(palette::color(palette::TEXT)))
                            .cursor_pointer()
                            .on_click(cx.listener(|view, _, _, cx| view.save_replay(cx)))
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(icons::icon(Icon::Save, 16., palette::TEXT))
                            .child("Save replay"),
                    )
                    .child(
                        div()
                            .id("toggle-buffer")
                            .px_4()
                            .py_2()
                            .rounded_lg()
                            .bg(rgb(palette::accent(self.settings.accent_color.rgb())))
                            .text_color(rgb(palette::color(palette::WHITE)))
                            .cursor_pointer()
                            .on_click(cx.listener(|view, _, _, cx| view.toggle_capture(cx)))
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(icons::icon(
                                if self.buffer_running {
                                    Icon::Stop
                                } else {
                                    Icon::Record
                                },
                                16.,
                                palette::WHITE,
                            ))
                            .child(if self.buffer_running {
                                "Stop buffer"
                            } else {
                                "Start buffer"
                            }),
                    ),
            )
    }

    fn render_library(
        &self,
        layout: window_layout::WindowLayout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let query = self.search_query.trim().to_lowercase();
        let visible_clips = self
            .clips
            .iter()
            .filter(|clip| {
                (self.page != Page::Pins || clip.pinned)
                    && (query.is_empty()
                        || clip.title.to_lowercase().contains(&query)
                        || clip.path.to_string_lossy().to_lowercase().contains(&query))
            })
            .cloned()
            .collect::<Vec<_>>();
        let pinned_count =
            self.clips.iter().filter(|clip| clip.pinned).count() + self.missing_pins.len();
        let clip_count = self.clips.len().to_string();
        let pin_count = pinned_count.to_string();
        let result_count = visible_clips.len();
        let page_count = result_count.div_ceil(48).max(1);
        let page_index = self.library_page_index.min(page_count - 1);
        let first_result = page_index * 48;
        let card_elements = visible_clips
            .into_iter()
            .skip(first_result)
            .take(48)
            .map(|clip| self.clip_card(clip, layout.card_width(), cx))
            .collect::<Vec<Div>>();
        let mut missing_rows = Vec::new();
        if self.page == Page::Pins {
            for (index, path) in self
                .missing_pins
                .iter()
                .enumerate()
                .filter(|(_, path)| {
                    query.is_empty() || path.to_string_lossy().to_lowercase().contains(&query)
                })
                .take(20)
            {
                let label = format!(
                    "Unavailable pin · {}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                );
                missing_rows.push(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .p_3()
                        .rounded_md()
                        .bg(rgb(palette::color(palette::RAISED)))
                        .child(div().text_xs().text_color(rgb(0xffc2aa)).child(label))
                        .child(self.clip_action_button(
                            path.clone(),
                            ClipAction::TogglePin,
                            "Remove pin",
                            cx,
                        ))
                        .id(format!("missing-pin-{index}")),
                );
            }
        }
        div()
            .w_full()
            .flex_none()
            .flex()
            .flex_col()
            .gap_4()
            .p_6()
            .bg(rgb(palette::color(palette::BACKGROUND)))
            .child(self.render_header(cx))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .child(
                        self.stat_card(
                            "BUFFER STATUS",
                            if self.buffer_running {
                                "Running"
                            } else {
                                "Stopped"
                            }
                            .into(),
                            "Replay capture",
                            Icon::Record,
                            None,
                            cx,
                        ),
                    )
                    .child(self.stat_card(
                        "SAVED CLIPS",
                        clip_count,
                        "MP4 files in your clip folder",
                        Icon::Library,
                        Some(Page::Library),
                        cx,
                    ))
                    .child(self.stat_card(
                        "PINNED",
                        pin_count,
                        "Persistent file references",
                        Icon::Pin,
                        Some(Page::Pins),
                        cx,
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(icons::icon(Icon::Search, 17., palette::TEXT))
                            .child(div().flex_1().child(self.search_field.clone())),
                    )
                    .child(
                        div()
                            .id("library-refresh")
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgb(palette::color(palette::RAISED)))
                            .cursor_pointer()
                            .text_sm()
                            .child(if self.library_scanning {
                                "Scanning…"
                            } else {
                                "Refresh"
                            })
                            .on_click(cx.listener(|view, _, _, cx| view.refresh_library(cx))),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(
                        if self.library_status.contains("could not")
                            || self.library_status.contains("unavailable")
                        {
                            rgb(0xffb8aa)
                        } else {
                            rgb(palette::color(palette::SUBTLE))
                        },
                    )
                    .child(self.library_status.clone()),
            )
            .child(
                div()
                    .text_base()
                    .text_color(rgb(palette::color(palette::TEXT)))
                    .child(if self.page == Page::Pins {
                        "Your pinned clips"
                    } else {
                        "Recent clips"
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(palette::color(palette::SUBTLE)))
                    .child(format!(
                        "{} result{} · page {} of {}",
                        result_count,
                        if result_count == 1 { "" } else { "s" },
                        page_index + 1,
                        page_count
                    )),
            )
            .when(
                card_elements.is_empty() && missing_rows.is_empty(),
                |element| {
                    element.child(
                        div()
                            .p_5()
                            .rounded_lg()
                            .bg(rgb(palette::color(palette::SURFACE)))
                            .text_sm()
                            .text_color(rgb(palette::color(palette::MUTED)))
                            .child(if self.library_scanned {
                                "No matching MP4 clips. Save a replay or clear the search."
                            } else {
                                "Looking for saved MP4 clips…"
                            }),
                    )
                },
            )
            .child(div().flex().flex_wrap().gap_3().children(card_elements))
            .children(missing_rows)
            .child(
                div()
                    .flex()
                    .justify_end()
                    .items_center()
                    .gap_2()
                    .child(self.library_page_button("Previous", -1, page_count, cx))
                    .child(self.library_page_button("Next", 1, page_count, cx)),
            )
    }

    fn library_page_button(
        &self,
        label: &'static str,
        delta: i32,
        page_count: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        div()
            .id(format!("library-page-{label}"))
            .px_3()
            .py_1()
            .rounded_md()
            .bg(rgb(palette::color(palette::RAISED)))
            .text_xs()
            .cursor_pointer()
            .child(label)
            .on_click(
                cx.listener(move |view, _, _, cx| view.adjust_library_page(delta, page_count, cx)),
            )
    }

    fn recording_field_row(&self, label: &'static str, index: usize) -> impl IntoElement + use<> {
        div()
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .w(px(165.))
                    .flex_none()
                    .text_sm()
                    .text_color(rgb(palette::color(palette::MUTED)))
                    .child(label),
            )
            .child(
                div()
                    .w(px(110.))
                    .flex_none()
                    .child(self.recording_fields[index].clone()),
            )
    }

    fn settings_heading(title: &'static str) -> Div {
        div()
            .text_xl()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(rgb(palette::color(palette::TEXT)))
            .child(title)
    }

    fn capture_settings_status(&self, cx: &mut Context<Self>) -> Div {
        let label = match self.capture_phase {
            CapturePhase::Initializing => "Initializing",
            CapturePhase::Active => "Capturing",
            CapturePhase::Failed => "Capture error",
            CapturePhase::Stopped => "Stopped",
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .p_3()
            .rounded_md()
            .bg(rgb(palette::color(palette::RAISED)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(palette::color(palette::SECONDARY)))
                            .child("Capture status"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(palette::color(
                                if self.capture_phase == CapturePhase::Failed {
                                    palette::ERROR
                                } else {
                                    palette::HIGHLIGHT
                                },
                            )))
                            .child(label),
                    ),
            )
            .when(
                self.capture_phase == CapturePhase::Failed && self.settings.capture_requested,
                |el| {
                    el.child(
                        div()
                            .id("disable-capture-resume")
                            .text_xs()
                            .cursor_pointer()
                            .text_color(rgb(palette::color(palette::HIGHLIGHT)))
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.save_capture_request(false, cx);
                                cx.notify();
                            }))
                            .child("Keep capture off on next launch"),
                    )
                },
            )
    }

    fn render_settings(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut presets = div().flex().flex_wrap().gap_1();
        for fps in crate::settings::COMMON_FRAME_RATES {
            presets = presets.child(
                div()
                    .id(format!("recording-fps-{fps}"))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .text_xs()
                    .bg(rgb(palette::color(if self.settings.frame_rate == fps {
                        palette::SELECTED
                    } else {
                        palette::RAISED
                    })))
                    .text_color(rgb(palette::color(palette::TEXT)))
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.recording_fields[1]
                            .update(cx, |field, cx| field.set_text(fps.to_string(), cx));
                        view.recording_error = None;
                        cx.notify();
                    }))
                    .child(format!("{fps}")),
            );
        }
        div().w_full().flex_none().flex().flex_col().gap_3().p_5()
            .bg(rgb(palette::color(palette::BACKGROUND)))
            .child(div().text_2xl().text_color(rgb(palette::color(palette::TEXT))).child("Settings"))
            .child(div().p_4().rounded_lg().bg(rgb(palette::color(palette::SURFACE)))
                .border_1().border_color(rgb(palette::color(palette::BORDER)))
                .flex().flex_col().gap_2()
                .child(Self::settings_heading("Capture & Replay"))
                .child(self.capture_settings_status(cx))
                .child(self.render_display_settings(cx))
                .child(div().text_xs().text_color(rgb(palette::color(palette::SUBTLE)))
                    .child("Changes apply automatically. If a clip is saving, they wait until the export finishes; capture then restarts with a fresh buffer."))
                .child(div().flex().items_center().gap_3()
                    .child(div().w(px(165.)).flex_none().text_sm().text_color(rgb(palette::color(palette::MUTED))).child("Output resolution"))
                    .child(div().flex().items_center().gap_2()
                        .child(self.settings_button("resolution-down", "-", SettingControl::Resolution, -1, cx))
                        .child(div().text_sm().text_color(rgb(palette::color(palette::TEXT))).child(self.settings.capture_resolution.label()))
                        .child(self.settings_button("resolution-up", "+", SettingControl::Resolution, 1, cx))))
                .child(self.recording_field_row("Replay length (minutes)", 0))
                .child(self.recording_field_row("Target frame rate (FPS)", 1))
                .child(div().pl(px(177.)).child(presets))
                .child(self.recording_field_row("Video bitrate (Mbps)", 2))
                .child(div().text_xs().text_color(rgb(palette::color(palette::SUBTLE)))
                    .child(format!("0.5\u{2013}60 minutes \u{00B7} 15\u{2013}144 FPS \u{00B7} 10\u{2013}150 Mbps. Saved replay length {}. The buffer is limited to 2 GiB.", crate::settings::duration_label(self.settings.replay_duration_seconds))))
                .when(self.recording_pending_apply, |row| row.child(
                    div().text_sm().text_color(rgb(palette::color(palette::HIGHLIGHT))).child("Queued — will apply after the current clip finishes saving.")))
                .when_some(self.recording_error.clone(), |element, error| element.child(
                    div().text_sm().text_color(rgb(palette::color(palette::ERROR))).child(error)))
                .child(div().flex().items_center().gap_3()
                    .child(div().w(px(165.)).flex_none().text_sm().text_color(rgb(palette::color(palette::MUTED))).child("NVENC preset"))
                    .child(div().flex().items_center().gap_2().child(self.settings.nvenc_preset.label())
                        .child(self.settings_button("nvenc-preset-next", "Change", SettingControl::NvencPreset, 1, cx))))
                .child(div().text_xs().text_color(rgb(palette::color(palette::SUBTLE)))
                    .child("Performance P1 \u{00B7} Balanced P4 \u{00B7} Quality P7. Output sizes larger than the display are rejected at capture start.")))
            .child(self.render_audio_settings(cx))
            .child(self.render_storage_settings(cx))
            .child(self.render_appearance_settings(cx))
            .child(self.render_lifecycle_settings(cx))
            .child(self.render_hotkey_settings(cx))
            .child(self.render_about())
    }

    fn render_about(&self) -> impl IntoElement + use<> {
        div()
            .p_4()
            .rounded_lg()
            .bg(rgb(palette::color(palette::SURFACE)))
            .border_1()
            .border_color(rgb(palette::color(palette::BORDER)))
            .flex()
            .flex_col()
            .gap_3()
            .child(Self::settings_heading("About"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(gpui::img(crate::branding::logo()).w(px(36.)).h(px(36.)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_base()
                                    .text_color(rgb(palette::color(palette::TEXT)))
                                    .child("clippings"),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(palette::color(palette::MUTED)))
                                    .child("An instant replay recorder for your Windows desktop.")
                                    .child("Uses FFmpeg 9.0.2 under LGPL 2.1 or later. License and source information is in clippings-1.0-docs."),
                            ),
                    ),
            )
    }

    fn reload_clip_sound(&mut self, cx: &mut Context<Self>) {
        self.clip_volume_draft = self.settings.clip_sound_volume;
        self.clip_sound_request = self.clip_sound_request.wrapping_add(1);
        self.clip_sound_busy = false;
        self.clip_sound_active = None;
        self.clip_sound_draft = None;
        self.clip_sound_draft_path = self.settings.clip_sound_path.clone();
        self.clip_sound_status.clear();
        if let Some(path) = self.clip_sound_draft_path.clone() {
            self.prepare_clip_sound(path, true, cx);
        }
        if self.settings.clip_sound_path.is_none()
            && (1..100).contains(&self.settings.clip_sound_volume)
        {
            self.prepare_default_clip_sound(None, cx);
        }
    }

    fn prepare_default_clip_sound(&mut self, preview: Option<u32>, cx: &mut Context<Self>) {
        if self.default_sound_loading {
            return;
        }
        let directory = crate::paths::PathPolicy::settings_path_for_mode(
            self.settings.portable_mode,
        )
        .map(|path| {
            path.parent()
                .unwrap_or(std::path::Path::new("."))
                .join("sound-cache")
        });
        let directory = match directory {
            Ok(path) => path,
            Err(error) => {
                self.clip_sound_status = error;
                cx.notify();
                return;
            }
        };
        self.default_sound_loading = true;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let path = crate::clip_sound::system_asterisk_path()?;
                    crate::clip_sound::PreparedSound::prepare(path, directory)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.default_sound_loading = false;
                match result {
                    Ok(sound) => {
                        if let Some(volume) = preview {
                            view.clip_sound_status = sound
                                .play_at_volume(volume)
                                .err()
                                .unwrap_or_else(|| "Preview started.".into());
                        }
                        view.default_clip_sound = Some(Arc::new(sound));
                    }
                    Err(error) => view.clip_sound_status = error,
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_clip_volume(&mut self, cx: &mut Context<Self>) {
        self.volume_dragging = false;
        let mut candidate = self.settings.clone();
        candidate.clip_sound_volume = self.clip_volume_draft.min(100);
        match candidate.save() {
            Ok(()) => {
                self.settings = candidate;
                if self.settings.clip_sound_path.is_none()
                    && (1..100).contains(&self.settings.clip_sound_volume)
                    && self.default_clip_sound.is_none()
                {
                    self.prepare_default_clip_sound(None, cx);
                }
                self.clip_sound_status = "Clip sound volume saved.".into();
            }
            Err(error) => {
                self.clip_volume_draft = self.settings.clip_sound_volume;
                self.clip_sound_status = format!("Could not save clip sound volume: {error}");
            }
        }
        cx.notify();
    }

    fn update_clip_volume(&mut self, position: gpui::Point<gpui::Pixels>, cx: &mut Context<Self>) {
        if let Some(bounds) = self.volume_bounds.get() {
            let ratio = (position.x - bounds.left()) / bounds.size.width;
            self.clip_volume_draft = (ratio.clamp(0.0, 1.0) * 100.0).round() as u32;
            if self.clip_volume_draft == 0 {
                crate::clip_sound::stop_clip_sound();
            }
            cx.notify();
        }
    }

    fn preview_default_sound(&mut self, cx: &mut Context<Self>) {
        let volume = self.clip_volume_draft;
        if volume == 0 {
            self.clip_sound_status = "Volume is 0%.".into();
        } else if volume == 100 {
            unsafe {
                let _ = windows::Win32::System::Diagnostics::Debug::MessageBeep(
                    windows::Win32::UI::WindowsAndMessaging::MB_ICONASTERISK,
                );
            }
            self.clip_sound_status = "Preview started.".into();
        } else if let Some(sound) = &self.default_clip_sound {
            self.clip_sound_status = sound
                .play_at_volume(volume)
                .err()
                .unwrap_or_else(|| "Preview started.".into());
        } else {
            self.clip_sound_status = "Preparing Windows information sound for preview…".into();
            self.prepare_default_clip_sound(Some(volume), cx);
        }
        cx.notify();
    }

    fn prepare_clip_sound(&mut self, path: PathBuf, startup: bool, cx: &mut Context<Self>) {
        let directory =
            match crate::paths::PathPolicy::settings_path_for_mode(self.settings.portable_mode) {
                Ok(path) => path
                    .parent()
                    .unwrap_or(std::path::Path::new("."))
                    .join("sound-cache"),
                Err(error) => {
                    self.clip_sound_status = error;
                    cx.notify();
                    return;
                }
            };
        self.clip_sound_request = self.clip_sound_request.wrapping_add(1);
        let request = self.clip_sound_request;
        self.clip_sound_busy = true;
        self.clip_sound_status = "Preparing clip sound…".into();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { crate::clip_sound::PreparedSound::prepare(path, directory) })
                .await;
            let _ = this.update(cx, |view, cx| {
                if request != view.clip_sound_request {
                    return;
                }
                view.clip_sound_busy = false;
                match result {
                    Ok(sound) => {
                        let sound = Arc::new(sound);
                        view.clip_sound_draft_path = Some(sound.source().to_path_buf());
                        if startup {
                            view.clip_sound_active = Some(Arc::clone(&sound));
                        }
                        view.clip_sound_draft = Some(sound);
                        view.clip_sound_status = "Clip sound ready.".into();
                    }
                    Err(error) => {
                        view.clip_sound_status = error.clone();
                        let _ = view.settings.path_policy().and_then(|paths| {
                            diagnostics_history::record(&paths, DiagnosticSeverity::Warning, &error)
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn browse_clip_sound(&mut self, cx: &mut Context<Self>) {
        if self.clip_sound_busy {
            return;
        }
        self.clip_sound_busy = true;
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose a WAV, MP3 or OGG clip sound".into()),
        });
        cx.spawn(async move |this, cx| {
            let result = picker.await;
            let _ = this.update(cx, |view, cx| {
                view.clip_sound_busy = false;
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            view.prepare_clip_sound(path, false, cx);
                        }
                    }
                    Ok(Err(error)) => {
                        view.clip_sound_status = format!("Could not choose sound: {error}")
                    }
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn apply_clip_sound(&mut self, cx: &mut Context<Self>) {
        if self.clip_sound_busy {
            return;
        }
        if let Some(path) = &self.clip_sound_draft_path {
            let result = self
                .clip_sound_draft
                .as_ref()
                .filter(|sound| sound.source() == path)
                .ok_or_else(|| "Browse to an available sound before applying.".to_string())
                .and_then(|sound| sound.validate());
            if let Err(error) = result {
                self.clip_sound_status = error;
                cx.notify();
                return;
            }
        }
        let mut candidate = self.settings.clone();
        candidate.clip_sound_path = self.clip_sound_draft_path.clone();
        match candidate.save() {
            Ok(()) => {
                self.settings = candidate;
                self.clip_sound_active = self.clip_sound_draft.clone();
                if self.settings.clip_sound_path.is_none()
                    && (1..100).contains(&self.settings.clip_sound_volume)
                    && self.default_clip_sound.is_none()
                {
                    self.prepare_default_clip_sound(None, cx);
                }
                self.clip_sound_status = "Clip sound saved.".into();
            }
            Err(error) => self.clip_sound_status = format!("Could not save clip sound: {error}"),
        }
        cx.notify();
    }

    fn render_clip_volume(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let accent = palette::accent(self.settings.accent_color.rgb());
        let bounds = self.volume_bounds.clone();
        let volume = self.clip_volume_draft;
        let track = gpui::canvas(
            move |rect, _, _| bounds.set(Some(rect)),
            move |rect, (), window, _| {
                let y = rect.top() + rect.size.height * 0.5;
                let width = rect.size.width * (volume as f32 / 100.0);
                let track = Bounds::new(
                    gpui::point(rect.left(), y - px(2.)),
                    size(rect.size.width, px(4.)),
                );
                window.paint_quad(gpui::fill(
                    track,
                    rgb(palette::color(palette::BORDER_STRONG)),
                ));
                let progress =
                    Bounds::new(gpui::point(rect.left(), y - px(2.)), size(width, px(4.)));
                window.paint_quad(gpui::fill(progress, rgb(accent)));
                let x = (rect.left() + width - px(4.)).clamp(rect.left(), rect.right() - px(8.));
                window.paint_quad(gpui::fill(
                    Bounds::new(gpui::point(x, y - px(8.)), size(px(8.), px(16.))),
                    rgb(palette::color(palette::HIGHLIGHT)),
                ));
            },
        )
        .size_full();
        div()
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(palette::color(palette::MUTED)))
                    .child("Volume"),
            )
            .child(
                div()
                    .id("clip-volume-slider")
                    .w(px(180.))
                    .h(px(26.))
                    .track_focus(&self.volume_focus)
                    .cursor_pointer()
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|view, event: &gpui::MouseDownEvent, window, cx| {
                            window.focus(&view.volume_focus, cx);
                            view.volume_dragging = true;
                            view.update_clip_volume(event.position, cx);
                        }),
                    )
                    .capture_key_down(cx.listener(|view, event: &gpui::KeyDownEvent, _, cx| {
                        let next = match event.keystroke.key.as_str() {
                            "left" | "down" => view.clip_volume_draft.saturating_sub(1),
                            "right" | "up" => (view.clip_volume_draft + 1).min(100),
                            "home" => 0,
                            "end" => 100,
                            _ => return,
                        };
                        cx.stop_propagation();
                        view.clip_volume_draft = next;
                        view.save_clip_volume(cx);
                    }))
                    .child(track),
            )
            .child(
                div()
                    .w(px(42.))
                    .text_sm()
                    .text_color(rgb(palette::color(palette::TEXT)))
                    .child(format!("{volume}%")),
            )
    }

    fn render_clip_sound_settings(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let name = self
            .clip_sound_draft_path
            .as_ref()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Default clippings sound".into());
        let enabled = self.settings.clip_sound_enabled;
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(palette::color(palette::MUTED)))
                            .child("Clip-save sound"),
                    )
                    .child(
                        div()
                            .id("clip-sound-toggle")
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(palette::color(palette::RAISED)))
                            .text_sm()
                            .cursor_pointer()
                            .on_click(cx.listener(move |view, _, _, cx| {
                                let mut candidate = view.settings.clone();
                                candidate.clip_sound_enabled = !enabled;
                                match candidate.save() {
                                    Ok(()) => {
                                        view.settings = candidate;
                                        view.clip_sound_status =
                                            "Clip sound preference saved.".into();
                                    }
                                    Err(error) => {
                                        view.clip_sound_status =
                                            format!("Could not save sound preference: {error}")
                                    }
                                }
                                cx.notify();
                            }))
                            .child(if enabled { "Enabled" } else { "Disabled" }),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_color(rgb(palette::color(palette::TEXT)))
                    .child(name),
            )
            .child(self.render_clip_volume(cx))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(self.clip_sound_button(
                        "sound-browse",
                        "Browse",
                        cx.listener(|view, _, _, cx| view.browse_clip_sound(cx)),
                    ))
                    .child(self.clip_sound_button(
                        "sound-preview",
                        "Preview",
                        cx.listener(|view, _, _, cx| {
                            if view.clip_sound_draft_path.is_none() {
                                view.preview_default_sound(cx);
                                return;
                            }
                            let result = view
                                .clip_sound_draft
                                .as_ref()
                                .ok_or_else(|| "Selected sound is unavailable.".to_string())
                                .and_then(|sound| sound.play_at_volume(view.clip_volume_draft));
                            view.clip_sound_status = result.err().unwrap_or_else(|| {
                                if view.clip_volume_draft == 0 {
                                    "Volume is 0%.".into()
                                } else {
                                    "Preview started.".into()
                                }
                            });
                            cx.notify();
                        }),
                    ))
                    .child(self.clip_sound_button(
                        "sound-reset",
                        "Use default",
                        cx.listener(|view, _, _, cx| {
                            if !view.clip_sound_busy {
                                view.clip_sound_draft_path = None;
                                view.clip_sound_draft = None;
                                view.clip_sound_status = "Default selected. Apply to save.".into();
                                cx.notify();
                            }
                        }),
                    ))
                    .child(self.clip_sound_button(
                        "sound-apply",
                        "Apply sound",
                        cx.listener(|view, _, _, cx| view.apply_clip_sound(cx)),
                    )),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(palette::color(palette::MUTED)))
                    .child(self.clip_sound_status.clone()),
            )
    }

    fn clip_sound_button(
        &self,
        id: &'static str,
        label: &'static str,
        listener: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> impl IntoElement {
        div()
            .id(id)
            .px_3()
            .py_1()
            .rounded_md()
            .bg(rgb(palette::color(palette::RAISED)))
            .text_sm()
            .text_color(rgb(palette::color(palette::TEXT)))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(palette::color(palette::SELECTED))))
            .on_click(listener)
            .child(label)
    }

    fn alert_toggle_row(
        &self,
        id: &'static str,
        label: &'static str,
        enabled: bool,
        which: u8,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(palette::color(palette::MUTED)))
                    .child(label),
            )
            .child(
                div()
                    .id(id)
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .bg(rgb(palette::color(if enabled {
                        palette::SELECTED
                    } else {
                        palette::RAISED
                    })))
                    .text_sm()
                    .text_color(rgb(palette::color(palette::TEXT)))
                    .cursor_pointer()
                    .on_click(
                        cx.listener(move |view, _, _, cx| view.toggle_alert_setting(which, cx)),
                    )
                    .child(if enabled { "On" } else { "Off" }),
            )
    }

    fn toggle_alert_setting(&mut self, which: u8, cx: &mut Context<Self>) {
        match which {
            0 => self.settings.notifications_enabled = !self.settings.notifications_enabled,
            1 => self.settings.notify_clip_saved = !self.settings.notify_clip_saved,
            2 => self.settings.notify_buffer_state = !self.settings.notify_buffer_state,
            3 => self.settings.notify_errors = !self.settings.notify_errors,
            _ => self.settings.notify_recovery = !self.settings.notify_recovery,
        }
        self.persist_settings(cx);
        cx.notify();
    }

    fn render_appearance_settings(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        div()
            .p_5()
            .rounded_lg()
            .bg(rgb(palette::color(palette::SURFACE)))
            .border_1()
            .border_color(rgb(palette::color(palette::BORDER)))
            .flex()
            .flex_col()
            .gap_3()
            .child(Self::settings_heading("Appearance and sound"))
            .child(div().flex().items_center().justify_between()
                .child(div().text_sm().text_color(rgb(palette::color(palette::MUTED))).child("Theme"))
                .child(self.settings_button("theme-cycle", self.settings.theme.label(), SettingControl::Theme, 1, cx)))
            .child(div().flex().items_center().justify_between()
                .child(div().text_sm().text_color(rgb(palette::color(palette::MUTED))).child("Accent color"))
                .child(div().flex().items_center().gap_3()
                    .child(div().text_xs().text_color(rgb(palette::accent(self.settings.accent_color.rgb()))).child(self.settings.accent_color.label()))
                    .child(self.settings_button("accent-cycle", "Change", SettingControl::AccentColor, 1, cx))))
            .child(div().flex().items_center().justify_between()
                .child(div().text_sm().text_color(rgb(palette::color(palette::MUTED))).child("Sound effects"))
                .child(self.settings_button("sound-effects-toggle", if self.settings.sound_effects_enabled { "Enabled" } else { "Disabled" }, SettingControl::SoundToggle, 1, cx)))
            .child(div().text_xs().text_color(rgb(palette::color(palette::SUBTLE))).child("The tray menu follows the selected theme. System sound cues follow the sound toggle."))
            .child(Self::settings_heading("Alerts"))
            .child(self.alert_toggle_row("alerts-master", "All notifications", self.settings.notifications_enabled, 0, cx))
            .child(self.alert_toggle_row("alert-clip-saved", "Clip saved", self.settings.notify_clip_saved, 1, cx))
            .child(self.alert_toggle_row("alert-buffer-state", "Buffer on / off", self.settings.notify_buffer_state, 2, cx))
            .child(self.alert_toggle_row("alert-errors", "Errors", self.settings.notify_errors, 3, cx))
            .child(self.alert_toggle_row("alert-recovery", "Recovery notices", self.settings.notify_recovery, 4, cx))
            .child(self.render_clip_sound_settings(cx))
    }

    fn refresh_displays(&mut self) {
        match crate::displays::enumerate() {
            Ok(displays) => {
                self.displays = displays;
                self.display_error = None;
            }
            Err(error) => {
                self.displays.clear();
                self.display_error = Some(error);
            }
        }
    }

    fn select_display(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if self.buffer_running {
            return;
        }
        let previous = std::mem::replace(&mut self.settings.display_id, id);
        if let Err(error) = self.settings.save() {
            self.settings.display_id = previous;
            self.display_error = Some(format!("Could not save display selection: {error}"));
        }
        cx.notify();
    }

    fn render_display_settings(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut rows = Vec::new();
        let mut options = vec![(None, "Primary display (default)".to_string())];
        options.extend(self.displays.iter().map(|d| {
            (
                Some(d.id.clone()),
                format!(
                    "{} | {} x {}{}",
                    d.name,
                    d.width,
                    d.height,
                    if d.primary { " | Primary" } else { "" }
                ),
            )
        }));
        for (index, (id, label)) in options.into_iter().enumerate() {
            let selected = self.settings.display_id == id;
            rows.push(
                div()
                    .id(format!("display-option-{index}"))
                    .p_2()
                    .rounded_md()
                    .bg(rgb(palette::color(if selected {
                        palette::SELECTED
                    } else {
                        palette::RAISED
                    })))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(icons::icon(
                        if selected { Icon::Check } else { Icon::Display },
                        17.,
                        palette::TEXT,
                    ))
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(palette::color(palette::TEXT)))
                            .child(label),
                    )
                    .when(!self.buffer_running, |element| {
                        element.cursor_pointer().on_click(
                            cx.listener(move |view, _, _, cx| view.select_display(id.clone(), cx)),
                        )
                    }),
            );
        }
        let missing = self
            .settings
            .display_id
            .as_ref()
            .is_some_and(|id| !self.displays.iter().any(|d| &d.id == id));
        div().p_5().rounded_lg().bg(rgb(palette::color(palette::SURFACE))).flex().flex_col().gap_2()
            .child(div().flex().items_center().justify_between()
                .child(Self::settings_heading("Capture display"))
                .child(div().id("refresh-displays").cursor_pointer().flex().items_center().gap_1()
                    .child(icons::icon(Icon::Refresh, 16., palette::TEXT)).child("Refresh displays")
                    .on_click(cx.listener(|view, _, _, cx| { view.refresh_displays(); cx.notify(); }))))
            .child(div().text_xs().text_color(rgb(palette::color(palette::SUBTLE))).child(
                if self.buffer_running { "Stop capture to change the display." } else { "Choose the display used for new capture sessions." }))
            .children(rows)
            .when_some(self.display_error.clone(), |el, error| el.child(div().text_xs().text_color(rgb(palette::color(palette::ERROR))).child(error)))
            .when(missing && self.display_error.is_none(), |el| el.child(div().text_xs().text_color(rgb(palette::color(palette::WARNING)))
                .child("The saved display is unavailable. Capture will use the primary display. Your selection is preserved.")))
    }

    fn render_lifecycle_settings(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mode = if self.settings.portable_mode {
            "Portable · executable-adjacent data"
        } else {
            "Normal · Windows user profile"
        };
        let data_path = if self.settings.portable_mode {
            crate::paths::PathPolicy::portable_data_directory()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|error| error)
        } else {
            crate::paths::PathPolicy::settings_path_for_mode(false)
                .map(|path| path.display().to_string())
                .unwrap_or_else(|error| error)
        };
        let startup_label = if self.settings.launch_at_startup {
            "Enabled"
        } else {
            "Disabled"
        };
        div().p_5().rounded_lg().bg(rgb(palette::color(palette::SURFACE))).border_1().border_color(rgb(palette::color(palette::BORDER))).flex().flex_col().gap_3()
            .child(Self::settings_heading("Application lifecycle"))
            .child(div().flex().items_center().justify_between().child(div().text_sm().text_color(rgb(palette::color(palette::MUTED))).child("Launch at Windows startup")).child(self.lifecycle_button("startup-toggle", startup_label, LifecycleAction::ToggleStartup, cx)))
            .child(div().text_xs().text_color(rgb(palette::color(palette::SUBTLE))).child("Uses the current-user Windows Run registry entry. No service or scheduled task is created."))
            .child(div().flex().items_center().justify_between().child(div().text_sm().text_color(rgb(palette::color(palette::MUTED))).child("Start minimized")).child(self.lifecycle_button("start-minimized-toggle", if self.settings.start_minimized { "Enabled" } else { "Disabled" }, LifecycleAction::ToggleStartMinimized, cx)))
            .child(div().text_xs().text_color(rgb(palette::color(palette::SUBTLE))).child("Open in the system tray on launch. Click the tray icon to show clippings."))
            .child(div().flex().items_center().justify_between().child(div().text_sm().text_color(rgb(palette::color(palette::MUTED))).child(format!("Storage mode: {mode}"))).child(self.lifecycle_button("portable-toggle", if self.settings.portable_mode { "Use normal mode" } else { "Enable portable mode" }, LifecycleAction::TogglePortable, cx)))
            .child(div().text_xs().text_color(rgb(palette::color(palette::SUBTLE))).child(format!("Active settings/data path: {data_path}")))
            .child(div().text_xs().text_color(rgb(palette::color(palette::SUBTLE))).child("Portable mode stores settings and clips in the executable folder's data directory. Modes remain separate; existing data is not moved. The executable folder must be writable."))
            .child(div().text_xs().text_color(if self.lifecycle_status.contains("failed") || self.lifecycle_status.contains("Could not") { rgb(palette::color(palette::ERROR)) } else { rgb(palette::color(palette::SECONDARY)) }).child(self.lifecycle_status.clone()))
    }

    fn lifecycle_button(
        &self,
        id: &'static str,
        label: &'static str,
        action: LifecycleAction,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        div()
            .id(id)
            .px_3()
            .py_1()
            .rounded_md()
            .bg(rgb(palette::color(palette::RAISED)))
            .text_color(rgb(palette::color(palette::TEXT)))
            .text_xs()
            .cursor_pointer()
            .on_click(cx.listener(move |view, _, _, cx| match action {
                LifecycleAction::ToggleStartup => {
                    view.set_launch_at_startup(!view.settings.launch_at_startup, cx)
                }
                LifecycleAction::ToggleStartMinimized => {
                    view.set_start_minimized(!view.settings.start_minimized, cx)
                }
                LifecycleAction::TogglePortable => {
                    view.switch_portable_mode(!view.settings.portable_mode, cx)
                }
            }))
            .child(label)
    }

    fn render_diagnostics(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let video = self
            .capture_worker
            .as_ref()
            .and_then(|worker| worker.video_stats().lock().ok().map(|stats| *stats));
        let rows = self
            .diagnostics_entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let color = match entry.severity {
                    DiagnosticSeverity::Info => 0xbeb5cc,
                    DiagnosticSeverity::Warning => 0xffcf83,
                    DiagnosticSeverity::Error => 0xffa7a7,
                    DiagnosticSeverity::Recovery => self.settings.accent_color.rgb(),
                };
                div()
                    .id(format!("diagnostic-entry-{index}"))
                    .w_full()
                    .p_3()
                    .rounded_md()
                    .bg(rgb(palette::color(palette::SURFACE)))
                    .flex()
                    .items_start()
                    .gap_3()
                    .child(
                        div()
                            .min_w(px(142.))
                            .text_xs()
                            .text_color(rgb(palette::color(palette::SUBTLE)))
                            .child(diagnostics_history::format_timestamp(entry.timestamp_ms)),
                    )
                    .child(
                        div()
                            .min_w(px(70.))
                            .text_xs()
                            .text_color(rgb(color))
                            .child(entry.severity.label()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .text_color(rgb(palette::color(palette::SECONDARY)))
                            .child(entry.description.clone()),
                    )
            })
            .collect::<Vec<_>>();
        let empty = self.diagnostics_entries.is_empty();
        div().w_full().flex_none().p_6().bg(rgb(palette::color(palette::BACKGROUND))).flex().flex_col().gap_4()
            .child(div().p_3().rounded_lg().bg(rgb(palette::color(palette::SURFACE)))
                .text_sm().text_color(rgb(palette::color(palette::SECONDARY)))
                .child(self.replay.lock().map(|session| {
                    let stats = session.stats();
                    format!("Replay buffer: {} packets · {:.1} MB retained", stats.packet_count, stats.bytes as f64 / (1024.0 * 1024.0))
                }).unwrap_or_else(|_| "Replay buffer unavailable".into()))
                .child(self.capture_status.clone()))
            .when_some(video, |element, stats| {
                let rates = stats.stage_rates().map(|(a, s, e)|
                    format!("Acquired {a:.2} FPS · submitted {s:.2} FPS · encoded {e:.2} FPS")
                ).unwrap_or_else(|| "Waiting for video measurements".into());
                let config = stats.encoder.map(|encoder| format!(
                    "NVENC {} · {} / {} · {} × {} · target {} bps · max {} bps · buffer {} bits · {} · preset ID {:?} · RC ID {:?}",
                    encoder.preset, encoder.tune, encoder.rate_control, encoder.width, encoder.height,
                    encoder.target_bps, encoder.max_bps, encoder.buffer_bits, encoder.input_format,
                    encoder.effective_preset_id, encoder.effective_rc_id,
                )).unwrap_or_default();
                element.child(div().p_3().rounded_lg().bg(rgb(palette::color(palette::SURFACE)))
                    .flex().flex_col().gap_1().text_sm().text_color(rgb(palette::color(palette::SECONDARY)))
                    .child(format!("Video · configured {} FPS", stats.configured_fps))
                    .child(rates)
                    .child(format!("DXGI {} · distinct present timestamps {} · GPU copies {} · pending replacements {} · static refreshes {}",
                        stats.acquired_frames, stats.distinct_present_timestamps, stats.copied_frames,
                        stats.replaced_pending_frames, stats.static_refresh_frames))
                    .child(format!("Encoded PTS FPS {:?} · long intervals {} · nonmonotonic {} · maximum interval {} µs",
                        stats.timestamp_fps.map(|fps| (fps * 100.0).round() / 100.0),
                        stats.long_pts_intervals, stats.nonmonotonic_pts, stats.max_pts_interval_us))
                    .child("Capture and encoding run inline. No frame handoff is used.")
                    .child(format!("CPU call time totals (ms): acquire wait {:.1}, copy {:.1}, compose/copy {:.1}, submit {:.1}, receive {:.1}, replay lock wait {:.1}",
                        stats.acquire_wait_ns as f64 / 1e6, stats.copy_enqueue_ns as f64 / 1e6,
                        stats.compose_and_copy_enqueue_ns as f64 / 1e6, stats.submit_ns as f64 / 1e6,
                        stats.receive_ns as f64 / 1e6, stats.replay_lock_wait_ns as f64 / 1e6))
                    .child(config))
            })
            .child(div().flex().items_center().justify_between()
                .child(div().flex().flex_col().gap_1().child(div().text_2xl().text_color(rgb(palette::color(palette::TEXT))).child("Diagnostics history")).child(div().text_xs().text_color(rgb(palette::color(palette::SUBTLE))).child("Bounded app events. Session audio JSONL files are stored in the same diagnostics folder.")))
                .child(div().flex().gap_2()
                    .child(div().id("open-diagnostics-folder").px_3().py_2().rounded_md().bg(rgb(palette::color(palette::RAISED))).text_color(rgb(palette::color(palette::TEXT))).text_xs().cursor_pointer().on_click(cx.listener(|view, _, _, cx| view.open_diagnostics_folder(cx))).child("Open folder"))
                    .child(div().id("clear-diagnostics-history").px_3().py_2().rounded_md().bg(rgb(palette::color(palette::BORDER))).text_color(rgb(0xffc2aa)).text_xs().cursor_pointer().on_click(cx.listener(|view, _, _, cx| view.clear_diagnostics_history(cx))).child("Clear history"))))
            .when(empty, |element| element.child(div().w_full().p_6().rounded_lg().bg(rgb(palette::color(palette::SURFACE))).text_sm().text_color(rgb(palette::color(palette::MUTED))).child("No application events have been recorded yet.")))
            .children(rows)
            .when(!self.diagnostics_status.is_empty(), |element| element.child(div().text_xs().text_color(rgb(palette::color(palette::ERROR))).child(self.diagnostics_status.clone())))
    }

    fn render_confirmation(&self, cx: &mut Context<Self>) -> Option<Div> {
        let (title, detail, confirm_label) = match self.pending_confirmation.as_ref()? {
            ConfirmAction::DeleteClip(path) => (
                "Delete this clip?",
                format!("This permanently deletes only {}. Other files are untouched.", path.file_name().unwrap_or_default().to_string_lossy()),
                "Delete clip",
            ),
            ConfirmAction::ClearHistory => (
                "Clear application history?",
                "Only app-events.jsonl will be removed. Clips and recording session diagnostics are kept.".into(),
                "Clear history",
            ),
        };
        Some(
            div()
                .absolute()
                .top(px(100.))
                .right(px(80.))
                .w(px(480.))
                .p_5()
                .rounded_lg()
                .bg(rgb(palette::color(palette::RAISED)))
                .border_1()
                .border_color(rgb(palette::color(palette::BORDER_STRONG)))
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .text_lg()
                        .text_color(rgb(palette::color(palette::TEXT)))
                        .child(title),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(palette::color(palette::SECONDARY)))
                        .child(detail),
                )
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            div()
                                .id("confirmation-cancel")
                                .px_3()
                                .py_2()
                                .rounded_md()
                                .bg(rgb(palette::color(palette::RAISED)))
                                .text_color(rgb(palette::color(palette::TEXT)))
                                .text_xs()
                                .cursor_pointer()
                                .on_click(
                                    cx.listener(|view, _, _, cx| view.cancel_confirmation(cx)),
                                )
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(icons::icon(Icon::Close, 14., palette::TEXT))
                                .child("Cancel"),
                        )
                        .child(
                            div()
                                .id("confirmation-accept")
                                .px_3()
                                .py_2()
                                .rounded_md()
                                .bg(rgb(palette::color(palette::SELECTED)))
                                .text_color(rgb(palette::color(palette::TEXT)))
                                .text_xs()
                                .cursor_pointer()
                                .on_click(
                                    cx.listener(|view, _, _, cx| view.confirm_pending_action(cx)),
                                )
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(icons::icon(Icon::Check, 14., palette::TEXT))
                                .child(confirm_label),
                        ),
                ),
        )
    }

    fn render_storage_settings(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let directory = self
            .settings
            .path_policy()
            .map(|paths| paths.clip_directory().display().to_string())
            .unwrap_or_else(|error| format!("Unavailable: {error}"));
        let clip_total = self
            .clip_storage_bytes
            .map(format_size)
            .unwrap_or_else(|| "Unavailable".into());
        let free_space = self
            .available_free_bytes
            .map(format_size)
            .unwrap_or_else(|| "Unavailable".into());
        let count = self
            .clip_storage_count
            .map(|n| n.to_string())
            .unwrap_or_else(|| "Unavailable".into());
        let capacity = self
            .volume_total_bytes
            .map(format_size)
            .unwrap_or_else(|| "Unavailable".into());
        div()
            .p_5()
            .rounded_lg()
            .bg(rgb(palette::color(palette::SURFACE)))
            .border_1()
            .border_color(rgb(palette::color(palette::BORDER)))
            .flex()
            .flex_col()
            .gap_3()
            .child(Self::settings_heading("Clip storage"))
            .child(div().text_xs().text_color(rgb(palette::color(palette::SECONDARY))).child(format!("Configured folder: {directory}")))
            .child(div().text_xs().text_color(rgb(palette::color(palette::MUTED))).child(format!("Clips: {count} | {clip_total} used")))
            .child(div().text_xs().text_color(rgb(palette::color(palette::MUTED))).child(format!("Destination volume: {free_space} free / {capacity} total")))
            .when_some(self.storage_warning.clone(), |element, warning| {
                element.child(div().text_xs().text_color(rgb(palette::color(palette::ERROR))).child(warning))
            })
            .child(div().text_xs().text_color(rgb(palette::color(palette::SUBTLE))).child("Changing this folder affects new exports, Pins, diagnostics, and Library scans. Existing clips remain in their old folder."))
            .child(div().text_xs().text_color(if self.buffer_running { rgb(0xffc2aa) } else { rgb(palette::color(palette::SUBTLE)) }).child(if self.buffer_running { "Stop capture to change the clip folder." } else { "The selected folder must be available and writable. Exports are never redirected." }))
            .child(div().flex().gap_2()
            .child(div().id("choose-clip-folder").px_3().py_2().rounded_md().bg(if self.buffer_running { rgb(palette::color(palette::RAISED)) } else { rgb(palette::color(palette::SELECTED)) }).text_color(rgb(palette::color(palette::TEXT))).text_xs().cursor_pointer().on_click(cx.listener(|view, _, _, cx| view.choose_clip_directory(cx))).child("Choose folder"))
                .child(div().id("default-clip-folder").px_3().py_2().rounded_md().bg(rgb(palette::color(palette::RAISED))).text_color(rgb(palette::color(palette::TEXT))).text_xs().cursor_pointer().on_click(cx.listener(|view, _, _, cx| view.reset_clip_directory(cx))).child("Use default")))
    }

    fn render_hotkey_settings(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let rows = HotkeyAction::ALL
            .into_iter()
            .map(|action| {
                let binding = self.settings.hotkeys.binding(action);
                let listening = self.listening_hotkey == Some(action);
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .text_color(rgb(palette::color(palette::MUTED)))
                            .child(action.label()),
                    )
                    .child(
                        div()
                            .id(format!("hotkey-field-{action:?}"))
                            .w(px(140.))
                            .h(px(34.))
                            .px_3()
                            .flex()
                            .items_center()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(palette::color(if listening {
                                palette::HIGHLIGHT
                            } else {
                                palette::BORDER_STRONG
                            })))
                            .bg(rgb(palette::color(palette::SURFACE)))
                            .text_sm()
                            .text_color(rgb(palette::color(palette::TEXT)))
                            .cursor_pointer()
                            .when(listening, |field| {
                                field
                                    .track_focus(&self.hotkey_focus)
                                    .capture_key_down(cx.listener(
                                        |view, event: &gpui::KeyDownEvent, _, cx| {
                                            view.capture_hotkey(event, cx)
                                        },
                                    ))
                            })
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.listen_hotkey(action, window, cx)
                            }))
                            .child(binding.display()),
                    )
                    .child(
                        div()
                            .id(format!("hotkey-clear-{action:?}"))
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .text_xs()
                            .text_color(rgb(palette::color(palette::TEXT)))
                            .when(binding.is_bound(), |button| {
                                button
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgb(palette::color(palette::RAISED))))
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.set_hotkey(
                                            action,
                                            crate::settings::HotkeyBinding::unbound(),
                                            cx,
                                        )
                                    }))
                            })
                            .child("Clear"),
                    )
            })
            .collect::<Vec<_>>();
        div().p_5().rounded_lg().bg(rgb(palette::color(palette::SURFACE)))
            .border_1().border_color(rgb(palette::color(palette::BORDER)))
            .flex().flex_col().gap_3()
            .child(Self::settings_heading("Global hotkeys"))
            .child(div().text_xs().text_color(rgb(palette::color(palette::SUBTLE)))
                .child("Click a shortcut field and press a key combination. Clear disables the shortcut. Unmodified keys are also global."))
            .children(rows)
            .child(div().text_xs().text_color(if self.hotkey_status.contains("failed") || self.hotkey_status.contains("conflict") || self.hotkey_status.contains("Could not") { rgb(palette::color(palette::ERROR)) } else { rgb(palette::color(palette::SECONDARY)) }).child(self.hotkey_status.clone()))
    }

    fn render_audio_settings(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let audio = &self.settings.audio;
        let mut playback_rows = Vec::new();
        let default = audio
            .playback_devices
            .iter()
            .find(|device| device.device_id.is_empty());
        playback_rows.push(self.playback_device_row(
            String::new(),
            "Windows default playback output".into(),
            default.is_some_and(|device| device.enabled),
            default.map_or(100, |device| device.volume_percent),
            "playback-default".into(),
            cx,
        ));
        for (index, endpoint) in self.playback_endpoints.iter().enumerate() {
            let preference = audio
                .playback_devices
                .iter()
                .find(|device| device.device_id == endpoint.device_id);
            playback_rows.push(self.playback_device_row(
                endpoint.device_id.clone(),
                endpoint.name.clone(),
                preference.is_some_and(|device| device.enabled),
                preference.map_or(100, |device| device.volume_percent),
                format!("playback-{index}"),
                cx,
            ));
        }
        for (index, preference) in
            audio
                .playback_devices
                .iter()
                .enumerate()
                .filter(|(_, device)| {
                    device.enabled
                        && !device.device_id.is_empty()
                        && !self
                            .playback_endpoints
                            .iter()
                            .any(|endpoint| endpoint.device_id == device.device_id)
                })
        {
            playback_rows.push(self.playback_device_row(
                preference.device_id.clone(),
                format!(
                    "Unavailable playback output · {}",
                    short_device_id(&preference.device_id)
                ),
                true,
                preference.volume_percent,
                format!("playback-missing-{index}"),
                cx,
            ));
        }

        let microphone = self.microphone_title(audio.microphone_device_id.as_deref());
        let fallback = self.microphone_title(audio.fallback_microphone_device_id.as_deref());
        let monitor_output = self.playback_title(audio.monitor_output_device_id.as_deref());
        let monitor_endpoint_id = audio.monitor_output_device_id.as_deref().or_else(|| {
            self.playback_endpoints
                .iter()
                .find(|endpoint| endpoint.is_default)
                .map(|endpoint| endpoint.device_id.as_str())
        });
        let same_monitor_output = audio.monitoring_enabled
            && audio.playback_devices.iter().any(|device| {
                device.enabled
                    && (device.device_id.is_empty()
                        && self
                            .playback_endpoints
                            .iter()
                            .any(|endpoint| endpoint.is_default)
                        || monitor_endpoint_id == Some(device.device_id.as_str()))
            });
        let error = self.audio_devices_error.clone();

        div()
            .p_5()
            .rounded_lg()
            .bg(rgb(palette::color(palette::SURFACE)))
            .border_1()
            .border_color(rgb(palette::color(palette::BORDER)))
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(Self::settings_heading("Audio devices"))
                    .child(self.audio_action_button(
                        "audio-refresh".into(),
                        "Refresh devices",
                        AudioAction::RefreshDevices,
                        cx,
                    )),
            )
            .when_some(error, |element, error| {
                element.child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette::color(palette::ERROR)))
                        .child(error),
                )
            })
            .when_some(self.audio_change_notice.clone(), |element, notice| {
                element.child(div().text_xs().text_color(rgb(palette::color(palette::WARNING))).child(notice))
            })
            .when(audio.microphone_device_id.is_none(), |element| {
                element.child(div().text_xs().text_color(rgb(palette::color(palette::WARNING)))
                    .child("No microphone is routed. Select a microphone before starting capture; its volume applies on the next start."))
            })
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(palette::color(palette::SUBTLE)))
                    .child("Device and volume changes apply after capture restarts. Missing saved devices stay selected until you change them here."),
            )
            .child(div().mt_1().text_xs().text_color(rgb(palette::color(palette::SECONDARY))).child("PLAYBACK OUTPUTS · SELECT ANY NUMBER"))
            .children(playback_rows)
            .child(self.audio_selection_row(
                "Microphone",
                microphone,
                AudioAction::CycleMicrophone(-1),
                AudioAction::CycleMicrophone(1),
                "microphone",
                cx,
            ))
            .child(self.audio_action_button(
                "use-default-microphone".into(),
                "Use Windows default microphone",
                AudioAction::UseDefaultMicrophone,
                cx,
            ))
            .child(self.audio_volume_row(
                "Microphone volume",
                audio.microphone_volume_percent,
                AudioAction::AdjustMicrophoneVolume(-5),
                AudioAction::AdjustMicrophoneVolume(5),
                "microphone-volume",
                cx,
            ))
            .child(self.audio_selection_row(
                "Fallback microphone",
                fallback,
                AudioAction::CycleFallbackMicrophone(-1),
                AudioAction::CycleFallbackMicrophone(1),
                "fallback-microphone",
                cx,
            ))
            .child(self.audio_volume_row(
                "Fallback microphone volume",
                audio.fallback_microphone_volume_percent,
                AudioAction::AdjustFallbackVolume(-5),
                AudioAction::AdjustFallbackVolume(5),
                "fallback-microphone-volume",
                cx,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_sm().text_color(rgb(palette::color(palette::MUTED))).child("Microphone monitoring"))
                    .child(self.audio_action_button(
                        "monitor-toggle".into(),
                        if audio.monitoring_enabled { "Enabled" } else { "Disabled" },
                        AudioAction::ToggleMonitoring,
                        cx,
                    )),
            )
            .when(audio.monitoring_enabled, |element| {
                element.child(self.audio_selection_row(
                    "Monitor output",
                    monitor_output,
                    AudioAction::CycleMonitorOutput(-1),
                    AudioAction::CycleMonitorOutput(1),
                    "monitor-output",
                    cx,
                )).child(div().text_xs().text_color(rgb(palette::color(palette::SECONDARY))).child(self.monitor_status.clone()))
            })
            .when(same_monitor_output, |element| {
                element.child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette::color(palette::WARNING)))
                        .child("Monitoring cannot use an output that is also selected for playback loopback capture. Choose another monitor output."),
                )
            })
    }

    fn playback_device_row(
        &self,
        device_id: String,
        name: String,
        enabled: bool,
        volume_percent: u32,
        row_id: String,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(self.audio_action_button(
                format!("{row_id}-toggle"),
                if enabled { "✓" } else { "○" },
                AudioAction::TogglePlayback(device_id.clone()),
                cx,
            ))
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(if enabled {
                        rgb(palette::color(palette::TEXT))
                    } else {
                        rgb(palette::color(palette::MUTED))
                    })
                    .child(name),
            )
            .child(self.audio_action_button(
                format!("{row_id}-volume-down"),
                "−",
                AudioAction::AdjustPlaybackVolume(device_id.clone(), -5),
                cx,
            ))
            .child(
                div()
                    .w(px(42.))
                    .text_center()
                    .text_xs()
                    .text_color(rgb(palette::color(palette::SECONDARY)))
                    .child(format!("{volume_percent}%")),
            )
            .child(self.audio_action_button(
                format!("{row_id}-volume-up"),
                "+",
                AudioAction::AdjustPlaybackVolume(device_id, 5),
                cx,
            ))
    }

    fn audio_selection_row(
        &self,
        label: &'static str,
        value: String,
        previous: AudioAction,
        next: AudioAction,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        div()
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(palette::color(palette::MUTED)))
                    .child(label),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(self.audio_action_button(format!("{id}-previous"), "‹", previous, cx))
                    .child(
                        div()
                            .w(px(190.))
                            .text_center()
                            .text_xs()
                            .text_color(rgb(palette::color(palette::TEXT)))
                            .child(value),
                    )
                    .child(self.audio_action_button(format!("{id}-next"), "›", next, cx)),
            )
    }

    fn audio_volume_row(
        &self,
        label: &'static str,
        volume_percent: u32,
        down: AudioAction,
        up: AudioAction,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        div()
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(icons::icon(Icon::Volume, 16., palette::TEXT))
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(palette::color(palette::MUTED)))
                            .child(label),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(self.audio_action_button(format!("{id}-down"), "−", down, cx))
                    .child(
                        div()
                            .w(px(70.))
                            .text_center()
                            .text_xs()
                            .text_color(rgb(palette::color(palette::TEXT)))
                            .child(format!("{volume_percent}%")),
                    )
                    .child(self.audio_action_button(format!("{id}-up"), "+", up, cx)),
            )
    }

    fn audio_action_button(
        &self,
        id: String,
        label: &'static str,
        action: AudioAction,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let icon = if id.ends_with("-down") {
            Some(Icon::Minus)
        } else if id.ends_with("-up") {
            Some(Icon::Plus)
        } else if id.ends_with("-previous") {
            Some(Icon::ChevronLeft)
        } else if id.ends_with("-next") {
            Some(Icon::Chevron)
        } else if id == "audio-refresh" {
            Some(Icon::Refresh)
        } else {
            None
        };
        let on_click = cx.listener(move |view, _, _, cx| match &action {
            AudioAction::TogglePlayback(device_id) => {
                view.toggle_playback_device(device_id.clone(), cx)
            }
            AudioAction::AdjustPlaybackVolume(device_id, delta) => {
                view.adjust_playback_volume(device_id.clone(), *delta, cx)
            }
            AudioAction::CycleMicrophone(delta) => view.cycle_microphone(false, *delta, cx),
            AudioAction::CycleFallbackMicrophone(delta) => view.cycle_microphone(true, *delta, cx),
            AudioAction::AdjustMicrophoneVolume(delta) => view.adjust_microphone_volume(*delta, cx),
            AudioAction::AdjustFallbackVolume(delta) => view.adjust_fallback_volume(*delta, cx),
            AudioAction::ToggleMonitoring => view.toggle_monitoring(cx),
            AudioAction::CycleMonitorOutput(delta) => view.cycle_monitor_output(*delta, cx),
            AudioAction::RefreshDevices => view.reload_audio_devices(cx),
            AudioAction::UseDefaultMicrophone => view.select_default_microphone(cx),
        });
        div()
            .id(id)
            .min_w(px(28.))
            .h(px(28.))
            .px_2()
            .rounded_md()
            .bg(rgb(palette::color(palette::RAISED)))
            .text_color(rgb(palette::color(palette::TEXT)))
            .text_xs()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .on_click(on_click)
            .when_some(icon, |element, icon| {
                element.child(icons::icon(icon, 15., palette::TEXT))
            })
            .when(icon.is_none(), |element| element.child(label))
    }

    fn microphone_title(&self, device_id: Option<&str>) -> String {
        match device_id {
            None => "Not selected".into(),
            Some(id) => self
                .microphone_endpoints
                .iter()
                .find(|endpoint| endpoint.device_id == id)
                .map(|endpoint| endpoint.name.clone())
                .unwrap_or_else(|| format!("Unavailable microphone · {}", short_device_id(id))),
        }
    }

    fn playback_title(&self, device_id: Option<&str>) -> String {
        match device_id {
            None => "Windows default output".into(),
            Some(id) => self
                .playback_endpoints
                .iter()
                .find(|endpoint| endpoint.device_id == id)
                .map(|endpoint| endpoint.name.clone())
                .unwrap_or_else(|| format!("Unavailable output · {}", short_device_id(id))),
        }
    }

    fn settings_button(
        &self,
        id: &'static str,
        label: &'static str,
        control: SettingControl,
        direction: i32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let icon = if id.ends_with("-down") {
            Some(Icon::Minus)
        } else if id.ends_with("-up") {
            Some(Icon::Plus)
        } else {
            None
        };
        let on_click = cx.listener(move |view, _, _, cx| match control {
            SettingControl::Resolution => view.adjust_resolution(direction, cx),
            SettingControl::NvencPreset => view.adjust_nvenc_preset(direction, cx),
            SettingControl::AccentColor => view.cycle_accent_color(cx),
            SettingControl::Theme => {
                view.settings.theme = view.settings.theme.next();
                view.apply_theme();
                view.persist_settings(cx);
                cx.notify();
            }
            SettingControl::SoundToggle => view.toggle_sound_effects(cx),
        });
        div()
            .id(id)
            .min_w(px(32.))
            .px_2()
            .h(px(30.))
            .rounded_md()
            .bg(rgb(palette::color(palette::RAISED)))
            .text_color(rgb(palette::color(palette::TEXT)))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|style| style.bg(rgb(palette::color(palette::SELECTED))))
            .on_click(on_click)
            .when_some(icon, |element, icon| {
                element.child(icons::icon(icon, 15., palette::TEXT))
            })
            .when(icon.is_none(), |element| element.child(label))
    }

    fn persist_settings(&mut self, cx: &mut Context<Self>) {
        if let Err(error) = self.settings.save() {
            self.capture_status = format!("Could not save settings: {error}");
        } else {
            self.capture_status = "Settings saved".into();
        }
        self.sync_microphone_monitor(cx);
    }

    fn sync_microphone_monitor(&mut self, cx: &mut Context<Self>) {
        let settings = &self.settings.audio;
        let desired = settings.monitoring_enabled.then(|| settings.clone());
        if desired == self.monitor_settings {
            return;
        }
        self.monitor_generation = self.monitor_generation.wrapping_add(1);
        let generation = self.monitor_generation;
        self.microphone_monitor.take();
        self.monitor_settings = desired.clone();
        self.monitor_status = String::new();
        let Some(settings) = desired else { return };
        match crate::microphone_monitor::MicrophoneMonitor::start(settings) {
            Ok(monitor) => self.microphone_monitor = Some(monitor),
            Err(error) => {
                self.monitor_status = error;
                return;
            }
        }
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let keep = this
                    .update(cx, |view, cx| {
                        if view.monitor_generation != generation {
                            return false;
                        }
                        let Some(monitor) = &view.microphone_monitor else {
                            return false;
                        };
                        let status = monitor.status();
                        if status != view.monitor_status {
                            view.monitor_status = status.clone();
                            if let Ok(paths) = view.settings.path_policy() {
                                let severity = if status.contains("unavailable")
                                    || status.contains("disconnected")
                                    || status.contains("also captured")
                                {
                                    DiagnosticSeverity::Warning
                                } else {
                                    DiagnosticSeverity::Info
                                };
                                let _ = diagnostics_history::record(
                                    &paths,
                                    severity,
                                    format!("Microphone monitoring: {status}"),
                                );
                            }
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    fn refresh_audio_devices(&mut self) {
        if self.audio_devices_loaded {
            return;
        }
        let results = std::thread::Builder::new()
            .name("clippings-audio-device-enumeration".into())
            .spawn(|| {
                (
                    enumerate_audio_endpoints(CaptureKind::PlaybackLoopback),
                    enumerate_audio_endpoints(CaptureKind::Microphone),
                )
            })
            .and_then(|worker| {
                worker
                    .join()
                    .map_err(|_| std::io::Error::other("audio endpoint enumeration panicked"))
            });
        let (playback, microphones) = match results {
            Ok(results) => results,
            Err(error) => {
                self.audio_devices_error =
                    Some(format!("Could not enumerate audio devices: {error}"));
                self.audio_devices_loaded = true;
                return;
            }
        };
        let mut errors = Vec::new();
        self.playback_endpoints = playback.unwrap_or_else(|error| {
            errors.push(format!("Playback outputs: {error}"));
            Vec::new()
        });
        self.microphone_endpoints = microphones.unwrap_or_else(|error| {
            errors.push(format!("Microphones: {error}"));
            Vec::new()
        });
        self.audio_devices_error = (!errors.is_empty()).then(|| errors.join(" · "));
        self.audio_devices_loaded = true;
    }

    fn reload_audio_devices(&mut self, cx: &mut Context<Self>) {
        self.audio_devices_loaded = false;
        self.refresh_audio_devices();
        cx.notify();
    }

    fn audio_change_allowed(&mut self, cx: &mut Context<Self>) -> bool {
        if self.buffer_running {
            self.audio_change_notice =
                Some("Stop capture before changing audio devices or levels.".into());
            cx.notify();
            false
        } else {
            self.audio_change_notice = None;
            true
        }
    }

    fn toggle_playback_device(&mut self, device_id: String, cx: &mut Context<Self>) {
        if !self.audio_change_allowed(cx) {
            return;
        }
        if let Some(preference) = self
            .settings
            .audio
            .playback_devices
            .iter_mut()
            .find(|preference| preference.device_id == device_id)
        {
            preference.enabled = !preference.enabled;
        } else {
            self.settings
                .audio
                .playback_devices
                .push(PlaybackDeviceSetting {
                    device_id,
                    enabled: true,
                    volume_percent: 100,
                });
        }
        self.persist_settings(cx);
        cx.notify();
    }

    fn adjust_playback_volume(&mut self, device_id: String, delta: i32, cx: &mut Context<Self>) {
        if !self.audio_change_allowed(cx) {
            return;
        }
        let preferences = &mut self.settings.audio.playback_devices;
        if let Some(preference) = preferences
            .iter_mut()
            .find(|preference| preference.device_id == device_id)
        {
            preference.volume_percent =
                (preference.volume_percent as i32 + delta).clamp(0, 200) as u32;
        } else {
            preferences.push(PlaybackDeviceSetting {
                device_id,
                enabled: false,
                volume_percent: (100 + delta).clamp(0, 200) as u32,
            });
        }
        self.persist_settings(cx);
        cx.notify();
    }

    fn select_default_microphone(&mut self, cx: &mut Context<Self>) {
        if !self.audio_change_allowed(cx) {
            return;
        }
        let Some(endpoint) = self
            .microphone_endpoints
            .iter()
            .find(|endpoint| endpoint.is_default)
        else {
            self.audio_devices_error = Some("Windows has no available default microphone. Refresh devices or select one manually.".into());
            cx.notify();
            return;
        };
        let id = endpoint.device_id.clone();
        self.settings.audio.microphone_device_id = Some(id.clone());
        if self.settings.audio.fallback_microphone_device_id.as_ref() == Some(&id) {
            self.settings.audio.fallback_microphone_device_id = None;
        }
        self.persist_settings(cx);
        cx.notify();
    }

    fn cycle_microphone(&mut self, fallback: bool, direction: i32, cx: &mut Context<Self>) {
        if !self.audio_change_allowed(cx) {
            return;
        }
        let current = if fallback {
            self.settings.audio.fallback_microphone_device_id.clone()
        } else {
            self.settings.audio.microphone_device_id.clone()
        };
        let primary = self.settings.audio.microphone_device_id.clone();
        let mut options = vec![None];
        for endpoint in &self.microphone_endpoints {
            if !fallback || primary.as_deref() != Some(endpoint.device_id.as_str()) {
                options.push(Some(endpoint.device_id.clone()));
            }
        }
        if let Some(saved) = &current
            && !options.iter().any(|option| option.as_ref() == Some(saved))
        {
            options.push(Some(saved.clone()));
        }
        let index = options
            .iter()
            .position(|option| option == &current)
            .unwrap_or(0) as i32;
        let next = (index + direction).rem_euclid(options.len() as i32) as usize;
        let selected = options[next].clone();
        if fallback {
            self.settings.audio.fallback_microphone_device_id = selected;
        } else {
            self.settings.audio.microphone_device_id = selected;
            if self.settings.audio.fallback_microphone_device_id
                == self.settings.audio.microphone_device_id
            {
                self.settings.audio.fallback_microphone_device_id = None;
            }
        }
        self.settings.validate();
        self.persist_settings(cx);
        cx.notify();
    }

    fn adjust_microphone_volume(&mut self, delta: i32, cx: &mut Context<Self>) {
        if !self.audio_change_allowed(cx) {
            return;
        }
        self.settings.audio.microphone_volume_percent =
            (self.settings.audio.microphone_volume_percent as i32 + delta).clamp(0, 200) as u32;
        self.persist_settings(cx);
        cx.notify();
    }

    fn adjust_fallback_volume(&mut self, delta: i32, cx: &mut Context<Self>) {
        if !self.audio_change_allowed(cx) {
            return;
        }
        self.settings.audio.fallback_microphone_volume_percent =
            (self.settings.audio.fallback_microphone_volume_percent as i32 + delta).clamp(0, 200)
                as u32;
        self.persist_settings(cx);
        cx.notify();
    }

    fn toggle_monitoring(&mut self, cx: &mut Context<Self>) {
        if !self.settings.audio.monitoring_enabled
            && self.settings.audio.microphone_device_id.is_none()
        {
            self.capture_status = "Select a microphone before enabling monitoring".into();
            cx.notify();
            return;
        }
        self.settings.audio.monitoring_enabled = !self.settings.audio.monitoring_enabled;
        self.persist_settings(cx);
        cx.notify();
    }

    fn cycle_monitor_output(&mut self, direction: i32, cx: &mut Context<Self>) {
        if !self.audio_change_allowed(cx) {
            return;
        }
        let current = self.settings.audio.monitor_output_device_id.clone();
        let mut options = vec![None];
        options.extend(
            self.playback_endpoints
                .iter()
                .map(|endpoint| Some(endpoint.device_id.clone())),
        );
        if let Some(saved) = &current
            && !options.iter().any(|option| option.as_ref() == Some(saved))
        {
            options.push(Some(saved.clone()));
        }
        let index = options
            .iter()
            .position(|option| option == &current)
            .unwrap_or(0) as i32;
        let next = (index + direction).rem_euclid(options.len() as i32) as usize;
        self.settings.audio.monitor_output_device_id = options[next].clone();
        self.persist_settings(cx);
        cx.notify();
    }

    fn apply_recording_settings(&mut self, cx: &mut Context<Self>) {
        self.recording_success = None;
        let values = crate::settings::recording_input(
            self.recording_fields[0].read(cx).value(),
            self.recording_fields[1].read(cx).value(),
            self.recording_fields[2].read(cx).value(),
        );
        let (seconds, fps, mbps) = match values {
            Ok(values) => values,
            Err(error) => {
                self.recording_error = Some(error);
                cx.notify();
                return;
            }
        };
        if (seconds, fps, mbps)
            == (
                self.settings.replay_duration_seconds,
                self.settings.frame_rate,
                self.settings.video_bitrate_mbps,
            )
        {
            self.recording_error = None;
            return;
        }
        if self.save_in_progress || self.capture_stopping {
            self.recording_pending_apply = true;
            self.recording_error = None;
            self.capture_status = if self.save_in_progress {
                "Recording settings queued until the clip finishes saving…".into()
            } else {
                "Recording settings queued until capture finishes restarting…".into()
            };
            cx.notify();
            return;
        }
        let mut candidate = self.settings.clone();
        candidate.replay_duration_seconds = seconds;
        candidate.frame_rate = fps;
        candidate.video_bitrate_mbps = mbps;
        if self.buffer_running {
            let Some(worker) = self.capture_worker.take() else {
                self.recording_error =
                    Some("Capture worker is unavailable; settings were not applied.".into());
                cx.notify();
                return;
            };
            self.buffer_running = false;
            self.capture_phase = CapturePhase::Stopped;
            self.capture_stopping = true;
            if let Some(tray) = &self.tray_manager {
                tray.set_capture_running(false);
            }
            cx.notify();
            cx.spawn(async move |this, cx| {
                let stopped = cx
                    .background_executor()
                    .spawn(async move { worker.stop() })
                    .await;
                let _ = this.update(cx, |view, cx| {
                    view.capture_stopping = false;
                    match stopped {
                        Ok(()) => {
                            view.recording_pending_apply = false;
                            view.apply_recording_settings(cx);
                            view.set_capture_running(true, cx);
                        }
                        Err(error) => {
                            view.recording_error = Some(format!(
                                "Could not restart capture for the new settings: {error}"
                            ));
                            view.capture_status =
                                "Capture stopped; settings were not applied.".into();
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        if self.apply_recording_candidate(candidate) {
            cx.notify();
        }
    }

    fn apply_recording_candidate(&mut self, candidate: Settings) -> bool {
        if let Err(error) = candidate.save() {
            self.recording_error = Some(format!("Could not save recording settings: {error}"));
            return false;
        }
        let seconds = candidate.replay_duration_seconds;
        let replay_handle = Arc::clone(&self.replay);
        let mut replay = match replay_handle.lock() {
            Ok(replay) => replay,
            Err(_) => {
                self.recording_error =
                    Some("Could not reset the replay buffer because it is unavailable.".into());
                return false;
            }
        };
        self.settings = candidate;
        replay.set_retention(i64::from(seconds) * 1_000_000, 2 * 1024 * 1024 * 1024usize);
        self.recording_error = None;
        self.recording_notice_id = self.recording_notice_id.wrapping_add(1);
        let notice = self.recording_notice_id;
        self.recording_success = Some(notice);
        true
    }

    fn sync_recording_fields(&mut self, cx: &mut Context<Self>) {
        let values = [
            crate::settings::replay_minutes(self.settings.replay_duration_seconds),
            self.settings.frame_rate.to_string(),
            self.settings.video_bitrate_mbps.to_string(),
        ];
        for (field, value) in self.recording_fields.iter().zip(values) {
            field.update(cx, |field, cx| field.set_text(value, cx));
        }
        self.recording_error = None;
    }

    fn adjust_resolution(&mut self, direction: i32, cx: &mut Context<Self>) {
        if self.buffer_running {
            self.capture_status = "Stop capture before changing output resolution".into();
            cx.notify();
            return;
        }
        const VALUES: [CaptureResolution; 5] = [
            CaptureResolution::Native,
            CaptureResolution::R1280x720,
            CaptureResolution::R1920x1080,
            CaptureResolution::R2560x1440,
            CaptureResolution::R3840x2160,
        ];
        let index = VALUES
            .iter()
            .position(|value| *value == self.settings.capture_resolution)
            .unwrap_or(0) as i32;
        let next = (index + direction).clamp(0, VALUES.len() as i32 - 1) as usize;
        self.settings.capture_resolution = VALUES[next];
        self.persist_settings(cx);
        cx.notify();
    }

    fn adjust_nvenc_preset(&mut self, direction: i32, cx: &mut Context<Self>) {
        if self.buffer_running {
            self.capture_status = "Stop capture before changing the NVENC preset".into();
            cx.notify();
            return;
        }
        self.settings.nvenc_preset = self.settings.nvenc_preset.next(direction);
        self.persist_settings(cx);
        cx.notify();
    }

    fn cycle_accent_color(&mut self, cx: &mut Context<Self>) {
        self.settings.accent_color = self.settings.accent_color.next();
        self.persist_settings(cx);
        cx.notify();
    }

    fn apply_theme(&mut self) {
        self.resolved_theme = self.settings.theme.resolve();
        if let Some(tray) = &self.tray_manager {
            tray.set_theme(self.settings.theme, self.resolved_theme);
        }
    }

    fn toggle_sound_effects(&mut self, cx: &mut Context<Self>) {
        self.settings.sound_effects_enabled = !self.settings.sound_effects_enabled;
        self.persist_settings(cx);
        cx.notify();
    }
}

fn format_scan_status(report: &ScanReport) -> String {
    let mut parts = vec![format!("{} MP4 clips", report.clips.len())];
    if report.errors > 0 {
        parts.push(format!("{} files could not be read", report.errors));
    }
    if report.limited {
        parts.push("showing the first 2,000 clips".into());
    }
    if let Some(warning) = &report.pin_warning {
        parts.push(warning.clone());
    }
    if let Some(warning) = &report.directory_warning {
        parts.push(warning.clone());
    }
    parts.join(" · ")
}

fn format_size(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.2} GB", bytes as f64 / 1_000_000_000.0)
    } else if bytes >= 1_000_000 {
        format!("{:.1} MB", bytes as f64 / 1_000_000.0)
    } else if bytes >= 1_000 {
        format!("{:.1} KB", bytes as f64 / 1_000.0)
    } else {
        format!("{bytes} B")
    }
}

fn format_duration(seconds: Option<f64>) -> String {
    seconds
        .map(|seconds| {
            let seconds = seconds.round().max(0.0) as u64;
            if seconds >= 3600 {
                format!(
                    "{}:{:02}:{:02}",
                    seconds / 3600,
                    seconds / 60 % 60,
                    seconds % 60
                )
            } else {
                format!("{}:{:02}", seconds / 60, seconds % 60)
            }
        })
        .unwrap_or_else(|| "Duration unavailable".into())
}

fn format_created(created: Option<SystemTime>) -> String {
    let Some(created) = created else {
        return "Date unavailable".into();
    };
    let Ok(duration) = created.duration_since(UNIX_EPOCH) else {
        return "Date unavailable".into();
    };
    let days = (duration.as_secs() / 86_400) as i64;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    year += (month <= 2) as i64;
    format!("{year:04}-{month:02}-{day:02}")
}

impl Render for ClippingsShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        palette::set_theme(self.resolved_theme);
        palette::set_accent(self.settings.accent_color.rgb());
        if !matches!(self.page, Page::Library | Page::Pins) {
            self.pause_trim_preview();
        }
        let client = window.viewport_size();
        let layout = window_layout::WindowLayout::for_client(f32::from(client.width));
        let rail = self.render_rail(cx);
        let sidebar = layout.show_sidebar.then(|| self.render_sidebar(cx));
        let page = match self.page {
            Page::Library | Page::Pins if self.trim_editor.is_some() => self
                .render_trim_editor(client, layout.content_width, cx)
                .into_any_element(),
            Page::Library | Page::Pins => self.render_library(layout, cx).into_any_element(),
            Page::Settings => self.render_settings(cx).into_any_element(),
            Page::Diagnostics => self.render_diagnostics(cx).into_any_element(),
        };
        // The viewport owns scrolling. Its child keeps its natural height, so
        // wheel hit testing covers the whole page, including empty margins.
        let viewport = div()
            .id("page-viewport")
            .track_scroll(&self.page_scroll)
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_y_scroll()
            .restrict_scroll_to_axis()
            .on_scroll(cx.listener(|_, _: &gpui::ScrollEvent, _, cx| cx.notify()))
            .child(div().w_full().flex_none().child(page));
        let show_version =
            matches!(self.page, Page::Library | Page::Pins) && self.trim_editor.is_none();
        let center = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .flex()
                    .child(viewport)
                    .child(self.render_scrollbar(cx)),
            )
            .when(show_version, |element| {
                element.child(
                    div()
                        .flex_none()
                        .flex()
                        .justify_end()
                        .px_3()
                        .py_1()
                        .text_xs()
                        .text_color(rgb(palette::color(palette::SUBTLE)))
                        .child(concat!("v", env!("CARGO_PKG_VERSION"))),
                )
            });
        let confirmation = self.render_confirmation(cx);
        let trim_dialog = self.render_trim_dialog(cx);
        let rename_dialog = self.render_rename_editor(cx);

        div()
            .w(client.width)
            .h(client.height)
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .relative()
            .flex()
            .on_mouse_move(cx.listener(|view, event: &gpui::MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(gpui::MouseButton::Left) {
                    view.move_scrollbar(event.position.y, cx);
                }
                if view.volume_dragging {
                    view.update_clip_volume(event.position, cx);
                }
                if event.pressed_button == Some(gpui::MouseButton::Left) {
                    view.trim_pointer_move(event.position, cx);
                }
            }))
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|view, event: &gpui::MouseUpEvent, _, cx| {
                    if view.scrollbar_drag.take().is_some() {
                        cx.notify();
                    }
                    if view.volume_dragging {
                        view.save_clip_volume(cx);
                    }
                    view.trim_pointer_up(event.position, cx);
                }),
            )
            .on_mouse_up_out(
                gpui::MouseButton::Left,
                cx.listener(|view, event: &gpui::MouseUpEvent, _, cx| {
                    if view.scrollbar_drag.take().is_some() {
                        cx.notify();
                    }
                    if view.volume_dragging {
                        view.save_clip_volume(cx);
                    }
                    view.trim_pointer_up(event.position, cx);
                }),
            )
            .bg(rgb(palette::color(palette::BACKGROUND)))
            .text_color(rgb(palette::color(palette::TEXT)))
            .child(rail)
            .when_some(sidebar, |element, sidebar| element.child(sidebar))
            .child(center)
            .when_some(confirmation, |element, confirmation| {
                element.child(confirmation)
            })
            .when_some(trim_dialog, |element, dialog| element.child(dialog))
            .when_some(rename_dialog, |element, dialog| element.child(dialog))
    }
}

pub fn run() {
    application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(|cx: &mut App| {
            cx.set_app_identity("com.clippings.desktop", "clippings");
            crate::text_field::bind_keys(cx);
            let mut settings = Settings::load();
            // An upgraded 0.58 installation may already have its own Startup
            // shortcut. Reflect it without adding a duplicate registration.
            if crate::startup::inherited_startup() {
                settings.launch_at_startup = true;
            }
            let (events_tx, events_rx) = futures::channel::mpsc::unbounded();
            let (hotkey_manager, hotkey_startup_error) = match HotkeyManager::start(settings.hotkeys.clone(), events_tx.clone()) {
                Ok(manager) => (Some(manager), String::new()),
                Err(error) => match HotkeyManager::start(crate::settings::HotkeySettings::default(), events_tx) {
                    Ok(manager) => (Some(manager), format!("Saved hotkeys could not be used: {error}. Default shortcuts are active.")),
                    Err(second_error) => (None, format!("Global hotkeys unavailable: {second_error}")),
                },
            };
            let (tray_tx, mut tray_rx) = futures::channel::mpsc::unbounded();
            let (tray_manager, tray_error) = match TrayManager::start(tray_tx, settings.theme) {
                Ok(manager) => (Some(manager), String::new()),
                Err(error) => (None, format!("System tray unavailable: {error}")),
            };
            let startup_status = crate::startup::reconcile(settings.launch_at_startup).err().unwrap_or_default();
            let lifecycle_status = [startup_status, tray_error].into_iter().filter(|value| !value.is_empty()).collect::<Vec<_>>().join(" ");
            let bounds = Bounds::centered(None, size(px(1440.), px(900.)), cx);
            let start_hidden = window_visibility::start_hidden(
                settings.start_minimized,
                tray_manager.is_some(),
                std::env::args_os().any(|arg| arg == "--show-window"),
            );
            // System notification activation can arrive while the main window is hidden
            // in the tray. Keep its handle available to the app-level response callback.
            let notification_window: Arc<Mutex<Option<AnyWindowHandle>>> = Arc::new(Mutex::new(None));
            let notification_window_response = Arc::clone(&notification_window);
            cx.on_system_notification_response(move |response, app| {
                if !response.tag.starts_with("clippings-") {
                    return;
                }
                let handle = notification_window_response
                    .lock()
                    .ok()
                    .and_then(|handle| handle.clone());
                if let Some(handle) = handle {
                    match handle.update(app, |_, window, _| window_visibility::show(window)) {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => crate::runtime_health::note("notification-window", &error),
                        Err(error) => crate::runtime_health::note("notification-window", &error.to_string()),
                    }
                }
            });
            cx.open_window(
                WindowOptions {
                    show: !start_hidden,
                    focus: !start_hidden,
                    titlebar: Some(TitlebarOptions {
                        title: Some("clippings".into()),
                        ..Default::default()
                    }),
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(800.), px(560.))),
                    inactive_frame_interval: Some(Duration::from_millis(1000)),
                    low_power_frame_interval: Some(Duration::from_millis(1000)),
                    thermal_frame_interval: Some(Duration::from_millis(2000)),
                    ..Default::default()
                },
                move |window, cx| {
                    let window_handle = window.window_handle();
                    if let Ok(mut slot) = notification_window.lock() {
                        *slot = Some(window_handle.clone());
                    }
                    let view = cx.new(|view_cx| ClippingsShell::new(settings, hotkey_manager, tray_manager, lifecycle_status, hotkey_startup_error, window_handle, view_cx));
                    cx.update_entity(&view, |view, view_cx| {
                        view.refresh_library(view_cx);
                        view.reload_clip_sound(view_cx);
                        if view.settings.capture_requested {
                            view.set_capture_running(true, view_cx);
                        }
                    });
                    let close_view = view.clone();
                    window.on_window_should_close(cx, move |window, app| {
                        let tray_available = app.read_entity(&close_view, |view, _| view.tray_manager.is_some());
                        match crate::tray::close_disposition(tray_available) {
                            crate::tray::CloseDisposition::HideToTray => { let _ = window_visibility::hide(window); false }
                            crate::tray::CloseDisposition::Quit => true,
                        }
                    });
                    cx.update_entity(&view, |_, view_cx| {
                        view_cx.spawn(async move |this, cx| {
                            let mut events = events_rx;
                            let _health = crate::runtime_health::WorkerGuard::enter(crate::runtime_health::Loop::HotkeyDispatch);
                            while let Some(command) = events.next().await {
                                crate::runtime_health::progress(crate::runtime_health::Loop::HotkeyDispatch);
                                crate::runtime_health::handled();
                                let id = command.id;
                                let action = format!("{:?}", command.action);
                                crate::runtime_health::trace(id, "hotkeys", &action, "received");
                                let keep_running = this.update(cx, |view, cx| {
                                    crate::runtime_health::trace(id, "hotkeys", &action, "handler_begin");
                                    match command.action {
                                        HotkeyEvent::Trigger(action) => view.hotkey_trigger(action, cx),
                                        HotkeyEvent::Registration(status) => {
                                            view.hotkey_status = status;
                                            cx.notify();
                                        }
                                    }
                                    crate::runtime_health::trace(id, "hotkeys", &action, "handler_end");
                                    true
                                }).unwrap_or(false);
                                if !keep_running { crate::runtime_health::trace(id, "hotkeys", &action, "controller_unavailable"); break; }
                            }
                        }).detach();
                    });
                    cx.update_entity(&view, |_, view_cx| {
                        view_cx.spawn(async move |this, cx| {
                            let _health = crate::runtime_health::WorkerGuard::enter(crate::runtime_health::Loop::TrayDispatch);
                            while let Some(command) = tray_rx.next().await {
                                crate::runtime_health::progress(crate::runtime_health::Loop::TrayDispatch);
                                crate::runtime_health::handled();
                                let id = command.id;
                                let action = format!("{:?}", command.action);
                                crate::runtime_health::trace(id, "tray", &action, "received");
                                if this.update(cx, |view, cx| {
                                    crate::runtime_health::trace(id, "tray", &action, "handler_begin");
                                    view.tray_action(command.action, cx);
                                    crate::runtime_health::trace(id, "tray", &action, "handler_end");
                                }).is_err() { crate::runtime_health::trace(id, "tray", &action, "controller_unavailable"); break; }
                            }
                        }).detach();
                    });
                    cx.update_entity(&view, |_, view_cx| {
                        view_cx.spawn(async move |this, cx| {
                            let _health = crate::runtime_health::WorkerGuard::enter(crate::runtime_health::Loop::Ui);
                            loop {
                                cx.background_executor().timer(Duration::from_secs(2)).await;
                                if this.update(cx, |_, _| crate::runtime_health::progress(crate::runtime_health::Loop::Ui)).is_err() { break; }
                            }
                        }).detach();
                    });
                    view
                },
            )
            .detach_and_log_err(cx);
        });
}

#[cfg(test)]
mod capture_lifecycle_tests {
    use super::{CapturePhase, can_start_capture};
    use crate::settings::Settings;

    #[test]
    fn startup_only_resumes_requested_capture_without_an_existing_worker() {
        let mut settings = Settings::default();
        assert!(!(settings.capture_requested && can_start_capture(false, false)));
        settings.capture_requested = true;
        assert!(settings.capture_requested && can_start_capture(false, false));
        assert!(!can_start_capture(true, false));
        assert!(!can_start_capture(false, true));
        assert!(!can_start_capture(true, true));
    }

    #[test]
    fn runtime_failure_and_shutdown_do_not_change_saved_intent() {
        for requested in [false, true] {
            let settings = Settings {
                capture_requested: requested,
                ..Settings::default()
            };
            let mut phase = CapturePhase::Initializing;
            for (status, expected) in [
                ("Initializing DXGI capture", CapturePhase::Initializing),
                ("Capture active · NVENC", CapturePhase::Active),
                ("Capture error: device unavailable", CapturePhase::Failed),
                ("Capture stopped", CapturePhase::Stopped),
            ] {
                phase.observe_worker_status(status);
                assert_eq!(phase, expected);
                let restored: Settings =
                    serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
                assert_eq!(restored.capture_requested, requested, "{phase:?}");
            }
        }
    }
}
