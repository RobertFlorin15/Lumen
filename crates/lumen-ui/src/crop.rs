use lumen_core::{CropAspect, CropRect, ExportFormat, ViewportCamera};

/// Interactive handles on the non-destructive quick crop box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CropHandle {
    Move,
    N,
    S,
    E,
    W,
    Nw,
    Ne,
    Sw,
    Se,
}

#[derive(Debug, Clone, Copy)]
pub struct CropDrag {
    pub handle: CropHandle,
    pub start_cursor_local: (f32, f32),
    pub start_rect: CropRect,
}

#[derive(Debug, Clone)]
pub struct CropState {
    pub active: bool,
    pub rect: CropRect,
    pub aspect: CropAspect,
    pub format: ExportFormat,
    pub quality: u8,
    pub drag: Option<CropDrag>,
}

impl Default for CropState {
    fn default() -> Self {
        Self {
            active: false,
            rect: CropRect {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            },
            aspect: CropAspect::Free,
            format: ExportFormat::Png,
            quality: 92,
            drag: None,
        }
    }
}

impl CropState {
    pub fn begin(&mut self, eff_w: u32, eff_h: u32) {
        let bw = eff_w.max(1);
        let bh = eff_h.max(1);
        let rw = ((bw as f32 * 0.8).round() as u32).clamp(1, bw);
        let rh = ((bh as f32 * 0.8).round() as u32).clamp(1, bh);
        self.rect = CropRect {
            x: (bw - rw) / 2,
            y: (bh - rh) / 2,
            width: rw,
            height: rh,
        };
        self.aspect = CropAspect::Free;
        self.drag = None;
        self.active = true;
    }

    pub fn cancel(&mut self) {
        self.active = false;
        self.drag = None;
    }

    pub fn set_aspect(&mut self, aspect: CropAspect, bounds: (u32, u32)) {
        self.aspect = aspect;
        let cx = self.rect.x + self.rect.width / 2;
        let cy = self.rect.y + self.rect.height / 2;
        let mut r = ViewportCamera::clamp_crop_rect(self.rect, bounds, aspect.ratio());
        r.x = cx
            .saturating_sub(r.width / 2)
            .min(bounds.0.max(1).saturating_sub(r.width));
        r.y = cy
            .saturating_sub(r.height / 2)
            .min(bounds.1.max(1).saturating_sub(r.height));
        self.rect = r;
    }

    pub fn cycle_quality(&mut self) {
        self.quality = match self.quality {
            85 => 92,
            92 => 98,
            98 => 75,
            _ => 85,
        };
    }

    /// Hit-tests corners, edges, and interior of `rect_local` in viewport-local logical coordinates.
    pub fn hit_test(cursor: (f32, f32), rect_local: (f32, f32, f32, f32)) -> Option<CropHandle> {
        let (x, y, w, h) = rect_local;
        let (cx, cy) = cursor;
        let grab = 12.0_f32;
        let near_l = (cx - x).abs() <= grab;
        let near_r = (cx - (x + w)).abs() <= grab;
        let near_t = (cy - y).abs() <= grab;
        let near_b = (cy - (y + h)).abs() <= grab;
        let in_x = cx >= x - grab && cx <= x + w + grab;
        let in_y = cy >= y - grab && cy <= y + h + grab;

        if near_l && near_t {
            Some(CropHandle::Nw)
        } else if near_r && near_t {
            Some(CropHandle::Ne)
        } else if near_l && near_b {
            Some(CropHandle::Sw)
        } else if near_r && near_b {
            Some(CropHandle::Se)
        } else if near_t && in_x {
            Some(CropHandle::N)
        } else if near_b && in_x {
            Some(CropHandle::S)
        } else if near_l && in_y {
            Some(CropHandle::W)
        } else if near_r && in_y {
            Some(CropHandle::E)
        } else if cx >= x && cx <= x + w && cy >= y && cy <= y + h {
            Some(CropHandle::Move)
        } else {
            None
        }
    }

    /// Computes a new clamped `CropRect` given image-space delta `(dx, dy)` from the drag start.
    pub fn apply_drag(
        handle: CropHandle,
        start: CropRect,
        dx_img: i32,
        dy_img: i32,
        bounds: (u32, u32),
        aspect: Option<(u32, u32)>,
    ) -> CropRect {
        let bw = bounds.0.max(1) as i32;
        let bh = bounds.1.max(1) as i32;
        let min_sz = 16.min(bw).min(bh).max(1);

        let mut left = start.x as i32;
        let mut top = start.y as i32;
        let mut right = left + start.width as i32;
        let mut bottom = top + start.height as i32;

        match handle {
            CropHandle::Move => {
                let w = right - left;
                let h = bottom - top;
                let nx = (left + dx_img).clamp(0, (bw - w).max(0));
                let ny = (top + dy_img).clamp(0, (bh - h).max(0));
                return CropRect {
                    x: nx as u32,
                    y: ny as u32,
                    width: w as u32,
                    height: h as u32,
                };
            }
            CropHandle::N => top = (top + dy_img).clamp(0, bottom - min_sz),
            CropHandle::S => bottom = (bottom + dy_img).clamp(top + min_sz, bh),
            CropHandle::W => left = (left + dx_img).clamp(0, right - min_sz),
            CropHandle::E => right = (right + dx_img).clamp(left + min_sz, bw),
            CropHandle::Nw => {
                left = (left + dx_img).clamp(0, right - min_sz);
                top = (top + dy_img).clamp(0, bottom - min_sz);
            }
            CropHandle::Ne => {
                right = (right + dx_img).clamp(left + min_sz, bw);
                top = (top + dy_img).clamp(0, bottom - min_sz);
            }
            CropHandle::Sw => {
                left = (left + dx_img).clamp(0, right - min_sz);
                bottom = (bottom + dy_img).clamp(top + min_sz, bh);
            }
            CropHandle::Se => {
                right = (right + dx_img).clamp(left + min_sz, bw);
                bottom = (bottom + dy_img).clamp(top + min_sz, bh);
            }
        }

        let mut rect = CropRect {
            x: left as u32,
            y: top as u32,
            width: (right - left).max(1) as u32,
            height: (bottom - top).max(1) as u32,
        };
        if let Some(ratio) = aspect {
            rect = ViewportCamera::clamp_crop_rect(rect, bounds, Some(ratio));
        }
        rect
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_test_and_drag_resize_clamp_properly() {
        let rect_local = (100.0, 100.0, 200.0, 150.0);
        assert_eq!(CropState::hit_test((100.0, 100.0), rect_local), Some(CropHandle::Nw));
        assert_eq!(CropState::hit_test((300.0, 250.0), rect_local), Some(CropHandle::Se));
        assert_eq!(CropState::hit_test((200.0, 175.0), rect_local), Some(CropHandle::Move));
        assert_eq!(CropState::hit_test((10.0, 10.0), rect_local), None);

        let start = CropRect {
            x: 100,
            y: 100,
            width: 200,
            height: 200,
        };
        let moved = CropState::apply_drag(CropHandle::Move, start, 900, -500, (500, 400), None);
        assert_eq!(moved.x, 300);
        assert_eq!(moved.y, 0);

        let resized = CropState::apply_drag(CropHandle::Se, start, 100, 50, (500, 400), Some((1, 1)));
        assert_eq!(resized.width, resized.height);
        assert!(resized.x + resized.width <= 500);
    }
}
