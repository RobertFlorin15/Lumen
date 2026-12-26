use std::sync::Arc;

use gpui::{Bounds, Corners, Pixels, RenderImage, Window, fill, point, px, size};

use crate::theme::LumenTheme;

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

    // Fill base with color A, then paint alternating B tiles so quad count stays halved.
    window.paint_quad(fill(image_bounds, theme.checker_a));

    let cols = (w / cell).ceil() as usize;
    let rows = (h / cell).ceil() as usize;
    // Cap quad count on extreme zooms to guarantee 120 Hz frame pacing.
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

/// Paints the active Tier-1 image inside `viewport_bounds` at `image_bounds`.
pub fn paint_active_image(
    window: &mut Window,
    viewport_bounds: Bounds<Pixels>,
    image_rect_local: (f32, f32, f32, f32),
    image: Arc<RenderImage>,
    has_alpha: bool,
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
    let _ = window.paint_image(
        viewport_bounds,
        image_bounds,
        Corners::default(),
        image,
        0,
        false,
    );
}
