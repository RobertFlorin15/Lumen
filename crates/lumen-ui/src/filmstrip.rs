use std::ops::Range;

/// Docked virtualized filmstrip layout state optimized for 120 Hz scrolling over 5,000+ photos.
#[derive(Debug, Clone, Default)]
pub struct FilmstripState {
    pub visible: bool,
    pub scroll_offset_px: f32,
}

impl FilmstripState {
    pub const STRIP_HEIGHT: f32 = 88.0;
    pub const SLOT_W: f32 = 84.0;
    pub const SLOT_H: f32 = 64.0;
    pub const SLOT_GAP: f32 = 6.0;
    pub const SLOT_STRIDE: f32 = Self::SLOT_W + Self::SLOT_GAP;
    pub const STRIP_PAD_X: f32 = 12.0;
    pub const RENDER_OVERSCAN: usize = 3;
    pub const REQUEST_OVERSCAN: usize = 6;

    pub fn new() -> Self {
        Self::default()
    }

    pub fn max_scroll(&self, total: usize, viewport_w: f32) -> f32 {
        let content_w = Self::STRIP_PAD_X * 2.0 + total as f32 * Self::SLOT_STRIDE;
        (content_w - viewport_w).max(0.0)
    }

    pub fn clamp_scroll(&mut self, total: usize, viewport_w: f32) {
        let max_s = self.max_scroll(total, viewport_w);
        self.scroll_offset_px = self.scroll_offset_px.clamp(0.0, max_s);
    }

    pub fn scroll_by(&mut self, delta_px: f32, total: usize, viewport_w: f32) {
        self.scroll_offset_px += delta_px;
        self.clamp_scroll(total, viewport_w);
    }

    pub fn ensure_index_visible(&mut self, index: usize, total: usize, viewport_w: f32) {
        if total == 0 || viewport_w <= 1.0 {
            return;
        }
        let item_left = Self::STRIP_PAD_X + index as f32 * Self::SLOT_STRIDE;
        let item_right = item_left + Self::SLOT_W;
        let view_left = self.scroll_offset_px + Self::STRIP_PAD_X;
        let view_right = self.scroll_offset_px + viewport_w - Self::STRIP_PAD_X;

        if item_left < view_left {
            self.scroll_offset_px = item_left - Self::STRIP_PAD_X;
        } else if item_right > view_right {
            self.scroll_offset_px = item_right - viewport_w + Self::STRIP_PAD_X;
        }
        self.clamp_scroll(total, viewport_w);
    }

    pub fn visible_range(&self, total: usize, viewport_w: f32) -> Range<usize> {
        self.range_with_overscan(total, viewport_w, Self::RENDER_OVERSCAN)
    }

    pub fn request_range(&self, total: usize, viewport_w: f32) -> Range<usize> {
        self.range_with_overscan(total, viewport_w, Self::REQUEST_OVERSCAN)
    }

    fn range_with_overscan(&self, total: usize, viewport_w: f32, overscan: usize) -> Range<usize> {
        if total == 0 || viewport_w <= 1.0 {
            return 0..0;
        }
        let start_px = (self.scroll_offset_px - Self::STRIP_PAD_X).max(0.0);
        let end_px = (self.scroll_offset_px + viewport_w).max(0.0);
        let first = (start_px / Self::SLOT_STRIDE).floor() as usize;
        let last = (end_px / Self::SLOT_STRIDE).ceil() as usize;
        let start = first.saturating_sub(overscan).min(total);
        let end = last.saturating_add(overscan).min(total);
        start..end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_range_is_bounded_for_5000_photos() {
        let mut strip = FilmstripState::new();
        strip.ensure_index_visible(2500, 5000, 1000.0);
        let vis = strip.visible_range(5000, 1000.0);
        assert!(vis.contains(&2500));
        assert!(vis.len() < 30, "expected virtualized slice, got {}", vis.len());
    }

    #[test]
    fn scroll_clamps_to_bounds() {
        let mut strip = FilmstripState::new();
        strip.scroll_by(-500.0, 20, 1000.0);
        assert_eq!(strip.scroll_offset_px, 0.0);

        strip.scroll_by(99999.0, 20, 1000.0);
        let expected_max = strip.max_scroll(20, 1000.0);
        assert!((strip.scroll_offset_px - expected_max).abs() < 0.01);
    }
}
