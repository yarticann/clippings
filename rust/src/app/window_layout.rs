//! Layout dimensions are logical pixels from GPUI's current client viewport.
pub(super) const RAIL: f32 = 68.0;
pub(super) const SIDEBAR: f32 = 226.0;
pub(super) const SCROLLBAR: f32 = 12.0;
const SIDEBAR_THRESHOLD: f32 = 1240.0;

#[derive(Clone, Copy, Debug)]
pub(super) struct WindowLayout {
    pub show_sidebar: bool,
    pub content_width: f32,
}

impl WindowLayout {
    pub fn for_client(width: f32) -> Self {
        let width = if width.is_finite() {
            width.max(0.0)
        } else {
            0.0
        };
        let show_sidebar = width >= SIDEBAR_THRESHOLD;
        let content_width =
            (width - RAIL - SCROLLBAR - if show_sidebar { SIDEBAR } else { 0.0 }).max(0.0);
        Self {
            show_sidebar,
            content_width,
        }
    }

    pub fn card_width(self) -> f32 {
        const CARD_MIN_WIDTH: f32 = 280.0;
        const CARD_GAP: f32 = 12.0;
        const PAGE_HORIZONTAL_PADDING: f32 = 48.0;
        let available = (self.content_width - PAGE_HORIZONTAL_PADDING).max(1.0);
        let columns = ((available + CARD_GAP) / (CARD_MIN_WIDTH + CARD_GAP))
            .floor()
            .max(1.0);
        ((available - (columns - 1.0) * CARD_GAP) / columns).max(1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn maximize_restore_and_repeated_resize_use_current_client_size() {
        let normal = WindowLayout::for_client(1400.0);
        let maximized = WindowLayout::for_client(1920.0);
        assert!(normal.show_sidebar && maximized.show_sidebar);
        assert_eq!(maximized.content_width - normal.content_width, 520.0);
        assert_eq!(
            WindowLayout::for_client(1400.0).content_width,
            normal.content_width
        );
        for width in [800.0, 999.0, 1000.0, 1217.0, 1240.0, 1366.0, 1920.0, 800.0] {
            let layout = WindowLayout::for_client(width);
            assert!(layout.content_width > 0.0);
            assert_eq!(layout.show_sidebar, width >= SIDEBAR_THRESHOLD);
            assert!(layout.card_width() <= layout.content_width);
        }
        let before_sidebar = WindowLayout::for_client(1217.0);
        let after_sidebar = WindowLayout::for_client(1240.0);
        assert!(before_sidebar.card_width() >= 280.0);
        assert!(after_sidebar.card_width() >= 280.0);
    }
}
