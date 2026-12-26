use crate::types::TransformState;

/// Minimum allowed zoom in device pixels per source image pixel (5%).
pub const MIN_ZOOM: f32 = 0.05;
/// Maximum allowed zoom in device pixels per source image pixel (3200%).
pub const MAX_ZOOM: f32 = 32.0;
/// Maximum long-edge dimension in device pixels for Tier-1 viewport-scaled atlas frames.
pub const TIER1_MAX_EDGE_PX: u32 = 4096;

/// Pure math viewport camera for 120 Hz cursor-centered zoom, clamped pan, and fit/1:1 toggles.
///
/// `zoom` is defined in **device pixels per source image pixel**, so `zoom == 1.0`
/// is always an exact 1:1 native pixel mapping regardless of HiDPI `scale_factor`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportCamera {
    pub fit_mode: bool,
    pub zoom: f32,
    /// Pan offset in logical pixels relative to the viewport center.
    pub pan_logical: (f32, f32),
    pub transform: TransformState,
}

impl Default for ViewportCamera {
    fn default() -> Self {
        Self {
            fit_mode: true,
            zoom: 1.0,
            pan_logical: (0.0, 0.0),
            transform: TransformState::default(),
        }
    }
}

impl ViewportCamera {
    pub fn reset_for_new_image(&mut self) {
        self.fit_mode = true;
        self.pan_logical = (0.0, 0.0);
        self.transform = TransformState::default();
    }

    pub fn effective_image_size(&self, native_size: (u32, u32)) -> (u32, u32) {
        self.transform.effective_size(native_size.0, native_size.1)
    }

    /// Exact zoom factor that fits the image entirely inside the viewport.
    pub fn fit_zoom(
        &self,
        viewport_logical: (f32, f32),
        scale_factor: f32,
        native_size: (u32, u32),
    ) -> f32 {
        let (iw, ih) = self.effective_image_size(native_size);
        if iw == 0 || ih == 0 || viewport_logical.0 <= 1.0 || viewport_logical.1 <= 1.0 {
            return 1.0;
        }
        let scale = scale_factor.max(0.5);
        let vw_dev = viewport_logical.0 * scale;
        let vh_dev = viewport_logical.1 * scale;
        (vw_dev / iw as f32).min(vh_dev / ih as f32).clamp(MIN_ZOOM, MAX_ZOOM)
    }

    /// Effective zoom actually used for drawing (`initial_fit` caps small images at 1.0 when in fit mode).
    pub fn resolved_zoom(
        &self,
        viewport_logical: (f32, f32),
        scale_factor: f32,
        native_size: (u32, u32),
    ) -> f32 {
        if self.fit_mode {
            self.fit_zoom(viewport_logical, scale_factor, native_size)
                .min(1.0)
                .clamp(MIN_ZOOM, MAX_ZOOM)
        } else {
            self.zoom.clamp(MIN_ZOOM, MAX_ZOOM)
        }
    }

    /// Synchronizes stored zoom with fit zoom when leaving fit mode.
    pub fn fit_to_window(
        &mut self,
        viewport_logical: (f32, f32),
        scale_factor: f32,
        native_size: (u32, u32),
    ) {
        self.fit_mode = true;
        self.pan_logical = (0.0, 0.0);
        self.zoom = self.resolved_zoom(viewport_logical, scale_factor, native_size);
    }

    /// Zooms around a cursor position in viewport-local logical coordinates, keeping the
    /// underlying image pixel fixed beneath the pointer.
    pub fn zoom_around_cursor(
        &mut self,
        factor: f32,
        cursor_logical: (f32, f32),
        viewport_logical: (f32, f32),
        scale_factor: f32,
        native_size: (u32, u32),
    ) {
        let old_zoom = self.resolved_zoom(viewport_logical, scale_factor, native_size);
        let new_zoom = (old_zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        self.set_zoom_around_cursor(
            new_zoom,
            cursor_logical,
            viewport_logical,
            scale_factor,
            native_size,
        );
    }

    pub fn set_zoom_around_cursor(
        &mut self,
        new_zoom: f32,
        cursor_logical: (f32, f32),
        viewport_logical: (f32, f32),
        scale_factor: f32,
        native_size: (u32, u32),
    ) {
        let old_zoom = self.resolved_zoom(viewport_logical, scale_factor, native_size);
        let clamped_new = new_zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        if (clamped_new - old_zoom).abs() < 1e-5 && !self.fit_mode {
            return;
        }

        let center_x = viewport_logical.0 * 0.5;
        let center_y = viewport_logical.1 * 0.5;
        let rel_x = cursor_logical.0 - center_x;
        let rel_y = cursor_logical.1 - center_y;

        let ratio = clamped_new / old_zoom.max(1e-5);
        self.pan_logical.0 = rel_x - (rel_x - self.pan_logical.0) * ratio;
        self.pan_logical.1 = rel_y - (rel_y - self.pan_logical.1) * ratio;
        self.zoom = clamped_new;
        self.fit_mode = false;
        self.clamp_pan(viewport_logical, scale_factor, native_size);
    }

    pub fn set_zoom_100(
        &mut self,
        cursor_logical: (f32, f32),
        viewport_logical: (f32, f32),
        scale_factor: f32,
        native_size: (u32, u32),
    ) {
        self.set_zoom_around_cursor(
            1.0,
            cursor_logical,
            viewport_logical,
            scale_factor,
            native_size,
        );
    }

    pub fn toggle_fit_100(
        &mut self,
        cursor_logical: (f32, f32),
        viewport_logical: (f32, f32),
        scale_factor: f32,
        native_size: (u32, u32),
    ) {
        if self.fit_mode {
            self.set_zoom_100(cursor_logical, viewport_logical, scale_factor, native_size);
        } else {
            self.fit_to_window(viewport_logical, scale_factor, native_size);
        }
    }

    pub fn pan_by(
        &mut self,
        dx_logical: f32,
        dy_logical: f32,
        viewport_logical: (f32, f32),
        scale_factor: f32,
        native_size: (u32, u32),
    ) {
        if self.fit_mode {
            return;
        }
        self.pan_logical.0 += dx_logical;
        self.pan_logical.1 += dy_logical;
        self.clamp_pan(viewport_logical, scale_factor, native_size);
    }

    pub fn clamp_pan(
        &mut self,
        viewport_logical: (f32, f32),
        scale_factor: f32,
        native_size: (u32, u32),
    ) {
        let (_, _, disp_w, disp_h) =
            self.image_rect_logical(viewport_logical, scale_factor, native_size);
        let max_pan_x = ((disp_w - viewport_logical.0) * 0.5).max(0.0);
        let max_pan_y = ((disp_h - viewport_logical.1) * 0.5).max(0.0);
        self.pan_logical.0 = self.pan_logical.0.clamp(-max_pan_x, max_pan_x);
        self.pan_logical.1 = self.pan_logical.1.clamp(-max_pan_y, max_pan_y);
    }

    /// Computes `(x, y, width, height)` in viewport-local logical pixels.
    pub fn image_rect_logical(
        &self,
        viewport_logical: (f32, f32),
        scale_factor: f32,
        native_size: (u32, u32),
    ) -> (f32, f32, f32, f32) {
        let (iw, ih) = self.effective_image_size(native_size);
        let scale = scale_factor.max(0.5);
        let z = self.resolved_zoom(viewport_logical, scale, native_size);
        let disp_w = (iw as f32 * z) / scale;
        let disp_h = (ih as f32 * z) / scale;
        let x = (viewport_logical.0 - disp_w) * 0.5 + if self.fit_mode { 0.0 } else { self.pan_logical.0 };
        let y = (viewport_logical.1 - disp_h) * 0.5 + if self.fit_mode { 0.0 } else { self.pan_logical.1 };
        (x, y, disp_w, disp_h)
    }

    /// Returns desired Tier-1 texture size in device pixels (oriented, capped to `min(native, 4096)`).
    pub fn desired_tier1_device_size(
        &self,
        viewport_logical: (f32, f32),
        scale_factor: f32,
        native_size: (u32, u32),
    ) -> (u32, u32) {
        let (iw, ih) = self.effective_image_size(native_size);
        if iw == 0 || ih == 0 {
            return (1, 1);
        }
        let scale = scale_factor.max(0.5);
        let z = self.resolved_zoom(viewport_logical, scale, native_size);
        let target_w = (iw as f32 * z).ceil().max(1.0);
        let target_h = (ih as f32 * z).ceil().max(1.0);

        let long_target = target_w.max(target_h);
        let long_cap = (iw.max(ih)).min(TIER1_MAX_EDGE_PX) as f32;
        if long_target > long_cap {
            let s = long_cap / long_target;
            (
                (target_w * s).round().max(1.0) as u32,
                (target_h * s).round().max(1.0) as u32,
            )
        } else {
            (target_w as u32, target_h as u32)
        }
    }

    pub fn zoom_percent(
        &self,
        viewport_logical: (f32, f32),
        scale_factor: f32,
        native_size: (u32, u32),
    ) -> u32 {
        (self.resolved_zoom(viewport_logical, scale_factor, native_size) * 100.0).round() as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_zoom_handles_hidpi_and_rotation() {
        let mut cam = ViewportCamera::default();
        // 4000x2000 image in 1000x500 logical viewport at 2x scale = 2000x1000 device px
        let z = cam.fit_zoom((1000.0, 500.0), 2.0, (4000, 2000));
        assert!((z - 0.5).abs() < 1e-4);

        // Rotated 90° => 2000x4000 inside 2000x1000 device px => limited by height: 1000/4000 = 0.25
        cam.transform.rotate_cw();
        let z_rot = cam.fit_zoom((1000.0, 500.0), 2.0, (4000, 2000));
        assert!((z_rot - 0.25).abs() < 1e-4);
    }

    #[test]
    fn initial_fit_does_not_upscale_small_icons() {
        let cam = ViewportCamera::default();
        let z = cam.resolved_zoom((1280.0, 800.0), 1.0, (64, 64));
        assert!((z - 1.0).abs() < 1e-4);
    }

    #[test]
    fn zoom_around_cursor_keeps_image_point_anchored() {
        let mut cam = ViewportCamera::default();
        let vp = (1000.0, 800.0);
        let scale = 1.0;
        let native = (2000, 1600);
        let cursor = (720.0, 250.0);

        let (x0, y0, _, _) = cam.image_rect_logical(vp, scale, native);
        let z0 = cam.resolved_zoom(vp, scale, native);
        let img_x0 = (cursor.0 - x0) / z0;
        let img_y0 = (cursor.1 - y0) / z0;

        cam.zoom_around_cursor(2.0, cursor, vp, scale, native);

        let (x1, y1, _, _) = cam.image_rect_logical(vp, scale, native);
        let z1 = cam.resolved_zoom(vp, scale, native);
        let img_x1 = (cursor.0 - x1) / z1;
        let img_y1 = (cursor.1 - y1) / z1;

        assert!((img_x0 - img_x1).abs() < 0.05);
        assert!((img_y0 - img_y1).abs() < 0.05);
    }

    #[test]
    fn pan_clamps_to_image_edges() {
        let mut cam = ViewportCamera::default();
        let vp = (1000.0, 800.0);
        let native = (2000, 1600);
        cam.set_zoom_100((500.0, 400.0), vp, 1.0, native);
        cam.pan_by(9999.0, -9999.0, vp, 1.0, native);
        assert!((cam.pan_logical.0 - 500.0).abs() < 1e-3);
        assert!((cam.pan_logical.1 + 400.0).abs() < 1e-3);
    }

    #[test]
    fn tier1_device_size_respects_cap() {
        let mut cam = ViewportCamera::default();
        let vp = (1920.0, 1080.0);
        let native = (12000, 8000);
        cam.set_zoom_100((960.0, 540.0), vp, 1.0, native);
        let (tw, th) = cam.desired_tier1_device_size(vp, 1.0, native);
        assert!(tw <= TIER1_MAX_EDGE_PX && th <= TIER1_MAX_EDGE_PX);
        assert_eq!(tw, 4096);
    }
}
