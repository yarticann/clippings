//! Embedded line icons. SVGs are rendered and cached by GPUI.
use crate::palette;
use gpui::{Styled, Svg, px, rgb, svg};

#[derive(Clone, Copy, Debug)]
pub enum Icon {
    Library,
    Pin,
    Diagnostics,
    Settings,
    Play,
    Save,
    Record,
    Stop,
    Folder,
    Copy,
    Trash,
    Edit,
    Trim,
    Search,
    Display,
    Mic,
    Volume,
    Clock,
    Refresh,
    Plus,
    Minus,
    Check,
    Chevron,
    ChevronLeft,
    Close,
}

impl Icon {
    fn bytes(self) -> &'static [u8] {
        match self {
            Self::Library => include_bytes!("../assets/icons/library.svg"),
            Self::Pin => include_bytes!("../assets/icons/pin.svg"),
            Self::Diagnostics => include_bytes!("../assets/icons/diagnostics.svg"),
            Self::Settings => include_bytes!("../assets/icons/settings.svg"),
            Self::Play => include_bytes!("../assets/icons/play.svg"),
            Self::Save => include_bytes!("../assets/icons/save.svg"),
            Self::Record => include_bytes!("../assets/icons/record.svg"),
            Self::Stop => include_bytes!("../assets/icons/stop.svg"),
            Self::Folder => include_bytes!("../assets/icons/folder.svg"),
            Self::Copy => include_bytes!("../assets/icons/copy.svg"),
            Self::Trash => include_bytes!("../assets/icons/trash.svg"),
            Self::Edit => include_bytes!("../assets/icons/edit.svg"),
            Self::Trim => include_bytes!("../assets/icons/trim.svg"),
            Self::Search => include_bytes!("../assets/icons/search.svg"),
            Self::Display => include_bytes!("../assets/icons/display.svg"),
            Self::Mic => include_bytes!("../assets/icons/mic.svg"),
            Self::Volume => include_bytes!("../assets/icons/volume.svg"),
            Self::Clock => include_bytes!("../assets/icons/clock.svg"),
            Self::Refresh => include_bytes!("../assets/icons/refresh.svg"),
            Self::Plus => include_bytes!("../assets/icons/plus.svg"),
            Self::Minus => include_bytes!("../assets/icons/minus.svg"),
            Self::Check => include_bytes!("../assets/icons/check.svg"),
            Self::Chevron => include_bytes!("../assets/icons/chevron.svg"),
            Self::ChevronLeft => include_bytes!("../assets/icons/chevron-left.svg"),
            Self::Close => include_bytes!("../assets/icons/close.svg"),
        }
    }
}

pub fn icon(kind: Icon, size: f32, _color: u32) -> Svg {
    svg()
        .data(kind.bytes())
        .w(px(size))
        .h(px(size))
        .text_color(rgb(palette::button_icon()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn icons_are_embedded_line_svg() {
        for icon in [
            Icon::Library,
            Icon::Pin,
            Icon::Diagnostics,
            Icon::Settings,
            Icon::Mic,
            Icon::Folder,
        ] {
            let svg = std::str::from_utf8(icon.bytes()).unwrap();
            assert!(svg.contains("stroke-linecap=\"round\"") && svg.contains("fill=\"none\""));
        }
    }
}
