use lumen_core::{AnnotationColor, AnnotationItem, AnnotationTool};

const MAX_UNDO_DEPTH: usize = 50;

/// Drag handle for moving or resizing a placed Screenshot Markup annotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnnotateHandle {
    Move,
    Start,
    End,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// Active pointer drag targeting an existing placed annotation.
#[derive(Debug, Clone)]
pub struct AnnotateDrag {
    pub index: usize,
    pub handle: AnnotateHandle,
    pub start_cursor_img: (f32, f32),
    pub start_item: AnnotationItem,
    pub moved: bool,
    pub snapshot_before: Vec<AnnotationItem>,
}

/// Non-destructive Screenshot Markup overlay state (`A`).
#[derive(Debug, Clone)]
pub struct AnnotateState {
    pub active: bool,
    pub select_mode: bool,
    pub tool: AnnotationTool,
    pub color: AnnotationColor,
    pub stroke_px: f32,
    pub items: Vec<AnnotationItem>,
    pub undo_stack: Vec<Vec<AnnotationItem>>,
    pub redo_stack: Vec<Vec<AnnotationItem>>,
    pub draft: Option<AnnotationItem>,
    pub selected: Option<usize>,
    pub drag: Option<AnnotateDrag>,
    pub editing_text: Option<usize>,
}

impl Default for AnnotateState {
    fn default() -> Self {
        Self::new()
    }
}

impl AnnotateState {
    pub fn new() -> Self {
        Self {
            active: false,
            select_mode: false,
            tool: AnnotationTool::Arrow,
            color: AnnotationColor::Red,
            stroke_px: 4.0,
            items: Vec::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            draft: None,
            selected: None,
            drag: None,
            editing_text: None,
        }
    }

    pub fn has_items(&self) -> bool {
        !self.items.is_empty()
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn push_undo_snapshot(&mut self, snapshot: Vec<AnnotationItem>) {
        self.undo_stack.push(snapshot);
        if self.undo_stack.len() > MAX_UNDO_DEPTH {
            let overflow = self.undo_stack.len() - MAX_UNDO_DEPTH;
            self.undo_stack.drain(0..overflow);
        }
        self.redo_stack.clear();
    }

    pub fn commit(&mut self, item: AnnotationItem) {
        let snapshot = self.items.clone();
        self.push_undo_snapshot(snapshot);
        self.items.push(item);
        self.selected = Some(self.items.len() - 1);
    }

    pub fn undo(&mut self) -> bool {
        self.selected = None;
        self.drag = None;
        self.editing_text = None;
        if let Some(prev) = self.undo_stack.pop() {
            let current = std::mem::replace(&mut self.items, prev);
            self.redo_stack.push(current);
            true
        } else {
            false
        }
    }

    pub fn redo(&mut self) -> bool {
        self.selected = None;
        self.drag = None;
        self.editing_text = None;
        if let Some(next) = self.redo_stack.pop() {
            let current = std::mem::replace(&mut self.items, next);
            self.undo_stack.push(current);
            true
        } else {
            false
        }
    }

    /// Clears all placed annotations while preserving an undo snapshot so `Ctrl+Z` restores them.
    pub fn clear(&mut self) {
        if !self.items.is_empty() {
            let snapshot = self.items.clone();
            self.push_undo_snapshot(snapshot);
        }
        self.items.clear();
        self.draft = None;
        self.selected = None;
        self.drag = None;
        self.editing_text = None;
    }

    /// Resets all markup state (including undo/redo stacks) when switching to another image.
    pub fn reset_for_new_image(&mut self) {
        self.active = false;
        self.select_mode = false;
        self.items.clear();
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.draft = None;
        self.selected = None;
        self.drag = None;
        self.editing_text = None;
    }

    pub fn delete_selected(&mut self) -> bool {
        let Some(idx) = self.selected else {
            return false;
        };
        if idx >= self.items.len() {
            self.selected = None;
            return false;
        }
        let snapshot = self.items.clone();
        self.push_undo_snapshot(snapshot);
        self.items.remove(idx);
        self.selected = None;
        self.drag = None;
        self.editing_text = None;
        true
    }

    pub fn apply_color(&mut self, color: AnnotationColor) {
        self.color = color;
        if let Some(idx) = self.selected
            && let Some(item) = self.items.get(idx)
            && item.color != color
        {
            let snapshot = self.items.clone();
            self.push_undo_snapshot(snapshot);
            if let Some(item) = self.items.get_mut(idx) {
                item.color = color;
            }
        }
    }

    pub fn cycle_stroke(&mut self) {
        let next = match self.stroke_px as i32 {
            0..=3 => 4.0,
            4..=5 => 7.0,
            6..=9 => 12.0,
            _ => 2.5,
        };
        self.stroke_px = next;
        if let Some(idx) = self.selected
            && idx < self.items.len()
        {
            let snapshot = self.items.clone();
            self.push_undo_snapshot(snapshot);
            if let Some(item) = self.items.get_mut(idx) {
                item.stroke_px = next;
            }
        }
    }

    pub fn nudge_selected(&mut self, dx: f32, dy: f32) -> bool {
        let Some(idx) = self.selected else {
            return false;
        };
        if idx >= self.items.len() {
            self.selected = None;
            return false;
        }
        let snapshot = self.items.clone();
        self.push_undo_snapshot(snapshot);
        if let Some(item) = self.items.get_mut(idx) {
            item.x0 += dx;
            item.y0 += dy;
            item.x1 += dx;
            item.y1 += dy;
        }
        true
    }

    pub fn finish_text_edit(&mut self) {
        let Some(idx) = self.editing_text.take() else {
            return;
        };
        if self
            .items
            .get(idx)
            .is_some_and(|it| it.text.trim().is_empty())
            && idx < self.items.len()
        {
            self.items.remove(idx);
            self.selected = None;
        } else if idx < self.items.len() {
            self.selected = Some(idx);
        }
    }

    pub fn stroke_label(&self) -> &'static str {
        match self.stroke_px as i32 {
            0..=3 => "S",
            4..=5 => "M",
            6..=9 => "L",
            _ => "XL",
        }
    }

    /// Computes an updated annotation after dragging `handle` by `(dx, dy)` in image pixels.
    pub fn apply_drag(start: &AnnotationItem, handle: AnnotateHandle, dx: f32, dy: f32) -> AnnotationItem {
        let mut out = start.clone();
        match handle {
            AnnotateHandle::Move => {
                out.x0 += dx;
                out.y0 += dy;
                out.x1 += dx;
                out.y1 += dy;
            }
            AnnotateHandle::Start => {
                out.x0 += dx;
                out.y0 += dy;
            }
            AnnotateHandle::End => {
                out.x1 += dx;
                out.y1 += dy;
            }
            AnnotateHandle::TopLeft
            | AnnotateHandle::TopRight
            | AnnotateHandle::BottomLeft
            | AnnotateHandle::BottomRight => {
                let mut lx = start.x0.min(start.x1);
                let mut ty = start.y0.min(start.y1);
                let mut rx = start.x0.max(start.x1);
                let mut by = start.y0.max(start.y1);
                match handle {
                    AnnotateHandle::TopLeft => {
                        lx += dx;
                        ty += dy;
                    }
                    AnnotateHandle::TopRight => {
                        rx += dx;
                        ty += dy;
                    }
                    AnnotateHandle::BottomLeft => {
                        lx += dx;
                        by += dy;
                    }
                    AnnotateHandle::BottomRight => {
                        rx += dx;
                        by += dy;
                    }
                    _ => unreachable!(),
                }
                out.x0 = lx;
                out.y0 = ty;
                out.x1 = rx;
                out.y1 = by;
            }
        }
        out
    }

    /// Tests whether `pt` hits a resize/endpoint handle of `item` within `handle_tol_img`.
    pub fn hit_test_handle(
        item: &AnnotationItem,
        pt: (f32, f32),
        handle_tol_img: f32,
    ) -> Option<AnnotateHandle> {
        let near = |ax: f32, ay: f32| {
            let dx = pt.0 - ax;
            let dy = pt.1 - ay;
            (dx * dx + dy * dy).sqrt() <= handle_tol_img
        };
        match item.tool {
            AnnotationTool::Arrow | AnnotationTool::Line => {
                if near(item.x0, item.y0) {
                    Some(AnnotateHandle::Start)
                } else if near(item.x1, item.y1) {
                    Some(AnnotateHandle::End)
                } else {
                    None
                }
            }
            AnnotationTool::Rect | AnnotationTool::Highlight | AnnotationTool::Blur => {
                let lx = item.x0.min(item.x1);
                let ty = item.y0.min(item.y1);
                let rx = item.x0.max(item.x1);
                let by = item.y0.max(item.y1);
                if near(lx, ty) {
                    Some(AnnotateHandle::TopLeft)
                } else if near(rx, ty) {
                    Some(AnnotateHandle::TopRight)
                } else if near(lx, by) {
                    Some(AnnotateHandle::BottomLeft)
                } else if near(rx, by) {
                    Some(AnnotateHandle::BottomRight)
                } else {
                    None
                }
            }
            AnnotationTool::Text => None,
        }
    }

    fn hit_test_body(
        item: &AnnotationItem,
        pt: (f32, f32),
        tol_img: f32,
        screen_px_per_img_px: (f32, f32),
        allow_rect_interior: bool,
    ) -> bool {
        match item.tool {
            AnnotationTool::Text => {
                let (sx, sy) = (
                    screen_px_per_img_px.0.max(0.05),
                    screen_px_per_img_px.1.max(0.05),
                );
                let w_screen = (item.text.chars().count() as f32 * 7.2 + 18.0).max(40.0);
                let h_screen = 24.0;
                let w_img = w_screen / sx;
                let h_img = h_screen / sy;
                pt.0 >= item.x0 - tol_img * 0.25
                    && pt.0 <= item.x0 + w_img + tol_img * 0.25
                    && pt.1 >= item.y0 - tol_img * 0.25
                    && pt.1 <= item.y0 + h_img + tol_img * 0.25
            }
            AnnotationTool::Arrow | AnnotationTool::Line => {
                let tol = tol_img.max(item.stroke_px * 0.75);
                point_to_segment_distance(pt, (item.x0, item.y0), (item.x1, item.y1)) <= tol
            }
            AnnotationTool::Rect => {
                let lx = item.x0.min(item.x1);
                let ty = item.y0.min(item.y1);
                let rx = item.x0.max(item.x1);
                let by = item.y0.max(item.y1);
                let tol = tol_img.max(item.stroke_px * 0.75);
                let in_outer =
                    pt.0 >= lx - tol && pt.0 <= rx + tol && pt.1 >= ty - tol && pt.1 <= by + tol;
                if !in_outer {
                    return false;
                }
                if allow_rect_interior {
                    return true;
                }
                (pt.0 - lx).abs() <= tol
                    || (pt.0 - rx).abs() <= tol
                    || (pt.1 - ty).abs() <= tol
                    || (pt.1 - by).abs() <= tol
            }
            AnnotationTool::Blur | AnnotationTool::Highlight => {
                let lx = item.x0.min(item.x1);
                let ty = item.y0.min(item.y1);
                let rx = item.x0.max(item.x1);
                let by = item.y0.max(item.y1);
                let pad = tol_img * 0.25;
                pt.0 >= lx - pad && pt.0 <= rx + pad && pt.1 >= ty - pad && pt.1 <= by + pad
            }
        }
    }

    /// Returns the topmost grabbable annotation and handle at image pixel coordinate `pt`.
    pub fn hit_test_topmost(
        &self,
        pt: (f32, f32),
        tol_img: f32,
        screen_px_per_img_px: (f32, f32),
    ) -> Option<(usize, AnnotateHandle)> {
        if let Some(idx) = self.selected
            && let Some(item) = self.items.get(idx)
        {
            if let Some(handle) = Self::hit_test_handle(item, pt, tol_img) {
                return Some((idx, handle));
            }
            if Self::hit_test_body(item, pt, tol_img, screen_px_per_img_px, true) {
                return Some((idx, AnnotateHandle::Move));
            }
        }

        for (idx, item) in self.items.iter().enumerate().rev() {
            let grabbable = self.select_mode
                || item.tool == AnnotationTool::Text
                || matches!(
                    item.tool,
                    AnnotationTool::Arrow | AnnotationTool::Line | AnnotationTool::Rect
                )
                || (matches!(item.tool, AnnotationTool::Blur | AnnotationTool::Highlight)
                    && item.tool == self.tool);
            if !grabbable {
                continue;
            }
            let allow_rect_interior = self.select_mode;
            if Self::hit_test_body(item, pt, tol_img, screen_px_per_img_px, allow_rect_interior) {
                if self.select_mode
                    && let Some(handle) = Self::hit_test_handle(item, pt, tol_img)
                {
                    return Some((idx, handle));
                }
                return Some((idx, AnnotateHandle::Move));
            }
        }

        None
    }
}

fn point_to_segment_distance(pt: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let len_sq = dx * dx + dy * dy;
    if len_sq < 1e-6 {
        return ((pt.0 - a.0).powi(2) + (pt.1 - a.1).powi(2)).sqrt();
    }
    let t = (((pt.0 - a.0) * dx + (pt.1 - a.1) * dy) / len_sq).clamp(0.0, 1.0);
    let cx = a.0 + t * dx;
    let cy = a.1 + t * dy;
    ((pt.0 - cx).powi(2) + (pt.1 - cy).powi(2)).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_item(tool: AnnotationTool, x0: f32, y0: f32, x1: f32, y1: f32) -> AnnotationItem {
        AnnotationItem {
            tool,
            x0,
            y0,
            x1,
            y1,
            color: AnnotationColor::Red,
            stroke_px: 4.0,
            text: if tool == AnnotationTool::Text {
                "Hello".into()
            } else {
                String::new()
            },
        }
    }

    #[test]
    fn snapshot_undo_redo_covers_commit_move_recolor_delete_and_clear() {
        let mut st = AnnotateState::new();
        assert!(!st.has_items());
        assert!(!st.can_undo());

        st.commit(mk_item(AnnotationTool::Rect, 10.0, 20.0, 60.0, 80.0));
        assert_eq!(st.selected, Some(0));
        assert!(st.can_undo());

        // Recolor selected item.
        st.apply_color(AnnotationColor::Blue);
        assert_eq!(st.items[0].color, AnnotationColor::Blue);
        assert!(st.undo());
        assert_eq!(st.items[0].color, AnnotationColor::Red);
        assert!(st.redo());
        assert_eq!(st.items[0].color, AnnotationColor::Blue);

        // Nudge selected item.
        st.selected = Some(0);
        assert!(st.nudge_selected(5.0, -3.0));
        assert_eq!(st.items[0].x0, 15.0);
        assert_eq!(st.items[0].y0, 17.0);
        assert!(st.undo());
        assert_eq!(st.items[0].x0, 10.0);

        // Clear is undoable.
        st.clear();
        assert!(!st.has_items());
        assert!(st.undo());
        assert_eq!(st.items.len(), 1);

        // Delete selected is undoable.
        st.selected = Some(0);
        assert!(st.delete_selected());
        assert!(st.items.is_empty());
        assert!(st.undo());
        assert_eq!(st.items.len(), 1);

        let s0 = st.stroke_px;
        st.cycle_stroke();
        assert_ne!(st.stroke_px, s0);

        st.reset_for_new_image();
        assert!(!st.has_items());
        assert!(!st.can_undo());
        assert!(!st.can_redo());
        assert!(!st.active);
        assert!(!st.select_mode);
    }

    #[test]
    fn hit_test_handles_arrows_rects_blur_and_text_correctly() {
        let mut st = AnnotateState::new();
        st.tool = AnnotationTool::Arrow;
        st.commit(mk_item(AnnotationTool::Arrow, 10.0, 10.0, 110.0, 10.0));
        st.commit(mk_item(AnnotationTool::Rect, 20.0, 40.0, 120.0, 140.0));
        st.commit(mk_item(AnnotationTool::Blur, 200.0, 40.0, 300.0, 140.0));
        st.commit(mk_item(AnnotationTool::Text, 50.0, 200.0, 50.0, 200.0));
        st.selected = None;

        // Arrow shaft hit.
        assert_eq!(
            st.hit_test_topmost((60.0, 11.0), 8.0, (1.0, 1.0)),
            Some((0, AnnotateHandle::Move))
        );
        // Arrow endpoint handle hit when selected.
        st.selected = Some(0);
        assert_eq!(
            st.hit_test_topmost((112.0, 10.0), 8.0, (1.0, 1.0)),
            Some((0, AnnotateHandle::End))
        );
        assert_eq!(
            st.hit_test_topmost((12.0, 10.0), 8.0, (1.0, 1.0)),
            Some((0, AnnotateHandle::Start))
        );
        st.selected = None;

        // Rect border hit vs interior miss in draw mode.
        assert_eq!(
            st.hit_test_topmost((20.0, 90.0), 8.0, (1.0, 1.0)),
            Some((1, AnnotateHandle::Move))
        );
        assert_eq!(st.hit_test_topmost((70.0, 90.0), 8.0, (1.0, 1.0)), None);

        // Rect interior hits in select mode.
        st.select_mode = true;
        assert_eq!(
            st.hit_test_topmost((70.0, 90.0), 8.0, (1.0, 1.0)),
            Some((1, AnnotateHandle::Move))
        );
        st.select_mode = false;

        // Blur is ignored when Arrow tool is active so user can draw over it,
        // but grabbable when Blur tool or select_mode is active.
        assert_eq!(st.hit_test_topmost((250.0, 90.0), 8.0, (1.0, 1.0)), None);
        st.tool = AnnotationTool::Blur;
        assert_eq!(
            st.hit_test_topmost((250.0, 90.0), 8.0, (1.0, 1.0)),
            Some((2, AnnotateHandle::Move))
        );

        // Text badge is always grabbable.
        st.tool = AnnotationTool::Arrow;
        assert_eq!(
            st.hit_test_topmost((70.0, 210.0), 8.0, (1.0, 1.0)),
            Some((3, AnnotateHandle::Move))
        );
    }

    #[test]
    fn apply_drag_moves_and_resizes_all_handles() {
        let arrow = mk_item(AnnotationTool::Arrow, 10.0, 20.0, 50.0, 60.0);
        let moved = AnnotateState::apply_drag(&arrow, AnnotateHandle::Move, 5.0, -4.0);
        assert_eq!((moved.x0, moved.y0, moved.x1, moved.y1), (15.0, 16.0, 55.0, 56.0));
        let s = AnnotateState::apply_drag(&arrow, AnnotateHandle::Start, 3.0, 4.0);
        assert_eq!((s.x0, s.y0, s.x1, s.y1), (13.0, 24.0, 50.0, 60.0));
        let e = AnnotateState::apply_drag(&arrow, AnnotateHandle::End, -10.0, 2.0);
        assert_eq!((e.x0, e.y0, e.x1, e.y1), (10.0, 20.0, 40.0, 62.0));

        // Reversed rect coordinates should normalize cleanly on corner resize.
        let rect = mk_item(AnnotationTool::Rect, 100.0, 80.0, 20.0, 30.0);
        let tl = AnnotateState::apply_drag(&rect, AnnotateHandle::TopLeft, -5.0, -10.0);
        assert_eq!((tl.x0, tl.y0, tl.x1, tl.y1), (15.0, 20.0, 100.0, 80.0));
        let tr = AnnotateState::apply_drag(&rect, AnnotateHandle::TopRight, 10.0, 5.0);
        assert_eq!((tr.x0, tr.y0, tr.x1, tr.y1), (20.0, 35.0, 110.0, 80.0));
        let bl = AnnotateState::apply_drag(&rect, AnnotateHandle::BottomLeft, 4.0, 6.0);
        assert_eq!((bl.x0, bl.y0, bl.x1, bl.y1), (24.0, 30.0, 100.0, 86.0));
        let br = AnnotateState::apply_drag(&rect, AnnotateHandle::BottomRight, -10.0, -5.0);
        assert_eq!((br.x0, br.y0, br.x1, br.y1), (20.0, 30.0, 90.0, 75.0));
    }
}
