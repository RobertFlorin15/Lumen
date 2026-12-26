use crate::types::{CropRect, TileCoord, TransformState};

/// Minimum allowed zoom in device pixels per source image pixel (5%).
pub const MIN_ZOOM: f32 = 0.05;
/// Maximum allowed zoom in device pixels per source image pixel (3200%).
pub const MAX_ZOOM: f32 = 32.0;
/// Maximum long-edge dimension in device pixels for Tier-1 viewport-scaled atlas frames.
pub const TIER1_MAX_EDGE_PX: u32 = 4096;
/// Fixed edge length in pixels for Tier-2 tiles.
pub const TIER2_TILE_SIZE: u32 = 512;
/// Megapixel threshold above which rasters switch to Tier-2 tiling at zoom >= 100%.
pub const TIER2_MEGAPIXEL_THRESHOLD: u64 = 16_000_000;
/// Single-edge threshold above which rasters switch to Tier-2 tiling at zoom >= 100%.
pub const TIER2_EDGE_THRESHOLD: u32 = 4096;
/// Minimum zoom (400%) where the optional pixel grid overlay becomes active.
pub const PIXEL_GRID_MIN_ZOOM: f32 = 4.0;
/// Discrete zoom buckets (in hundredths, 100 = 1×) for vector SVG Tier-2 re-rasterization.
pub const VECTOR_ZOOM_BUCKETS_HUNDREDTHS: &[u32] =
    &[100, 150, 200, 300, 400, 600, 800, 1200, 1600];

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

    /// Returns whether Tier-2 512×512 tiling should be active for the current asset and zoom.
    pub fn needs_tier2_tiling(native_size: (u32, u32), is_vector: bool, resolved_zoom: f32) -> bool {
        if native_size.0 == 0 || native_size.1 == 0 {
            return false;
        }
        if is_vector {
            resolved_zoom > 1.05
        } else {
            let pixels = (native_size.0 as u64).saturating_mul(native_size.1 as u64);
            resolved_zoom >= 0.99
                && (pixels > TIER2_MEGAPIXEL_THRESHOLD
                    || native_size.0.max(native_size.1) > TIER2_EDGE_THRESHOLD)
        }
    }

    /// Rounds a continuous zoom factor up to the nearest discrete SVG zoom bucket (hundredths).
    pub fn vector_zoom_bucket_hundredths(resolved_zoom: f32) -> u32 {
        let target = (resolved_zoom.max(0.01) * 100.0).ceil() as u32;
        for &bucket in VECTOR_ZOOM_BUCKETS_HUNDREDTHS {
            if bucket >= target {
                return bucket;
            }
        }
        *VECTOR_ZOOM_BUCKETS_HUNDREDTHS.last().unwrap_or(&1600)
    }

    /// Computes visible Tier-2 tile coordinates (with optional overscan) sorted center-first.
    #[allow(clippy::too_many_arguments)]
    pub fn visible_tile_coords(
        &self,
        viewport_logical: (f32, f32),
        scale_factor: f32,
        native_size: (u32, u32),
        tile_size: u32,
        zoom_bucket_hundredths: u32,
        overscan_tiles: u32,
    ) -> Vec<TileCoord> {
        let (eff_w, eff_h) = self.effective_image_size(native_size);
        if eff_w == 0 || eff_h == 0 || tile_size == 0 {
            return Vec::new();
        }
        let bucket = (zoom_bucket_hundredths as f32 / 100.0).max(0.1);
        let virt_w = (eff_w as f32 * bucket).ceil().max(1.0);
        let virt_h = (eff_h as f32 * bucket).ceil().max(1.0);

        let cols = (virt_w / tile_size as f32).ceil().max(1.0) as i32;
        let rows = (virt_h / tile_size as f32).ceil().max(1.0) as i32;

        let (img_x, img_y, disp_w, disp_h) =
            self.image_rect_logical(viewport_logical, scale_factor, native_size);
        if disp_w <= 0.0 || disp_h <= 0.0 {
            return Vec::new();
        }

        let vis_left = (0.0 - img_x).max(0.0);
        let vis_top = (0.0 - img_y).max(0.0);
        let vis_right = (viewport_logical.0 - img_x).min(disp_w);
        let vis_bottom = (viewport_logical.1 - img_y).min(disp_h);
        if vis_right <= vis_left || vis_bottom <= vis_top {
            return Vec::new();
        }

        let px_per_logical_x = virt_w / disp_w;
        let px_per_logical_y = virt_h / disp_h;
        let c0 = ((vis_left * px_per_logical_x) / tile_size as f32).floor() as i32;
        let r0 = ((vis_top * px_per_logical_y) / tile_size as f32).floor() as i32;
        let c1 = ((vis_right * px_per_logical_x) / tile_size as f32).ceil() as i32 - 1;
        let r1 = ((vis_bottom * px_per_logical_y) / tile_size as f32).ceil() as i32 - 1;

        let over = overscan_tiles as i32;
        let min_c = (c0 - over).clamp(0, cols - 1);
        let max_c = (c1 + over).clamp(0, cols - 1);
        let min_r = (r0 - over).clamp(0, rows - 1);
        let max_r = (r1 + over).clamp(0, rows - 1);

        let center_x = ((viewport_logical.0 * 0.5 - img_x) * px_per_logical_x) / tile_size as f32;
        let center_y = ((viewport_logical.1 * 0.5 - img_y) * px_per_logical_y) / tile_size as f32;

        let mut coords = Vec::with_capacity(((max_c - min_c + 1) * (max_r - min_r + 1)) as usize);
        for row in min_r..=max_r {
            for col in min_c..=max_c {
                coords.push(TileCoord {
                    col: col as u32,
                    row: row as u32,
                    zoom_bucket_hundredths,
                });
            }
        }

        coords.sort_by(|a, b| {
            let da_x = a.col as f32 + 0.5 - center_x;
            let da_y = a.row as f32 + 0.5 - center_y;
            let db_x = b.col as f32 + 0.5 - center_x;
            let db_y = b.row as f32 + 0.5 - center_y;
            let da = da_x * da_x + da_y * da_y;
            let db = db_x * db_x + db_y * db_y;
            da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
        });
        coords
    }

    /// Computes exact logical `(x, y, w, h)` for a Tier-2 tile aligned with `image_rect_logical`.
    #[allow(clippy::too_many_arguments)]
    pub fn tile_rect_logical(
        &self,
        coord: TileCoord,
        tile_w: u32,
        tile_h: u32,
        tile_size: u32,
        viewport_logical: (f32, f32),
        scale_factor: f32,
        native_size: (u32, u32),
    ) -> (f32, f32, f32, f32) {
        let (eff_w, eff_h) = self.effective_image_size(native_size);
        let bucket = (coord.zoom_bucket_hundredths as f32 / 100.0).max(0.1);
        let virt_w = (eff_w as f32 * bucket).ceil().max(1.0);
        let virt_h = (eff_h as f32 * bucket).ceil().max(1.0);
        let (img_x, img_y, disp_w, disp_h) =
            self.image_rect_logical(viewport_logical, scale_factor, native_size);
        let lx = img_x + (coord.col as f32 * tile_size as f32 / virt_w) * disp_w;
        let ly = img_y + (coord.row as f32 * tile_size as f32 / virt_h) * disp_h;
        let lw = (tile_w as f32 / virt_w) * disp_w;
        let lh = (tile_h as f32 / virt_h) * disp_h;
        (lx, ly, lw, lh)
    }

    /// Maps a viewport-local logical cursor position to an integer pixel coordinate in
    /// post-transform image space, returning `None` when outside the image bounds.
    /// Maps a viewport-local logical cursor position to clamped floating-point image pixel coordinates.
    pub fn cursor_to_image_pixel_unclamped(
        &self,
        cursor_logical: (f32, f32),
        viewport_logical: (f32, f32),
        scale_factor: f32,
        native_size: (u32, u32),
    ) -> (f32, f32) {
        let (eff_w, eff_h) = self.effective_image_size(native_size);
        let (ix, iy, dw, dh) = self.image_rect_logical(viewport_logical, scale_factor, native_size);
        if dw <= 0.0 || dh <= 0.0 {
            return (0.0, 0.0);
        }
        let u = ((cursor_logical.0 - ix) / dw).clamp(0.0, 1.0);
        let v = ((cursor_logical.1 - iy) / dh).clamp(0.0, 1.0);
        (u * eff_w as f32, v * eff_h as f32)
    }

    pub fn cursor_to_image_pixel(
        &self,
        cursor_logical: (f32, f32),
        viewport_logical: (f32, f32),
        scale_factor: f32,
        native_size: (u32, u32),
    ) -> Option<(u32, u32)> {
        let (eff_w, eff_h) = self.effective_image_size(native_size);
        if eff_w == 0 || eff_h == 0 {
            return None;
        }
        let (ix, iy, dw, dh) = self.image_rect_logical(viewport_logical, scale_factor, native_size);
        if dw <= 0.0 || dh <= 0.0 {
            return None;
        }
        let u = (cursor_logical.0 - ix) / dw;
        let v = (cursor_logical.1 - iy) / dh;
        if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
            return None;
        }
        let px = (u * eff_w as f32).floor().clamp(0.0, (eff_w - 1) as f32) as u32;
        let py = (v * eff_h as f32).floor().clamp(0.0, (eff_h - 1) as f32) as u32;
        Some((px, py))
    }

    /// Maps a `CropRect` in post-transform image pixels to viewport-local logical `(x, y, w, h)`.
    pub fn image_rect_to_viewport_logical(
        &self,
        rect: CropRect,
        viewport_logical: (f32, f32),
        scale_factor: f32,
        native_size: (u32, u32),
    ) -> (f32, f32, f32, f32) {
        let (eff_w, eff_h) = self.effective_image_size(native_size);
        if eff_w == 0 || eff_h == 0 {
            return (0.0, 0.0, 0.0, 0.0);
        }
        let (ix, iy, dw, dh) = self.image_rect_logical(viewport_logical, scale_factor, native_size);
        let sx = dw / eff_w as f32;
        let sy = dh / eff_h as f32;
        (
            ix + rect.x as f32 * sx,
            iy + rect.y as f32 * sy,
            rect.width as f32 * sx,
            rect.height as f32 * sy,
        )
    }

    /// Clamps a crop rectangle inside `bounds`, optionally enforcing an aspect ratio `(rw, rh)`.
    pub fn clamp_crop_rect(
        rect: CropRect,
        bounds: (u32, u32),
        aspect: Option<(u32, u32)>,
    ) -> CropRect {
        let (bw, bh) = (bounds.0.max(1), bounds.1.max(1));
        let mut w = rect.width.clamp(1, bw);
        let mut h = rect.height.clamp(1, bh);

        if let Some((rw, rh)) = aspect
            && rw > 0
            && rh > 0
        {
            let target_ratio = rw as f32 / rh as f32;
            let cur_ratio = w as f32 / h as f32;
            if cur_ratio > target_ratio {
                w = ((h as f32 * target_ratio).round() as u32).clamp(1, bw);
            } else {
                h = ((w as f32 / target_ratio).round() as u32).clamp(1, bh);
            }
        }

        let x = rect.x.min(bw.saturating_sub(w));
        let y = rect.y.min(bh.saturating_sub(h));
        CropRect {
            x,
            y,
            width: w,
            height: h,
        }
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

    #[test]
    fn tier2_tiling_thresholds_and_vector_buckets() {
        assert!(!ViewportCamera::needs_tier2_tiling((1920, 1080), false, 1.0));
        assert!(ViewportCamera::needs_tier2_tiling((6000, 4000), false, 1.0));
        assert!(!ViewportCamera::needs_tier2_tiling((6000, 4000), false, 0.5));
        assert!(ViewportCamera::needs_tier2_tiling((5000, 100), false, 1.0));
        assert!(ViewportCamera::needs_tier2_tiling((128, 128), true, 1.5));
        assert!(!ViewportCamera::needs_tier2_tiling((128, 128), true, 1.0));

        assert_eq!(ViewportCamera::vector_zoom_bucket_hundredths(1.0), 100);
        assert_eq!(ViewportCamera::vector_zoom_bucket_hundredths(1.2), 150);
        assert_eq!(ViewportCamera::vector_zoom_bucket_hundredths(2.1), 300);
        assert_eq!(ViewportCamera::vector_zoom_bucket_hundredths(30.0), 1600);
    }

    #[test]
    fn visible_tiles_overscan_and_alignment() {
        let mut cam = ViewportCamera::default();
        let vp = (1024.0, 768.0);
        let native = (4096, 4096);
        cam.set_zoom_100((512.0, 384.0), vp, 1.0, native);

        let tiles = cam.visible_tile_coords(vp, 1.0, native, 512, 100, 1);
        assert!(!tiles.is_empty());
        // Center tile should be closer to the center than the last tile.
        let (fx, fy, fw, fh) = cam.tile_rect_logical(tiles[0], 512, 512, 512, vp, 1.0, native);
        assert!((fw - 512.0).abs() < 0.01 && (fh - 512.0).abs() < 0.01);
        let (ix, iy, _, _) = cam.image_rect_logical(vp, 1.0, native);
        assert!(fx >= ix - 0.01 && fy >= iy - 0.01);

        // With 1-tile overscan we should include surrounding tiles clamped to 0..8
        assert!(tiles.iter().all(|t| t.col < 8 && t.row < 8));
        assert!(tiles.iter().any(|t| t.col == 2 && t.row == 2));
    }

    #[test]
    fn cursor_to_pixel_handles_fit_zoom_rotate_and_outside() {
        let mut cam = ViewportCamera::default();
        let vp = (1000.0, 800.0);
        let native = (2000, 1000);
        // At fit: disp_w=1000, disp_h=500, x=0, y=150
        assert_eq!(cam.cursor_to_image_pixel((500.0, 400.0), vp, 1.0, native), Some((1000, 500)));
        assert_eq!(cam.cursor_to_image_pixel((500.0, 50.0), vp, 1.0, native), None);

        cam.transform.rotate_cw();
        let p = cam.cursor_to_image_pixel((500.0, 400.0), vp, 1.0, native);
        assert_eq!(p, Some((500, 1000)));
    }

    #[test]
    fn crop_rect_projection_and_clamping() {
        let cam = ViewportCamera::default();
        let rect = CropRect {
            x: 100,
            y: 200,
            width: 800,
            height: 400,
        };
        let (lx, ly, lw, lh) =
            cam.image_rect_to_viewport_logical(rect, (1000.0, 500.0), 1.0, (1000, 500));
        assert!((lx - 100.0).abs() < 0.01 && (ly - 200.0).abs() < 0.01);
        assert!((lw - 800.0).abs() < 0.01 && (lh - 400.0).abs() < 0.01);

        let clamped = ViewportCamera::clamp_crop_rect(
            CropRect {
                x: 900,
                y: 900,
                width: 800,
                height: 600,
            },
            (1000, 800),
            Some((1, 1)),
        );
        assert_eq!(clamped.width, clamped.height);
        assert!(clamped.x + clamped.width <= 1000);
        assert!(clamped.y + clamped.height <= 800);
    }
}
