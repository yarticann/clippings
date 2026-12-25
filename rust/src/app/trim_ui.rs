use super::trim_model::{self as model, Corner, Hit};
use super::*;
use crate::trim::{self, ExportMode, Media, Preview, PreviewEvent, Selection};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread::JoinHandle;

struct ExportJob {
    cancel: Arc<AtomicBool>,
    progress: Arc<AtomicU64>,
    result: Receiver<Result<(PathBuf, trim::ExportMetrics), String>>,
    thread: Option<JoinHandle<()>>,
}
impl Drop for ExportJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
#[derive(Clone, Copy)]
struct TimelineDrag {
    hit: Hit,
    x: f32,
    frame: u64,
    selection: Selection,
    position: u64,
}
#[derive(Clone, Copy)]
struct ResizeDrag {
    corner: Corner,
    x: f32,
    y: f32,
    width: f32,
    aspect: f32,
    max_w: f32,
    max_h: f32,
}
#[derive(Clone, Copy)]
struct PreviewMove {
    x: f32,
    y: f32,
    position: [f32; 2],
    slack: [f32; 2],
}
pub(super) struct TrimEditor {
    source: PathBuf,
    media: Media,
    selection: Selection,
    position: u64,
    playing: bool,
    preview: Option<Preview>,
    image: Option<Arc<gpui::RenderImage>>,
    bounds: Rc<Cell<Option<Bounds<gpui::Pixels>>>>,
    drag: Option<TimelineDrag>,
    resize: Option<ResizeDrag>,
    preview_width: f32,
    preview_position: [f32; 2],
    moving: Option<PreviewMove>,
    preview_dirty: bool,
    job: Option<ExportJob>,
    save_field: Option<gpui::Entity<TextField>>,
    overwrite_confirm: bool,
    save_error: Option<String>,
    export_preset: trim::ExportPreset,
    result: Option<PathBuf>,
    replaced_source: Option<PathBuf>,
    status: String,
    finished: bool,
    last_progress: u64,
}
impl TrimEditor {
    fn new(source: PathBuf, media: Media, width: f32, position: [f32; 2]) -> Self {
        let selection = Selection::full(&media);
        let mut editor = Self {
            source,
            media,
            selection,
            position: 0,
            playing: false,
            preview: None,
            image: None,
            bounds: Default::default(),
            drag: None,
            resize: None,
            preview_width: width,
            preview_position: position,
            moving: None,
            preview_dirty: false,
            job: None,
            save_field: None,
            overwrite_confirm: false,
            save_error: None,
            export_preset: trim::ExportPreset::Normal,
            result: None,
            replaced_source: None,
            status: String::new(),
            finished: false,
            last_progress: 0,
        };
        editor.start_preview(false);
        editor
    }
    fn aspect(&self) -> f32 {
        self.media.width as f32 / self.media.height.max(1) as f32
    }
    fn start_preview(&mut self, playing: bool) {
        self.preview = None;
        self.playing = false;
        self.position = model::clamp_playhead(self.position, self.selection);
        let seconds = self.position as f64 / self.media.fps;
        match Preview::start(&self.source, seconds, playing, &self.media) {
            Ok(preview) => {
                self.preview = Some(preview);
                self.playing = playing;
            }
            Err(error) => self.status = error,
        }
        self.preview_dirty = false;
    }
    fn update_timeline(&mut self, x: f32) {
        let Some(bounds) = self.bounds.get() else {
            return;
        };
        let Some(drag) = self.drag else {
            return;
        };
        let width = f32::from(bounds.size.width);
        if width <= 0.0 {
            return;
        }
        let count = Selection::full(&self.media).end;
        let delta = model::drag_delta(drag.x, x, width, count);
        let target = drag.frame.saturating_add_signed(delta).min(count);
        let before = self.position;
        // Derive each update from the original drag state. Moving a boundary
        // back must also restore a playhead temporarily clamped by that boundary.
        self.selection = drag.selection;
        self.position = drag.position;
        match drag.hit {
            Hit::Start => self.selection.start = target.min(self.selection.end - 1),
            Hit::End => self.selection.end = target.clamp(self.selection.start + 1, count),
            Hit::Seek => self.position = target,
        }
        self.position = model::clamp_playhead(self.position, self.selection);
        self.preview_dirty |= self.position != before;
    }
}
fn time_label(seconds: f64) -> String {
    let ms = (seconds.max(0.) * 1000.).round() as u64;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}
#[derive(Clone, Copy)]
enum Action {
    Back,
    Play,
    Step(i64),
    SetStart,
    SetEnd,
    OpenSave,
    ToggleDiscord,
    CancelSave,
    Duplicate,
    AskOverwrite,
    ConfirmOverwrite,
    DismissOverwrite,
    CancelExport,
    OpenResult,
}
impl ClippingsShell {
    pub(super) fn pause_trim_preview(&mut self) {
        if let Some(editor) = self.trim_editor.as_mut() {
            editor.preview = None;
            editor.playing = false;
            editor.drag = None;
            editor.resize = None;
        }
    }
    pub(super) fn open_trim_editor(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.trim_editor.is_some() {
            return;
        }
        self.trim_request = self.trim_request.wrapping_add(1);
        let request = self.trim_request;
        self.library_status = "Inspecting clip for trimming...".into();
        cx.spawn(async move |this, cx| {
            let source = path.clone();
            let result = cx
                .background_executor()
                .spawn(async move { trim::probe(&source) })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.trim_request != request || view.trim_editor.is_some() {
                    return;
                }
                match result {
                    Ok(media) if matches!(view.page, Page::Library | Page::Pins) => {
                        view.trim_editor = Some(TrimEditor::new(
                            path,
                            media,
                            view.settings.trim_preview_width,
                            view.settings.trim_preview_position,
                        ));
                        view.poll_trim(request, cx);
                    }
                    Ok(_) => {}
                    Err(error) => view.library_status = error,
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    fn poll_trim(&mut self, request: u64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut interval = Duration::from_millis(45);
            loop {
                cx.background_executor().timer(interval).await;
                let keep = this
                    .update(cx, |view, cx| {
                        if view.trim_request != request {
                            return false;
                        }
                        let Some(editor) = view.trim_editor.as_mut() else {
                            return false;
                        };
                        interval = if editor.preview.is_some() || editor.job.is_some() {
                            Duration::from_millis(45)
                        } else {
                            Duration::from_millis(250)
                        };
                        let mut changed = false;
                        if let Some(job) = &editor.job {
                            let progress = job.progress.load(Ordering::Relaxed);
                            if progress != editor.last_progress {
                                editor.last_progress = progress;
                                changed = true;
                            }
                        }
                        let mut ended = false;
                        let mut reached_end = false;
                        if let Some(preview) = &editor.preview {
                            while let Ok(event) = preview.events.try_recv() {
                                match event {
                                    PreviewEvent::Frame {
                                        seconds,
                                        width,
                                        height,
                                        bgra,
                                    } => {
                                        let frame = (seconds * editor.media.fps).floor() as u64;
                                        if editor.playing && frame >= editor.selection.end {
                                            reached_end = true;
                                            ended = true;
                                            break;
                                        }
                                        if let Some(buffer) =
                                            image::RgbaImage::from_raw(width, height, bgra)
                                        {
                                            // Direct BGRA rendering avoids asynchronous image decoding and blank frames.
                                            editor.image =
                                                Some(Arc::new(gpui::RenderImage::new([
                                                    image::Frame::new(buffer),
                                                ])));
                                        }
                                        if editor.playing {
                                            editor.position =
                                                model::clamp_playhead(frame, editor.selection);
                                        }
                                        changed = true;
                                    }
                                    PreviewEvent::End => {
                                        reached_end = editor.playing;
                                        ended = true;
                                        break;
                                    }
                                    PreviewEvent::Error(error) => {
                                        editor.status = error;
                                        ended = true;
                                        break;
                                    }
                                }
                            }
                        }
                        if ended {
                            editor.preview = None;
                            editor.playing = false;
                            changed = true;
                            if reached_end {
                                editor.position = editor.selection.end - 1;
                                editor.start_preview(false);
                            }
                        }
                        let result =
                            editor
                                .job
                                .as_ref()
                                .and_then(|job| match job.result.try_recv() {
                                    Ok(result) => Some(result),
                                    Err(mpsc::TryRecvError::Disconnected) => {
                                        Some(Err("Export worker stopped unexpectedly.".into()))
                                    }
                                    Err(mpsc::TryRecvError::Empty) => None,
                                });
                        if let Some(result) = result {
                            editor.job = None;
                            match result {
                                Ok((path, metrics)) => {
                                    editor.status = format!("Exported {} · {:.2} MB · {} · processing {:.2}s · validation {:.2}s · publishing {:.2}s",
                                        path.display(), metrics.output_bytes as f64 / 1_000_000.0, metrics.encoder, metrics.processing.as_secs_f64(),
                                        metrics.validation.as_secs_f64(), metrics.publication.as_secs_f64());
                                    let old = editor.replaced_source.take();
                                    editor.result = Some(path.clone());
                                    editor.finished = true;
                                    view.library_changed(old, Some(path), cx);
                                }
                                Err(error) => editor.status = error,
                            }
                            changed = true;
                        }
                        if changed {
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
    fn trim_action(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.trim_editor.as_mut() else {
            return;
        };
        match action {
            Action::Back if editor.job.is_none() => {
                self.trim_editor = None;
                self.trim_request = self.trim_request.wrapping_add(1);
                self.load_visible_thumbnails(cx);
            }
            Action::Play if editor.job.is_none() && editor.save_field.is_none() => {
                if editor.playing {
                    editor.preview = None;
                    editor.playing = false;
                } else {
                    if editor.position >= editor.selection.end - 1 {
                        editor.position = editor.selection.start;
                    }
                    editor.start_preview(true);
                }
            }
            Action::Step(delta) if editor.job.is_none() && editor.save_field.is_none() => {
                editor.position = model::clamp_playhead(
                    editor.position.saturating_add_signed(delta),
                    editor.selection,
                );
                editor.start_preview(false);
            }
            Action::SetStart
                if editor.position > editor.selection.start
                    && editor.position < editor.selection.end =>
            {
                editor.selection.start = editor.position;
                editor.playing = false;
                editor.preview = None;
            }
            Action::SetEnd
                if editor.position > editor.selection.start
                    && editor.position < editor.selection.end =>
            {
                editor.selection.end = editor.position;
                editor.position = model::clamp_playhead(editor.position, editor.selection);
                editor.start_preview(false);
            }
            Action::OpenSave if editor.job.is_none() && !editor.finished => {
                editor.preview = None;
                editor.playing = false;
                let name = editor
                    .source
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let field = cx.new(|cx| {
                    let mut field = TextField::new("Clip filename", cx);
                    field.set_text(name, cx);
                    field.select_all(cx);
                    field
                });
                let focus = field.read(cx).focus.clone();
                editor.save_field = Some(field);
                editor.overwrite_confirm = false;
                editor.save_error = None;
                editor.export_preset = trim::ExportPreset::Normal;
                window.focus(&focus, cx);
            }
            Action::ToggleDiscord if editor.save_field.is_some() && !editor.overwrite_confirm => {
                editor.export_preset = if editor.export_preset == trim::ExportPreset::Discord {
                    trim::ExportPreset::Normal
                } else {
                    trim::ExportPreset::Discord
                };
                editor.save_error = None;
            }
            Action::CancelSave => {
                editor.save_field = None;
                editor.overwrite_confirm = false;
                editor.save_error = None;
            }
            Action::AskOverwrite if editor.save_field.is_some() => {
                editor.overwrite_confirm = true;
                editor.save_error = None;
            }
            Action::DismissOverwrite => editor.overwrite_confirm = false,
            Action::CancelExport => {
                if let Some(job) = &editor.job {
                    job.cancel.store(true, Ordering::Release);
                    editor.status = "Cancelling export...".into();
                }
            }
            Action::OpenResult => {
                if let Some(path) = &editor.result {
                    if let Err(error) = library::open_clip(path) {
                        editor.status = error;
                    }
                }
            }
            Action::Duplicate | Action::ConfirmOverwrite
                if editor.job.is_none() && !editor.finished && editor.save_field.is_some() =>
            {
                let mode = if matches!(action, Action::Duplicate) {
                    ExportMode::Duplicate
                } else if editor.overwrite_confirm {
                    ExportMode::Overwrite
                } else {
                    return;
                };
                let destination = {
                    let name = editor
                        .save_field
                        .as_ref()
                        .unwrap()
                        .read(cx)
                        .value()
                        .to_owned();
                    library::safe_stem(&name).and_then(|stem| {
                        let path = editor.source.with_file_name(format!("{stem}.mp4"));
                        if path.exists() && path != editor.source {
                            Err(
                                "A clip with this filename already exists. Choose another name."
                                    .into(),
                            )
                        } else {
                            Ok(path)
                        }
                    })
                };
                let destination = match destination {
                    Ok(path) => path,
                    Err(error) => {
                        editor.save_error = Some(error);
                        editor.overwrite_confirm = false;
                        cx.notify();
                        return;
                    }
                };
                if let Err(error) = editor.selection.validate(&editor.media) {
                    editor.save_error = Some(error);
                    cx.notify();
                    return;
                }
                editor.preview = None;
                editor.playing = false;
                let source = editor.source.clone();
                editor.replaced_source = (mode == ExportMode::Overwrite).then(|| source.clone());
                let paths = self.settings.path_policy();
                let media = editor.media.clone();
                let selection = editor.selection;
                let preset = editor.export_preset;
                if preset == trim::ExportPreset::Discord {
                    let (start, end) = selection.seconds(&media);
                    if let Err(error) = trim::discord_plan(end - start, media.audio_streams) {
                        editor.save_error = Some(error);
                        editor.overwrite_confirm = false;
                        cx.notify();
                        return;
                    }
                }
                let cancel = Arc::new(AtomicBool::new(false));
                let progress = Arc::new(AtomicU64::new(0));
                let worker_cancel = Arc::clone(&cancel);
                let worker_progress = Arc::clone(&progress);
                let (tx, result) = mpsc::channel();
                let thread = std::thread::spawn(move || {
                    let result = trim::export_measured(
                        &source,
                        &destination,
                        mode,
                        &media,
                        selection,
                        worker_cancel,
                        worker_progress,
                        preset,
                    );
                    if let Ok((path, _)) = &result {
                        if mode == ExportMode::Overwrite && path != &source {
                            if let Ok(paths) = paths {
                                if let Err(error) = library::update_pin_path(&paths, &source, path)
                                {
                                    let _ = crate::diagnostics_history::record(
                                        &paths,
                                        DiagnosticSeverity::Warning,
                                        format!(
                                            "Clip replaced, but its pin could not be updated: {error}"
                                        ),
                                    );
                                }
                            }
                        }
                    }
                    let _ = tx.send(result);
                });
                editor.job = Some(ExportJob {
                    cancel,
                    progress,
                    result,
                    thread: Some(thread),
                });
                editor.last_progress = 0;
                editor.save_field = None;
                editor.overwrite_confirm = false;
                editor.status = "Exporting and validating...".into();
            }
            _ => {}
        }
        cx.notify();
    }
    pub(super) fn trim_pointer_down(
        &mut self,
        point: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.trim_editor.as_mut() else {
            return;
        };
        if editor.job.is_some() || editor.finished || editor.save_field.is_some() {
            return;
        }
        let Some(bounds) = editor.bounds.get() else {
            return;
        };
        let x = f32::from(point.x - bounds.left());
        let y = f32::from(point.y - bounds.top());
        let width = f32::from(bounds.size.width);
        let count = Selection::full(&editor.media).end;
        let Some(hit) = model::hit_test(x, y, width, count, editor.selection) else {
            return;
        };
        let frame = match hit {
            Hit::Start => editor.selection.start,
            Hit::End => editor.selection.end,
            Hit::Seek => model::frame_at(x, width, count),
        };
        editor.preview = None;
        editor.playing = false;
        editor.drag = Some(TimelineDrag {
            hit,
            // Drag updates use window coordinates, as does the release event.
            x: f32::from(point.x),
            frame,
            selection: editor.selection,
            position: editor.position,
        });
        if hit == Hit::Seek {
            let before = editor.position;
            editor.position = model::clamp_playhead(frame, editor.selection);
            editor.preview_dirty |= before != editor.position;
        }
        cx.notify();
    }
    pub(super) fn preview_resize_start(
        &mut self,
        corner: Corner,
        point: gpui::Point<gpui::Pixels>,
        max_w: f32,
        max_h: f32,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.trim_editor.as_mut().filter(|e| e.save_field.is_none()) {
            let (width, _) =
                model::preview_size(editor.preview_width, editor.aspect(), max_w, max_h);
            editor.resize = Some(ResizeDrag {
                corner,
                x: f32::from(point.x),
                y: f32::from(point.y),
                width,
                aspect: editor.aspect(),
                max_w,
                max_h,
            });
            editor.drag = None;
            cx.notify();
        }
    }
    fn preview_move_start(
        &mut self,
        point: gpui::Point<gpui::Pixels>,
        slack: [f32; 2],
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.trim_editor.as_mut().filter(|e| e.save_field.is_none()) {
            editor.moving = Some(PreviewMove {
                x: f32::from(point.x),
                y: f32::from(point.y),
                position: editor.preview_position,
                slack,
            });
            cx.notify();
        }
    }
    pub(super) fn trim_pointer_move(
        &mut self,
        point: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.trim_editor.as_mut() {
            if let Some(m) = editor.moving {
                let delta = [f32::from(point.x) - m.x, f32::from(point.y) - m.y];
                for (i, delta) in delta.into_iter().enumerate() {
                    if m.slack[i] > 0.0 {
                        editor.preview_position[i] =
                            (m.position[i] + delta / m.slack[i]).clamp(0.0, 1.0);
                    }
                }
                cx.notify();
            } else if let Some(r) = editor.resize {
                let requested = model::resized_width(
                    r.corner,
                    r.width,
                    r.aspect,
                    f32::from(point.x) - r.x,
                    f32::from(point.y) - r.y,
                );
                editor.preview_width = model::preview_size(requested, r.aspect, r.max_w, r.max_h).0;
                cx.notify();
            } else if editor.drag.is_some() {
                editor.update_timeline(f32::from(point.x));
                cx.notify();
            }
        }
    }
    pub(super) fn trim_pointer_up(
        &mut self,
        point: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.trim_editor.as_mut() {
            let resized = editor.resize.take().is_some();
            let moved = editor.moving.take().is_some();
            if resized || moved {
                self.settings.trim_preview_width = editor.preview_width;
                self.settings.trim_preview_position = editor.preview_position;
                if let Err(error) = self.settings.save() {
                    editor.status = format!("Could not save preview layout: {error}");
                }
            }
            if editor.drag.is_some() {
                // The release position is authoritative for a click or drag.
                editor.update_timeline(f32::from(point.x));
            }
            if editor.drag.take().is_some() {
                if editor.preview_dirty {
                    editor.start_preview(false);
                }
                cx.notify();
            } else if resized || moved {
                cx.notify();
            }
        }
    }
    fn trim_button(
        &self,
        label: &'static str,
        action: Action,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        div()
            .id(label)
            .self_start()
            .px_3()
            .py_2()
            .rounded_md()
            .bg(rgb(palette::color(if enabled {
                palette::SELECTED
            } else {
                palette::RAISED
            })))
            .text_sm()
            .text_color(rgb(palette::color(if enabled {
                palette::TEXT
            } else {
                palette::SUBTLE
            })))
            .when(enabled, |button| {
                button
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(palette::color(palette::PRIMARY))))
                    .on_click(
                        cx.listener(move |view, _, window, cx| {
                            view.trim_action(action, window, cx)
                        }),
                    )
            })
            .child(label)
    }
    fn resize_handle(
        &self,
        corner: Corner,
        max_w: f32,
        max_h: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let left = matches!(corner, Corner::TopLeft | Corner::BottomLeft);
        let top = matches!(corner, Corner::TopLeft | Corner::TopRight);
        div()
            .id(format!("preview-resize-{corner:?}"))
            .absolute()
            .w(px(16.))
            .h(px(16.))
            .when(left, |el| el.left(px(0.)))
            .when(!left, |el| el.right(px(0.)))
            .when(top, |el| el.top(px(0.)))
            .when(!top, |el| el.bottom(px(0.)))
            .border_1()
            .border_color(rgb(palette::color(palette::HIGHLIGHT)))
            .bg(rgb(palette::color(palette::SELECTED)))
            .rounded_sm()
            .cursor_pointer()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |view, event: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    view.preview_resize_start(corner, event.position, max_w, max_h, cx)
                }),
            )
    }
    pub(super) fn render_trim_editor(
        &self,
        viewport: gpui::Size<gpui::Pixels>,
        content_width: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let editor = self.trim_editor.as_ref().unwrap();
        let count = Selection::full(&editor.media).end as f32;
        let start = editor.selection.start as f32 / count;
        let end = editor.selection.end as f32 / count;
        let playhead = editor.position as f32 / count;
        let bounds = editor.bounds.clone();
        let track = gpui::canvas(
            move |rect, _, _| bounds.set(Some(rect)),
            move |rect, (), window, _| {
                let x = |ratio: f32| rect.left() + rect.size.width * ratio;
                let y = rect.top() + px(28.);
                window.paint_quad(gpui::fill(
                    Bounds::new(
                        gpui::point(rect.left(), y - px(3.)),
                        size(rect.size.width, px(6.)),
                    ),
                    rgb(palette::color(palette::BORDER_STRONG)),
                ));
                window.paint_quad(gpui::fill(
                    Bounds::new(
                        gpui::point(x(start), y - px(3.)),
                        size(rect.size.width * (end - start), px(6.)),
                    ),
                    rgb(palette::color(palette::PURPLE)),
                ));
                // Separate vertical lanes keep the grips independently reachable for one-frame selections.
                for (ratio, offset) in [(start, 1.), (end, 39.)] {
                    let left = (x(ratio) - px(6.)).clamp(rect.left(), rect.right() - px(12.));
                    window.paint_quad(gpui::fill(
                        Bounds::new(
                            gpui::point(left, rect.top() + px(offset)),
                            size(px(12.), px(16.)),
                        ),
                        rgb(palette::color(palette::HIGHLIGHT)),
                    ));
                }
                window.paint_quad(gpui::fill(
                    Bounds::new(gpui::point(x(playhead), y - px(9.)), size(px(2.), px(18.))),
                    rgb(palette::color(palette::TEXT)),
                ));
            },
        )
        .w_full()
        .h(px(56.));
        let (start_seconds, end_seconds) = editor.selection.seconds(&editor.media);
        let editable = editor.job.is_none() && !editor.finished;
        let max_w = (content_width - 48.0).max(1.0);
        let max_h = (f32::from(viewport.height) * 0.65).max(1.0);
        let (width, height) =
            model::preview_size(editor.preview_width, editor.aspect(), max_w, max_h);
        let area_h = height.max(max_h.min(360.0));
        let slack = [(max_w - width).max(0.0), (area_h - height).max(0.0)];
        let left = slack[0] * editor.preview_position[0];
        let top = slack[1] * editor.preview_position[1];
        let mut preview = div()
            .id("trim-preview")
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(width))
            .h(px(height))
            .bg(rgb(0x100c15))
            .overflow_hidden()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |view, event: &gpui::MouseDownEvent, _, cx| {
                    view.preview_move_start(event.position, slack, cx);
                }),
            );
        if let Some(image) = &editor.image {
            preview = preview.child(gpui::img(image.clone()).w_full().h_full());
        }
        for corner in [
            Corner::TopLeft,
            Corner::TopRight,
            Corner::BottomLeft,
            Corner::BottomRight,
        ] {
            preview = preview.child(self.resize_handle(corner, max_w, max_h, cx));
        }
        let progress = editor
            .job
            .as_ref()
            .map(|job| job.progress.load(Ordering::Relaxed) as f64 / 10.);
        div().w_full().flex_none().p_6().flex().flex_col().gap_4().bg(rgb(palette::color(palette::BACKGROUND)))
            .child(self.trim_button("Back to library", Action::Back, editor.job.is_none(), cx))
            .child(div().text_2xl().font_weight(gpui::FontWeight::SEMIBOLD).text_color(rgb(palette::color(palette::TEXT))).child("Trim clip"))
            .child(div().text_sm().text_color(rgb(palette::color(palette::SECONDARY))).child(editor.source.file_name().unwrap_or_default().to_string_lossy().into_owned()))
            .child(div().relative().self_center().w(px(max_w)).h(px(area_h)).child(preview))
            .child(div().flex().flex_wrap().gap_2().items_center()
                .child(self.trim_button(if editor.playing { "Pause" } else { "Play" }, Action::Play, editor.job.is_none(), cx))
                .child(self.trim_button("Previous frame", Action::Step(-1), editor.job.is_none(), cx))
                .child(self.trim_button("Next frame", Action::Step(1), editor.job.is_none(), cx))
                .child(self.trim_button("Set Start", Action::SetStart, editable && editor.position > editor.selection.start && editor.position < editor.selection.end, cx))
                .child(self.trim_button("Set End", Action::SetEnd, editable && editor.position > editor.selection.start && editor.position < editor.selection.end, cx))
                .child(div().text_sm().text_color(rgb(palette::color(palette::TEXT))).child(time_label(editor.position as f64 / editor.media.fps))))
            .child(div().id("trim-timeline").w_full().cursor_pointer()
                .on_mouse_down(gpui::MouseButton::Left, cx.listener(|view, event: &gpui::MouseDownEvent, _, cx| view.trim_pointer_down(event.position, cx)))
                .child(track))
            .child(div().flex().flex_wrap().gap_3().text_sm().text_color(rgb(palette::color(palette::SECONDARY)))
                .child(format!("Start  {}", time_label(start_seconds))).child(format!("End  {}", time_label(end_seconds)))
                .child(format!("Duration  {}", time_label(end_seconds-start_seconds))))
            .child(div().text_xs().text_color(rgb(palette::color(palette::SUBTLE))).child("Drag the upper start grip or lower end grip. Seek on the center track. Drag preview corners to resize."))
            .child(self.trim_button("Save", Action::OpenSave, editable, cx))
            .when_some(progress, |el,p| el.child(div().flex().gap_2().items_center().child(format!("Export {p:.0}%"))
                .child(self.trim_button("Cancel export", Action::CancelExport, true, cx))))
            .child(div().text_sm().text_color(rgb(palette::color(palette::SECONDARY))).child(editor.status.clone()))
            .when(editor.result.is_some(), |el| el.child(self.trim_button("Open exported clip", Action::OpenResult, true, cx)))
    }
    pub(super) fn render_trim_dialog(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        if !matches!(self.page, Page::Library | Page::Pins) {
            return None;
        }
        let editor = self.trim_editor.as_ref()?;
        let field = editor.save_field.as_ref()?;
        let (start, end) = editor.selection.seconds(&editor.media);
        let plan = trim::discord_plan(end - start, editor.media.audio_streams);
        let discord = editor.export_preset == trim::ExportPreset::Discord;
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
                    .child("Save trimmed clip"),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(palette::color(palette::SECONDARY)))
                    .child("Filename for the saved clip"),
            )
            .child(
                div()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(palette::color(palette::BORDER_STRONG)))
                    .bg(rgb(palette::color(palette::RAISED)))
                    .child(field.clone()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(palette::color(palette::SUBTLE)))
                    .child("Overwrite replaces the original and uses the entered filename."),
            )
            .when(!editor.overwrite_confirm, |el| el.child(
                div().id("discord-export-preset").p_3().rounded_md()
                    .bg(rgb(palette::color(if discord { palette::SELECTED } else { palette::RAISED })))
                    .cursor_pointer()
                    .on_click(cx.listener(|view, _, window, cx| view.trim_action(Action::ToggleDiscord, window, cx)))
                    .flex().flex_col().gap_1()
                    .child(div().text_sm().text_color(rgb(palette::color(palette::TEXT)))
                        .child(if discord { "Discord — Under 20 MB · Selected" } else { "Discord — Under 20 MB" }))
                    .child(div().text_xs().text_color(rgb(palette::color(palette::MUTED)))
                        .child("Optional. May reduce video quality to meet the size limit. Click to toggle."))
                    .when(discord, |item| item.child(
                        div().text_xs().text_color(rgb(palette::color(palette::HIGHLIGHT)))
                            .child(match &plan {
                                Ok(plan) => format!("Estimated size: {:.2} MB", plan.estimated_bytes as f64 / 1_000_000.0),
                                Err(error) => error.clone(),
                            })
                    )),
            ))
            .when_some(editor.save_error.clone(), |el, error| {
                el.child(
                    div()
                        .text_sm()
                        .text_color(rgb(palette::color(palette::ERROR)))
                        .child(error),
                )
            })
            .when(!editor.overwrite_confirm, |el| {
                el.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(self.trim_button("Cancel", Action::CancelSave, true, cx))
                        .child(self.trim_button(
                            "Overwrite original",
                            Action::AskOverwrite,
                            true,
                            cx,
                        ))
                        .child(self.trim_button("Duplicate", Action::Duplicate, true, cx)),
                )
            })
            .when(editor.overwrite_confirm, |el| {
                el.child(
                    div()
                        .p_3()
                        .rounded_md()
                        .bg(rgb(palette::color(palette::RAISED)))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child("Replace the original clip after the trimmed export is validated?")
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(self.trim_button(
                                    "Go back",
                                    Action::DismissOverwrite,
                                    true,
                                    cx,
                                ))
                                .child(self.trim_button(
                                    "Confirm overwrite",
                                    Action::ConfirmOverwrite,
                                    true,
                                    cx,
                                )),
                        ),
                )
            });
        Some(
            div()
                .id("trim-save-overlay")
                .absolute()
                .top(px(0.))
                .left(px(0.))
                .size_full()
                .occlude()
                .bg(gpui::rgba(0x100b18aa))
                .capture_key_down(cx.listener(|view, event: &gpui::KeyDownEvent, window, cx| {
                    use super::dialog_keys::{DialogKey, dialog_key};
                    let action = match dialog_key(
                        &event.keystroke.key,
                        event.keystroke.modifiers.modified(),
                        event.is_held,
                    ) {
                        DialogKey::Submit => {
                            if view
                                .trim_editor
                                .as_ref()
                                .is_some_and(|e| e.overwrite_confirm)
                            {
                                Action::ConfirmOverwrite
                            } else {
                                Action::Duplicate
                            }
                        }
                        DialogKey::Cancel => {
                            if view
                                .trim_editor
                                .as_ref()
                                .is_some_and(|e| e.overwrite_confirm)
                            {
                                Action::DismissOverwrite
                            } else {
                                Action::CancelSave
                            }
                        }
                        DialogKey::ConsumeRepeat => {
                            cx.stop_propagation();
                            return;
                        }
                        DialogKey::Other => return,
                    };
                    cx.stop_propagation();
                    view.trim_action(action, window, cx);
                }))
                .flex()
                .items_center()
                .justify_center()
                .child(panel),
        )
    }
}
