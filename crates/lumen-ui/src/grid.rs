use std::ops::Range;

/// Virtualized 120 Hz contact-sheet grid layout state for browsing folders with thousands of photos.
#[derive(Debug, Clone, Default)]
pub struct GridViewState {
    pub visible: bool,
    pub scroll_offset_px: f32,
    pub selected_index: usize,
}

impl GridViewState {
    pub const HEADER_HEIGHT: f32 = 54.0;
    pub const PAD_X: f32 = 18.0;
    pub const PAD_Y: f32 = 16.0;
    pub const CELL_MIN_W: f32 = 168.0;
    pub const CELL_GAP: f32 = 12.0;
    pub const THUMB_H: f32 = 118.0;
    pub const LABEL_H: f32 = 26.0;
    pub const CELL_H: f32 = Self::THUMB_H + Self::LABEL_H;
    pub const ROW_STRIDE: f32 = Self::CELL_H + Self::CELL_GAP;
    pub const RENDER_OVERSCAN_ROWS: usize = 2;
    pub const REQUEST_OVERSCAN_ROWS: usize = 4;

    pub fn new() -> Self {
        Self::default()
    }

    pub fn columns(&self, viewport_w: f32) -> usize {
        let usable = (viewport_w - Self::PAD_X * 2.0 + Self::CELL_GAP).max(Self::CELL_MIN_W);
        ((usable / (Self::CELL_MIN_W + Self::CELL_GAP)).floor() as usize).max(1)
    }

    pub fn cell_width(&self, viewport_w: f32) -> f32 {
        let cols = self.columns(viewport_w) as f32;
        let usable =
            (viewport_w - Self::PAD_X * 2.0 - Self::CELL_GAP * (cols - 1.0)).max(Self::CELL_MIN_W);
        usable / cols
    }

    pub fn row_count(&self, total: usize, viewport_w: f32) -> usize {
        if total == 0 {
            return 0;
        }
        let cols = self.columns(viewport_w);
        total.div_ceil(cols)
    }

    pub fn max_scroll(&self, total: usize, viewport_w: f32, viewport_h: f32) -> f32 {
        let rows = self.row_count(total, viewport_w);
        if rows == 0 {
            return 0.0;
        }
        let content_h = Self::PAD_Y * 2.0 + rows as f32 * Self::ROW_STRIDE - Self::CELL_GAP;
        let view_h = (viewport_h - Self::HEADER_HEIGHT).max(1.0);
        (content_h - view_h).max(0.0)
    }

    pub fn clamp_scroll(&mut self, total: usize, viewport_w: f32, viewport_h: f32) {
        let max_s = self.max_scroll(total, viewport_w, viewport_h);
        self.scroll_offset_px = self.scroll_offset_px.clamp(0.0, max_s);
    }

    pub fn scroll_by(&mut self, delta_px: f32, total: usize, viewport_w: f32, viewport_h: f32) {
        self.scroll_offset_px += delta_px;
        self.clamp_scroll(total, viewport_w, viewport_h);
    }

    pub fn ensure_index_visible(
        &mut self,
        index: usize,
        total: usize,
        viewport_w: f32,
        viewport_h: f32,
    ) {
        if total == 0 || viewport_w <= 1.0 || viewport_h <= 1.0 {
            return;
        }
        let idx = index.min(total - 1);
        self.selected_index = idx;
        let cols = self.columns(viewport_w);
        let row = idx / cols;
        let item_top = Self::PAD_Y + row as f32 * Self::ROW_STRIDE;
        let item_bottom = item_top + Self::CELL_H;
        let view_h = (viewport_h - Self::HEADER_HEIGHT).max(1.0);
        let view_top = self.scroll_offset_px + Self::PAD_Y;
        let view_bottom = self.scroll_offset_px + view_h - Self::PAD_Y;

        if item_top < view_top {
            self.scroll_offset_px = item_top - Self::PAD_Y;
        } else if item_bottom > view_bottom {
            self.scroll_offset_px = item_bottom - view_h + Self::PAD_Y;
        }
        self.clamp_scroll(total, viewport_w, viewport_h);
    }

    pub fn move_selection(
        &mut self,
        delta: isize,
        total: usize,
        viewport_w: f32,
        viewport_h: f32,
    ) {
        if total == 0 {
            self.selected_index = 0;
            return;
        }
        let next = (self.selected_index as isize + delta).clamp(0, total as isize - 1) as usize;
        self.ensure_index_visible(next, total, viewport_w, viewport_h);
    }

    pub fn visible_range(&self, total: usize, viewport_w: f32, viewport_h: f32) -> Range<usize> {
        self.range_with_overscan(total, viewport_w, viewport_h, Self::RENDER_OVERSCAN_ROWS)
    }

    pub fn request_range(&self, total: usize, viewport_w: f32, viewport_h: f32) -> Range<usize> {
        self.range_with_overscan(total, viewport_w, viewport_h, Self::REQUEST_OVERSCAN_ROWS)
    }

    fn range_with_overscan(
        &self,
        total: usize,
        viewport_w: f32,
        viewport_h: f32,
        overscan_rows: usize,
    ) -> Range<usize> {
        if total == 0 || viewport_w <= 1.0 || viewport_h <= 1.0 {
            return 0..0;
        }
        let cols = self.columns(viewport_w);
        let rows = total.div_ceil(cols);
        let view_h = (viewport_h - Self::HEADER_HEIGHT).max(1.0);
        let start_px = (self.scroll_offset_px - Self::PAD_Y).max(0.0);
        let end_px = (self.scroll_offset_px + view_h).max(0.0);
        let first_row = (start_px / Self::ROW_STRIDE).floor() as usize;
        let last_row = (end_px / Self::ROW_STRIDE).ceil() as usize;
        let r0 = first_row.saturating_sub(overscan_rows).min(rows);
        let r1 = last_row.saturating_add(overscan_rows).min(rows);
        (r0 * cols).min(total)..(r1 * cols).min(total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_virtualizes_5000_photos_and_clamps_navigation() {
        let mut grid = GridViewState::new();
        let cols = grid.columns(1280.0);
        assert!(cols >= 5);

        grid.ensure_index_visible(2500, 5000, 1280.0, 800.0);
        let vis = grid.visible_range(5000, 1280.0, 800.0);
        assert!(vis.contains(&2500));
        assert!(vis.len() < 100, "expected bounded grid slice, got {}", vis.len());

        grid.move_selection(-(cols as isize), 5000, 1280.0, 800.0);
        assert_eq!(grid.selected_index, 2500 - cols);

        grid.move_selection(99999, 5000, 1280.0, 800.0);
        assert_eq!(grid.selected_index, 4999);

        grid.move_selection(-99999, 5000, 1280.0, 800.0);
        assert_eq!(grid.selected_index, 0);
        assert_eq!(grid.scroll_offset_px, 0.0);
    }
}
