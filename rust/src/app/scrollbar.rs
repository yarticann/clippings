//! Geometry shared by the page scrollbar and its pointer handling.
#[derive(Clone, Copy, Debug)]
pub(super) struct ScrollbarGeometry {
    pub height: f32,
    pub max_offset: f32,
    pub thumb_height: f32,
    pub thumb_top: f32,
}

impl ScrollbarGeometry {
    pub fn new(height: f32, max_offset: f32, offset: f32) -> Self {
        let height = height.max(0.0);
        let max_offset = max_offset.max(0.0);
        let thumb_height = if max_offset == 0.0 {
            height
        } else {
            (height * height / (height + max_offset))
                .max(20.0)
                .min(height)
        };
        let travel = height - thumb_height;
        let thumb_top = if max_offset > 0.0 {
            (-offset / max_offset).clamp(0.0, 1.0) * travel
        } else {
            0.0
        };
        Self {
            height,
            max_offset,
            thumb_height,
            thumb_top,
        }
    }

    pub fn offset_at(self, pointer_y: f32, grab: f32) -> f32 {
        let travel = self.height - self.thumb_height;
        if travel <= 0.0 {
            0.0
        } else {
            -((pointer_y - grab) / travel).clamp(0.0, 1.0) * self.max_offset
        }
    }

    pub fn grab_at(self, pointer_y: f32) -> f32 {
        if (self.thumb_top..=self.thumb_top + self.thumb_height).contains(&pointer_y) {
            pointer_y - self.thumb_top
        } else {
            self.thumb_height / 2.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn maps_thumb_and_track_to_scroll_offsets() {
        let g = ScrollbarGeometry::new(100.0, 300.0, -150.0);
        assert_eq!(g.thumb_height, 25.0);
        assert_eq!(g.thumb_top, 37.5);
        assert_eq!(g.grab_at(42.5), 5.0);
        assert_eq!(g.offset_at(42.5, 5.0), -150.0);
        assert_eq!(g.offset_at(-20.0, 5.0), 0.0);
        assert_eq!(g.offset_at(200.0, 5.0), -300.0);
        assert_eq!(g.grab_at(90.0), 12.5);
    }
    #[test]
    fn empty_and_small_viewports_are_safe() {
        assert_eq!(
            ScrollbarGeometry::new(0.0, 20.0, -2.0).offset_at(2.0, 1.0),
            0.0
        );
        assert_eq!(ScrollbarGeometry::new(10.0, 0.0, 0.0).thumb_height, 10.0);
    }
}
