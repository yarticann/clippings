//! Single-line GPUI input with Windows text/IME handling and selection.
use crate::palette;
use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, Element, ElementId, ElementInputHandler,
    Entity, EntityInputHandler, FocusHandle, GlobalElementId, InspectorElementId, KeyBinding,
    LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point,
    ShapedLine, SharedString, Style, TextAlign, TextRun, UTF16Selection, Window, actions, div,
    fill, point, prelude::*, px, relative, rgb, rgba, size,
};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

actions!(
    clippings_text,
    [
        SelectAll,
        Copy,
        Cut,
        Paste,
        Backspace,
        Delete,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        Home,
        End,
        SelectHome,
        SelectEnd
    ]
);

pub fn bind_keys(cx: &mut App) {
    let context = Some("ClippingsTextField");
    cx.bind_keys([
        KeyBinding::new("ctrl-a", SelectAll, context),
        KeyBinding::new("ctrl-c", Copy, context),
        KeyBinding::new("ctrl-x", Cut, context),
        KeyBinding::new("ctrl-v", Paste, context),
        KeyBinding::new("backspace", Backspace, context),
        KeyBinding::new("delete", Delete, context),
        KeyBinding::new("left", Left, context),
        KeyBinding::new("right", Right, context),
        KeyBinding::new("shift-left", SelectLeft, context),
        KeyBinding::new("shift-right", SelectRight, context),
        KeyBinding::new("home", Home, context),
        KeyBinding::new("end", End, context),
        KeyBinding::new("shift-home", SelectHome, context),
        KeyBinding::new("shift-end", SelectEnd, context),
    ]);
}

pub struct TextField {
    pub focus: FocusHandle,
    text: String,
    placeholder: SharedString,
    selection: Range<usize>,
    reversed: bool,
    marked: Option<Range<usize>>,
    line: Option<ShapedLine>,
    bounds: Option<Bounds<Pixels>>,
    selecting: bool,
}

impl TextField {
    pub fn new(placeholder: &'static str, cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            text: String::new(),
            placeholder: placeholder.into(),
            selection: 0..0,
            reversed: false,
            marked: None,
            line: None,
            bounds: None,
            selecting: false,
        }
    }

    pub fn value(&self) -> &str {
        &self.text
    }

    pub fn set_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.text = text;
        self.selection = self.text.len()..self.text.len();
        self.reversed = false;
        self.marked = None;
        cx.notify();
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.selection = 0..self.text.len();
        self.reversed = false;
        cx.notify();
    }

    fn cursor(&self) -> usize {
        if self.reversed {
            self.selection.start
        } else {
            self.selection.end
        }
    }
    fn previous(&self, at: usize) -> usize {
        self.text
            .grapheme_indices(true)
            .rev()
            .find_map(|(i, _)| (i < at).then_some(i))
            .unwrap_or(0)
    }
    fn next(&self, at: usize) -> usize {
        self.text
            .grapheme_indices(true)
            .find_map(|(i, _)| (i > at).then_some(i))
            .unwrap_or(self.text.len())
    }
    fn move_cursor(&mut self, at: usize, extend: bool, window: &Window, cx: &mut Context<Self>) {
        let anchor = if self.reversed {
            self.selection.end
        } else {
            self.selection.start
        };
        if extend {
            self.selection = anchor.min(at)..anchor.max(at);
            self.reversed = at < anchor;
        } else {
            self.selection = at..at;
            self.reversed = false;
        }
        window.notify_text_selection_changed(&self.focus);
        cx.notify();
    }
    fn from_utf16(&self, offset: usize) -> usize {
        let mut units = 0;
        for (index, ch) in self.text.char_indices() {
            if units + ch.len_utf16() > offset {
                return index;
            }
            units += ch.len_utf16();
        }
        self.text.len()
    }
    fn to_utf16(&self, offset: usize) -> usize {
        self.text[..offset.min(self.text.len())]
            .encode_utf16()
            .count()
    }
    fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.from_utf16(range.start)..self.from_utf16(range.end)
    }
    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.to_utf16(range.start)..self.to_utf16(range.end)
    }
    fn index_at(&self, pos: Point<Pixels>) -> usize {
        match (&self.line, self.bounds) {
            (Some(line), Some(bounds)) if !self.text.is_empty() => line
                .closest_index_for_x(pos.x - bounds.left())
                .min(self.text.len()),
            _ => 0,
        }
    }
    fn copy_selection(&self, cx: &mut Context<Self>) {
        if !self.selection.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.text[self.selection.clone()].to_owned(),
            ));
        }
    }
    fn erase(&mut self, backwards: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.selection.is_empty() {
            let at = self.cursor();
            let other = if backwards {
                self.previous(at)
            } else {
                self.next(at)
            };
            self.selection = at.min(other)..at.max(other);
        }
        self.replace_text_in_range(None, "", window, cx);
    }
}

impl EntityInputHandler for TextField {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range);
        *actual = Some(self.range_to_utf16(&range));
        Some(self.text[range].to_owned())
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selection),
            reversed: self.reversed,
        })
    }
    fn set_selected_text_range(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selection = self.range_from_utf16(&range);
        self.reversed = false;
        window.notify_text_selection_changed(&self.focus);
        cx.notify();
    }
    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.text.encode_utf16().count())
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|r| self.range_to_utf16(r))
    }
    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }
    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection.clone());
        let text = text.replace(['\r', '\n'], " ");
        let end = range.start + text.len();
        self.text.replace_range(range, &text);
        self.selection = end..end;
        self.reversed = false;
        self.marked = None;
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection.clone());
        let start = range.start;
        self.text.replace_range(range, text);
        self.marked = (!text.is_empty()).then_some(start..start + text.len());
        self.selection = if let Some(selected) = selected {
            let base = self.to_utf16(start);
            let len = text.encode_utf16().count();
            self.range_from_utf16(&(base + selected.start.min(len)..base + selected.end.min(len)))
        } else {
            start + text.len()..start + text.len()
        };
        self.reversed = false;
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }
    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let line = self.line.as_ref()?;
        let range = self.range_from_utf16(&range);
        Some(Bounds::from_corners(
            point(bounds.left() + line.x_for_index(range.start), bounds.top()),
            point(bounds.left() + line.x_for_index(range.end), bounds.bottom()),
        ))
    }
    fn character_index_for_point(
        &mut self,
        pos: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let local = self.bounds?.localize(&pos)?;
        Some(
            self.to_utf16(
                self.line
                    .as_ref()?
                    .closest_index_for_x(local.x)
                    .min(self.text.len()),
            ),
        )
    }
}

impl Render for TextField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);
        div()
            .key_context("ClippingsTextField")
            .track_focus(&self.focus)
            .cursor(CursorStyle::IBeam)
            .w_full()
            .h(gpui::px(36.))
            .flex()
            .items_center()
            .px_3()
            .rounded_md()
            .bg(rgb(palette::color(palette::SURFACE)))
            .border_1()
            .border_color(rgb(palette::color(if focused {
                palette::HIGHLIGHT
            } else {
                palette::BORDER_STRONG
            })))
            .text_sm()
            .text_color(rgb(palette::color(palette::TEXT)))
            .on_action(cx.listener(|f, _: &SelectAll, w, cx| {
                f.move_cursor(0, false, w, cx);
                f.move_cursor(f.text.len(), true, w, cx);
            }))
            .on_action(cx.listener(|f, _: &Left, w, cx| {
                f.move_cursor(
                    if f.selection.is_empty() {
                        f.previous(f.cursor())
                    } else {
                        f.selection.start
                    },
                    false,
                    w,
                    cx,
                )
            }))
            .on_action(cx.listener(|f, _: &Right, w, cx| {
                f.move_cursor(
                    if f.selection.is_empty() {
                        f.next(f.cursor())
                    } else {
                        f.selection.end
                    },
                    false,
                    w,
                    cx,
                )
            }))
            .on_action(cx.listener(|f, _: &SelectLeft, w, cx| {
                f.move_cursor(f.previous(f.cursor()), true, w, cx)
            }))
            .on_action(cx.listener(|f, _: &SelectRight, w, cx| {
                f.move_cursor(f.next(f.cursor()), true, w, cx)
            }))
            .on_action(cx.listener(|f, _: &Home, w, cx| f.move_cursor(0, false, w, cx)))
            .on_action(cx.listener(|f, _: &End, w, cx| f.move_cursor(f.text.len(), false, w, cx)))
            .on_action(cx.listener(|f, _: &SelectHome, w, cx| f.move_cursor(0, true, w, cx)))
            .on_action(
                cx.listener(|f, _: &SelectEnd, w, cx| f.move_cursor(f.text.len(), true, w, cx)),
            )
            .on_action(cx.listener(|f, _: &Backspace, w, cx| f.erase(true, w, cx)))
            .on_action(cx.listener(|f, _: &Delete, w, cx| f.erase(false, w, cx)))
            .on_action(cx.listener(|f, _: &Copy, _, cx| f.copy_selection(cx)))
            .on_action(cx.listener(|f, _: &Cut, w, cx| {
                f.copy_selection(cx);
                f.replace_text_in_range(None, "", w, cx);
            }))
            .on_action(cx.listener(|f, _: &Paste, w, cx| {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    f.replace_text_in_range(None, &text, w, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|f, e: &MouseDownEvent, w, cx| {
                    w.focus(&f.focus, cx);
                    f.selecting = true;
                    f.move_cursor(f.index_at(e.position), e.modifiers.shift, w, cx);
                }),
            )
            .on_mouse_move(cx.listener(|f, e: &MouseMoveEvent, w, cx| {
                if f.selecting {
                    f.move_cursor(f.index_at(e.position), true, w, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|f, _: &MouseUpEvent, _, _| f.selecting = false),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|f, _: &MouseUpEvent, _, _| f.selecting = false),
            )
            .child(FieldLine(cx.entity()))
    }
}

struct FieldLine(Entity<TextField>);
struct PaintState {
    line: ShapedLine,
    selection: Option<PaintQuad>,
    cursor: Option<PaintQuad>,
}

impl Element for FieldLine {
    type RequestLayoutState = ();
    type PrepaintState = PaintState;
    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }
    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> PaintState {
        let field = self.0.read(cx);
        let style = window.text_style();
        let display: SharedString = if field.text.is_empty() {
            field.placeholder.clone()
        } else {
            field.text.clone().into()
        };
        let run = TextRun {
            len: display.len(),
            font: style.font(),
            color: if field.text.is_empty() {
                rgb(palette::color(palette::SUBTLE)).into()
            } else {
                style.color
            },
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line = window.text_system().shape_line(
            display,
            style.font_size.to_pixels(window.rem_size()),
            &[run],
            None,
        );
        let rect = |start, end| {
            Bounds::from_corners(
                point(bounds.left() + line.x_for_index(start), bounds.top()),
                point(bounds.left() + line.x_for_index(end), bounds.bottom()),
            )
        };
        let selection = (!field.selection.is_empty()).then(|| {
            fill(
                rect(field.selection.start, field.selection.end),
                rgba(0x8b69e466),
            )
        });
        let cursor = field.selection.is_empty().then(|| {
            fill(
                Bounds::new(
                    point(
                        bounds.left() + line.x_for_index(field.cursor()),
                        bounds.top(),
                    ),
                    size(px(2.), bounds.size.height),
                ),
                rgb(palette::color(palette::HIGHLIGHT)),
            )
        });
        PaintState {
            line,
            selection,
            cursor,
        }
    }
    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        state: &mut PaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.0.read(cx).focus.clone();
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.0.clone()), cx);
        if let Some(selection) = state.selection.take() {
            window.paint_quad(selection);
        }
        let _ = state.line.paint(
            bounds.origin,
            window.line_height(),
            TextAlign::Left,
            None,
            window,
            cx,
        );
        if focus.is_focused(window)
            && let Some(cursor) = state.cursor.take()
        {
            window.paint_quad(cursor);
        }
        self.0.update(cx, |field, _| {
            field.line = Some(state.line.clone());
            field.bounds = Some(bounds);
        });
    }
}
