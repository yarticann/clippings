use crate::trim::Selection;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Hit {
    Start,
    End,
    Seek,
}

pub(super) fn clamp_playhead(position: u64, selection: Selection) -> u64 {
    position.clamp(
        selection.start,
        selection.end.saturating_sub(1).max(selection.start),
    )
}

// Handles occupy separate lanes, even when the selected range is one frame.
pub(super) fn hit_test(
    x: f32,
    y: f32,
    width: f32,
    count: u64,
    selection: Selection,
) -> Option<Hit> {
    if width <= 0.0 || count == 0 || x < 0.0 || x > width {
        return None;
    }
    let frame_x = |frame: u64| frame as f32 / count as f32 * width;
    if (0.0..18.0).contains(&y) && (x - frame_x(selection.start)).abs() <= 10.0 {
        Some(Hit::Start)
    } else if (38.0..56.0).contains(&y) && (x - frame_x(selection.end)).abs() <= 10.0 {
        Some(Hit::End)
    } else if (18.0..38.0).contains(&y) {
        Some(Hit::Seek)
    } else {
        None
    }
}

pub(super) fn frame_at(x: f32, width: f32, count: u64) -> u64 {
    if width <= 0.0 {
        return 0;
    }
    ((x / width).clamp(0.0, 1.0) as f64 * count as f64).round() as u64
}

pub(super) fn drag_delta(
    start_window_x: f32,
    current_window_x: f32,
    width: f32,
    count: u64,
) -> i64 {
    let distance = current_window_x - start_window_x;
    if width <= 0.0 || distance.abs() < 3.0 {
        0
    } else {
        (distance as f64 / width as f64 * count as f64).round() as i64
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

pub(super) fn preview_size(
    requested: f32,
    aspect: f32,
    available_w: f32,
    available_h: f32,
) -> (f32, f32) {
    let aspect = if aspect.is_finite() && aspect > 0.0 {
        aspect
    } else {
        16.0 / 9.0
    };
    let max_w = available_w
        .max(1.0)
        .min(960.0)
        .min(available_h.max(1.0).min(540.0) * aspect);
    let width = requested.max(max_w.min(160.0)).min(max_w);
    (width, width / aspect)
}

pub(super) fn resized_width(corner: Corner, width: f32, aspect: f32, dx: f32, dy: f32) -> f32 {
    let horizontal = match corner {
        Corner::TopLeft | Corner::BottomLeft => -dx,
        _ => dx,
    };
    let vertical = match corner {
        Corner::TopLeft | Corner::TopRight => -dy * aspect,
        _ => dy * aspect,
    };
    width
        + if horizontal.abs() >= vertical.abs() {
            horizontal
        } else {
            vertical
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lanes_separate_even_when_handles_coincide() {
        let s = Selection { start: 49, end: 50 };
        assert_eq!(hit_test(49.0, 8.0, 100.0, 100, s), Some(Hit::Start));
        assert_eq!(hit_test(50.0, 47.0, 100.0, 100, s), Some(Hit::End));
        assert_eq!(hit_test(50.0, 28.0, 100.0, 100, s), Some(Hit::Seek));
        assert_eq!(hit_test(80.0, 8.0, 100.0, 100, s), None);
    }
    #[test]
    fn playhead_and_steps_stay_inside_exclusive_end() {
        let s = Selection { start: 10, end: 20 };
        assert_eq!(clamp_playhead(0, s), 10);
        assert_eq!(clamp_playhead(20, s), 19);
        assert_eq!(clamp_playhead(11u64.saturating_sub(2), s), 10);
        assert_eq!(clamp_playhead(19 + 1, s), 19);
        assert_eq!(clamp_playhead(500, Selection { start: 4, end: 5 }), 4);
        assert_eq!(frame_at(-5.0, 100.0, 50), 0);
        assert_eq!(frame_at(120.0, 100.0, 50), 50);
    }
    #[test]
    fn drag_uses_window_coordinates_even_with_a_sidebar() {
        assert_eq!(drag_delta(325.0, 325.0, 1098.0, 120), 0);
        assert_eq!(drag_delta(325.0, 599.5, 1098.0, 120), 30);
        assert_eq!(drag_delta(599.5, 325.0, 1098.0, 120), -30);
        assert_eq!(drag_delta(325.0, 327.0, 1098.0, 120), 0);
    }
    #[test]
    fn resize_preserves_aspect_and_fits_available_area() {
        for (w, h) in [(300.0, 150.0), (80.0, 40.0), (2000.0, 900.0)] {
            let (x, y) = preview_size(2000.0, 16.0 / 9.0, w, h);
            assert!(x <= w && y <= h && x <= 960.0 && y <= 540.0);
            assert!((x / y - 16.0 / 9.0).abs() < 0.001);
        }
        assert_eq!(
            resized_width(Corner::TopLeft, 400.0, 2.0, -30.0, 0.0),
            430.0
        );
        assert_eq!(
            resized_width(Corner::BottomRight, 400.0, 2.0, 0.0, 20.0),
            440.0
        );
    }
}
