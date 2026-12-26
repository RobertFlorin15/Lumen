use std::sync::Arc;

use gpui::{Bounds, Corners, Pixels, RenderImage, Window, fill, point, px, rgba, size};
use lumen_core::PIXEL_GRID_MIN_ZOOM;

use crate::theme::LumenTheme;

/// A single visible Tier-2 tile positioned in viewport-local logical coordinates.
#[derive(Clone)]
pub struct PaintTile {
    pub image: Arc<RenderImage>,
    pub rect_local: (f32, f32, f32, f32),
}

/// Paints the subtle transparency checkerboard behind images that carry an alpha channel.
pub fn paint_alpha_checkerboard(
    window: &mut Window,
    image_bounds: Bounds<Pixels>,
    theme: &LumenTheme,
) {
    let cell = 12.0_f32;
    let x0 = image_bounds.origin.x.as_f32();
    let y0 = image_bounds.origin.y.as_f32();
    let w = image_bounds.size.width.as_f32();
    let h = image_bounds.size.height.as_f32();
    if w <= 1.0 || h <= 1.0 {
        return;
    }

    window.paint_quad(fill(image_bounds, theme.checker_a));

    let cols = (w / cell).ceil() as usize;
    let rows = (h / cell).ceil() as usize;
    let step_cell = if cols.saturating_mul(rows) > 3600 {
        ((w * h) / 3600.0).sqrt().max(cell)
    } else {
        cell
    };

    let cols = (w / step_cell).ceil() as usize;
    let rows = (h / step_cell).ceil() as usize;
    for r in 0..rows {
        let py = y0 + r as f32 * step_cell;
        let ch = (y0 + h - py).min(step_cell);
        for c in ((r & 1)..cols).step_by(2) {
            let px_x = x0 + c as f32 * step_cell;
            let cw = (x0 + w - px_x).min(step_cell);
            let tile = Bounds::new(point(px(px_x), px(py)), size(px(cw), px(ch)));
            window.paint_quad(fill(tile, theme.checker_b));
        }
    }
}

/// Draws a crisp 1-device-pixel grid aligned to source image pixels at zoom >= 400%.
fn paint_pixel_grid(
    window: &mut Window,
    viewport_bounds: Bounds<Pixels>,
    image_bounds: Bounds<Pixels>,
    resolved_zoom: f32,
    scale_factor: f32,
    theme: &LumenTheme,
) {
    let step_logical = resolved_zoom / scale_factor.max(0.5);
    if step_logical < 3.0 {
        return;
    }
    let visible = viewport_bounds.intersect(&image_bounds);
    if visible.size.width <= Pixels::ZERO || visible.size.height <= Pixels::ZERO {
        return;
    }

    let line_w = 1.0 / scale_factor.max(0.5);
    let line_color = if theme.kind.is_dark() {
        rgba(0xFFFFFF24)
    } else {
        rgba(0x00000020)
    };

    let img_x0 = image_bounds.origin.x.as_f32();
    let img_y0 = image_bounds.origin.y.as_f32();
    let vis_l = visible.origin.x.as_f32();
    let vis_t = visible.origin.y.as_f32();
    let vis_r = vis_l + visible.size.width.as_f32();
    let vis_b = vis_t + visible.size.height.as_f32();

    let first_col = ((vis_l - img_x0) / step_logical).ceil().max(0.0) as usize;
    let last_col = ((vis_r - img_x0) / step_logical).floor().max(0.0) as usize;
    // Cap lines per axis so extreme edge cases stay comfortably under 8.3 ms/frame.
    let col_step = if last_col.saturating_sub(first_col) > 400 {
        (last_col - first_col) / 400
    } else {
        1
    };
    let mut c = first_col;
    while c <= last_col {
        let x = img_x0 + c as f32 * step_logical;
        if x >= vis_l && x <= vis_r {
            let line = Bounds::new(
                point(px(x), px(vis_t)),
                size(px(line_w), px(vis_b - vis_t)),
            );
            window.paint_quad(fill(line, line_color));
        }
        c += col_step;
    }

    let first_row = ((vis_t - img_y0) / step_logical).ceil().max(0.0) as usize;
    let last_row = ((vis_b - img_y0) / step_logical).floor().max(0.0) as usize;
    let row_step = if last_row.saturating_sub(first_row) > 400 {
        (last_row - first_row) / 400
    } else {
        1
    };
    let mut r = first_row;
    while r <= last_row {
        let y = img_y0 + r as f32 * step_logical;
        if y >= vis_t && y <= vis_b {
            let line = Bounds::new(
                point(px(vis_l), px(y)),
                size(px(vis_r - vis_l), px(line_w)),
            );
            window.paint_quad(fill(line, line_color));
        }
        r += row_step;
    }
}

/// Paints the active Tier-1 base frame, any resident Tier-2 tiles seamlessly on top,
/// and the optional pixel grid overlay above 400% zoom.
#[allow(clippy::too_many_arguments)]
pub fn paint_active_image(
    window: &mut Window,
    viewport_bounds: Bounds<Pixels>,
    image_rect_local: (f32, f32, f32, f32),
    image: Arc<RenderImage>,
    frame_index: usize,
    has_alpha: bool,
    tiles: &[PaintTile],
    resolved_zoom: f32,
    scale_factor: f32,
    is_vector: bool,
    show_pixel_grid: bool,
    theme: &LumenTheme,
) {
    let image_bounds = Bounds::new(
        point(
            viewport_bounds.origin.x + px(image_rect_local.0),
            viewport_bounds.origin.y + px(image_rect_local.1),
        ),
        size(px(image_rect_local.2), px(image_rect_local.3)),
    );
    let visible = viewport_bounds.intersect(&image_bounds);
    if visible.size.width <= Pixels::ZERO || visible.size.height <= Pixels::ZERO {
        return;
    }
    if has_alpha {
        paint_alpha_checkerboard(window, visible, theme);
    }

    let safe_frame = frame_index.min(image.frame_count().saturating_sub(1));
    let _ = window.paint_image(
        viewport_bounds,
        image_bounds,
        Corners::default(),
        image,
        safe_frame,
        false,
    );

    for tile in tiles {
        let tile_bounds = Bounds::new(
            point(
                viewport_bounds.origin.x + px(tile.rect_local.0),
                viewport_bounds.origin.y + px(tile.rect_local.1),
            ),
            size(px(tile.rect_local.2), px(tile.rect_local.3)),
        );
        let tile_vis = viewport_bounds.intersect(&tile_bounds);
        if tile_vis.size.width > Pixels::ZERO && tile_vis.size.height > Pixels::ZERO {
            let _ = window.paint_image(
                viewport_bounds,
                tile_bounds,
                Corners::default(),
                tile.image.clone(),
                0,
                false,
            );
        }
    }

    if show_pixel_grid && !is_vector && resolved_zoom >= PIXEL_GRID_MIN_ZOOM {
        paint_pixel_grid(
            window,
            viewport_bounds,
            image_bounds,
            resolved_zoom,
            scale_factor,
            theme,
        );
    }
}
