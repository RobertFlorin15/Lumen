use std::sync::Arc;

use gpui::{Bounds, Corners, Pixels, RenderImage, Window, fill, point, px, rgba, size};
use lumen_core::{AnnotationItem, AnnotationTool, PIXEL_GRID_MIN_ZOOM, PixelSamplePatch};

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

/// Draw descriptor for one side of Compare Mode.
#[derive(Clone)]
pub struct CompareDraw {
    pub image: Arc<RenderImage>,
    pub rect_local: (f32, f32, f32, f32),
    pub has_alpha: bool,
}

/// Paints Compare Mode side-by-side in left/right halves separated by a crisp 2px border.
pub fn paint_compare_side_by_side(
    window: &mut Window,
    viewport_bounds: Bounds<Pixels>,
    draw_a: Option<CompareDraw>,
    draw_b: Option<CompareDraw>,
    theme: &LumenTheme,
) {
    let half_w = viewport_bounds.size.width.as_f32() * 0.5;
    let h = viewport_bounds.size.height.as_f32();
    let ox = viewport_bounds.origin.x.as_f32();
    let oy = viewport_bounds.origin.y.as_f32();

    let left_clip = Bounds::new(point(px(ox), px(oy)), size(px(half_w), px(h)));
    let right_clip = Bounds::new(point(px(ox + half_w), px(oy)), size(px(half_w), px(h)));

    if let Some(a) = draw_a {
        let img_bounds = Bounds::new(
            point(px(ox + a.rect_local.0), px(oy + a.rect_local.1)),
            size(px(a.rect_local.2), px(a.rect_local.3)),
        );
        let vis = left_clip.intersect(&img_bounds);
        if vis.size.width > Pixels::ZERO && vis.size.height > Pixels::ZERO {
            if a.has_alpha {
                paint_alpha_checkerboard(window, vis, theme);
            }
            let _ = window.paint_image(left_clip, img_bounds, Corners::default(), a.image, 0, false);
        }
    }
    if let Some(b) = draw_b {
        let img_bounds = Bounds::new(
            point(px(ox + half_w + b.rect_local.0), px(oy + b.rect_local.1)),
            size(px(b.rect_local.2), px(b.rect_local.3)),
        );
        let vis = right_clip.intersect(&img_bounds);
        if vis.size.width > Pixels::ZERO && vis.size.height > Pixels::ZERO {
            if b.has_alpha {
                paint_alpha_checkerboard(window, vis, theme);
            }
            let _ = window.paint_image(right_clip, img_bounds, Corners::default(), b.image, 0, false);
        }
    }

    // Center divider.
    window.paint_quad(fill(
        Bounds::new(point(px(ox + half_w - 1.0), px(oy)), size(px(2.0), px(h))),
        theme.border,
    ));
}

/// Paints Compare Mode as an A|B split slider clipped directly on GPU without CPU masking.
pub fn paint_compare_split_slider(
    window: &mut Window,
    viewport_bounds: Bounds<Pixels>,
    draw_a: Option<CompareDraw>,
    draw_b: Option<CompareDraw>,
    split_fraction: f32,
    theme: &LumenTheme,
) {
    let vw = viewport_bounds.size.width.as_f32();
    let vh = viewport_bounds.size.height.as_f32();
    let ox = viewport_bounds.origin.x.as_f32();
    let oy = viewport_bounds.origin.y.as_f32();
    let split_x = (vw * split_fraction.clamp(0.05, 0.95)).round();

    let left_clip = Bounds::new(point(px(ox), px(oy)), size(px(split_x), px(vh)));
    let right_clip = Bounds::new(
        point(px(ox + split_x), px(oy)),
        size(px((vw - split_x).max(0.0)), px(vh)),
    );

    if let Some(a) = draw_a {
        let img_bounds = Bounds::new(
            point(px(ox + a.rect_local.0), px(oy + a.rect_local.1)),
            size(px(a.rect_local.2), px(a.rect_local.3)),
        );
        let vis = left_clip.intersect(&img_bounds);
        if vis.size.width > Pixels::ZERO && vis.size.height > Pixels::ZERO {
            if a.has_alpha {
                paint_alpha_checkerboard(window, vis, theme);
            }
            let _ = window.paint_image(left_clip, img_bounds, Corners::default(), a.image, 0, false);
        }
    }
    if let Some(b) = draw_b {
        let img_bounds = Bounds::new(
            point(px(ox + b.rect_local.0), px(oy + b.rect_local.1)),
            size(px(b.rect_local.2), px(b.rect_local.3)),
        );
        let vis = right_clip.intersect(&img_bounds);
        if vis.size.width > Pixels::ZERO && vis.size.height > Pixels::ZERO {
            if b.has_alpha {
                paint_alpha_checkerboard(window, vis, theme);
            }
            let _ = window.paint_image(right_clip, img_bounds, Corners::default(), b.image, 0, false);
        }
    }

    // Accent split divider + circular grab knob.
    let line_x = ox + split_x - 1.0;
    window.paint_quad(fill(
        Bounds::new(point(px(line_x), px(oy)), size(px(2.0), px(vh))),
        theme.accent,
    ));
    let knob = 26.0_f32;
    let knob_bounds = Bounds::new(
        point(px(ox + split_x - knob * 0.5), px(oy + vh * 0.5 - knob * 0.5)),
        size(px(knob), px(knob)),
    );
    window.paint_quad(gpui::quad(
        knob_bounds,
        Corners::all(px(knob * 0.5)),
        theme.accent,
        gpui::Edges::all(px(2.0)),
        theme.surface_solid,
        gpui::BorderStyle::Solid,
    ));
}

/// Paints the dimmed crop mask, rule-of-thirds guides, accent border, and 8 drag handles.
pub fn paint_crop_overlay(
    window: &mut Window,
    viewport_bounds: Bounds<Pixels>,
    crop_rect_local: (f32, f32, f32, f32),
    theme: &LumenTheme,
) {
    let ox = viewport_bounds.origin.x.as_f32();
    let oy = viewport_bounds.origin.y.as_f32();
    let vw = viewport_bounds.size.width.as_f32();
    let vh = viewport_bounds.size.height.as_f32();
    let (rx, ry, rw, rh) = crop_rect_local;
    let cx = ox + rx;
    let cy = oy + ry;

    let mask = rgba(0x0000008A);
    // Top, bottom, left, right dimmed regions.
    if ry > 0.0 {
        window.paint_quad(fill(
            Bounds::new(point(px(ox), px(oy)), size(px(vw), px(ry))),
            mask,
        ));
    }
    let bot_y = cy + rh;
    let bot_h = (oy + vh - bot_y).max(0.0);
    if bot_h > 0.0 {
        window.paint_quad(fill(
            Bounds::new(point(px(ox), px(bot_y)), size(px(vw), px(bot_h))),
            mask,
        ));
    }
    if rx > 0.0 {
        window.paint_quad(fill(
            Bounds::new(point(px(ox), px(cy)), size(px(rx), px(rh))),
            mask,
        ));
    }
    let right_x = cx + rw;
    let right_w = (ox + vw - right_x).max(0.0);
    if right_w > 0.0 {
        window.paint_quad(fill(
            Bounds::new(point(px(right_x), px(cy)), size(px(right_w), px(rh))),
            mask,
        ));
    }

    // Rule of thirds lines.
    let guide = rgba(0xFFFFFF45);
    for t in [1.0_f32 / 3.0, 2.0 / 3.0] {
        window.paint_quad(fill(
            Bounds::new(point(px(cx + rw * t), px(cy)), size(px(1.0), px(rh))),
            guide,
        ));
        window.paint_quad(fill(
            Bounds::new(point(px(cx), px(cy + rh * t)), size(px(rw), px(1.0))),
            guide,
        ));
    }

    // Outer 2px accent border.
    let border_b = Bounds::new(point(px(cx), px(cy)), size(px(rw), px(rh)));
    window.paint_quad(gpui::outline(border_b, theme.accent, gpui::BorderStyle::Solid));
    let inner_b = Bounds::new(
        point(px(cx + 1.0), px(cy + 1.0)),
        size(px((rw - 2.0).max(0.0)), px((rh - 2.0).max(0.0))),
    );
    window.paint_quad(gpui::outline(inner_b, theme.accent, gpui::BorderStyle::Solid));

    // 8 corner and edge handles.
    let hs = 8.0_f32;
    let hh = hs * 0.5;
    let pts = [
        (cx, cy),
        (cx + rw * 0.5, cy),
        (cx + rw, cy),
        (cx, cy + rh * 0.5),
        (cx + rw, cy + rh * 0.5),
        (cx, cy + rh),
        (cx + rw * 0.5, cy + rh),
        (cx + rw, cy + rh),
    ];
    for (hx, hy) in pts {
        window.paint_quad(gpui::quad(
            Bounds::new(point(px(hx - hh), px(hy - hh)), size(px(hs), px(hs))),
            Corners::all(px(2.0)),
            theme.accent_text,
            gpui::Edges::all(px(1.5)),
            theme.accent,
            gpui::BorderStyle::Solid,
        ));
    }
}

/// Paints the magnified 11×11 Color Picker loupe grid with center pixel crosshair highlight.
pub fn paint_loupe_grid(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    patch: &PixelSamplePatch,
    theme: &LumenTheme,
) {
    let side = patch.side.max(1) as usize;
    let ox = bounds.origin.x.as_f32();
    let oy = bounds.origin.y.as_f32();
    let cell_w = bounds.size.width.as_f32() / side as f32;
    let cell_h = bounds.size.height.as_f32() / side as f32;
    let center = side / 2;

    for r in 0..side {
        for c in 0..side {
            let idx = r * side + c;
            let [cr, cg, cb, ca] = patch.pixels.get(idx).copied().unwrap_or([0, 0, 0, 0]);
            let cell_bounds = Bounds::new(
                point(px(ox + c as f32 * cell_w), px(oy + r as f32 * cell_h)),
                size(px(cell_w), px(cell_h)),
            );
            if ca < 255 {
                let bg = if (r + c) & 1 == 0 {
                    theme.checker_a
                } else {
                    theme.checker_b
                };
                window.paint_quad(fill(cell_bounds, bg));
            }
            if ca > 0 {
                let hex = ((cr as u32) << 24)
                    | ((cg as u32) << 16)
                    | ((cb as u32) << 8)
                    | (ca as u32);
                window.paint_quad(fill(cell_bounds, rgba(hex)));
            }
        }
    }

    // Center pixel crosshair frame.
    let target = Bounds::new(
        point(px(ox + center as f32 * cell_w), px(oy + center as f32 * cell_h)),
        size(px(cell_w), px(cell_h)),
    );
    window.paint_quad(gpui::outline(target, theme.accent, gpui::BorderStyle::Solid));
}

/// Paints live GPU-quad previews of non-destructive Screenshot Markup annotations.
/// `Text` badges are rendered as crisp GPUI `div` overlays on top of the canvas.
pub fn paint_annotations(
    window: &mut Window,
    viewport_bounds: Bounds<Pixels>,
    image_rect_local: (f32, f32, f32, f32),
    effective_size: (u32, u32),
    items: &[AnnotationItem],
    draft: Option<&AnnotationItem>,
) {
    let (ew, eh) = (effective_size.0.max(1) as f32, effective_size.1.max(1) as f32);
    let sx = image_rect_local.2 / ew;
    let sy = image_rect_local.3 / eh;
    let ox = viewport_bounds.origin.x.as_f32() + image_rect_local.0;
    let oy = viewport_bounds.origin.y.as_f32() + image_rect_local.1;

    let to_screen = |ix: f32, iy: f32| (ox + ix * sx, oy + iy * sy);

    let paint_one = |window: &mut Window, item: &AnnotationItem| {
        let (x0, y0) = to_screen(item.x0, item.y0);
        let (x1, y1) = to_screen(item.x1, item.y1);
        let col = rgba(item.color.hex_u32());
        let stroke = (item.stroke_px * sx.max(0.5)).clamp(1.5, 16.0);

        match item.tool {
            AnnotationTool::Blur => {
                let lx = x0.min(x1);
                let ty = y0.min(y1);
                let w = (x1 - x0).abs().max(2.0);
                let h = (y1 - y0).abs().max(2.0);
                let b = Bounds::new(point(px(lx), px(ty)), size(px(w), px(h)));
                let cell = 10.0_f32;
                let cols = (w / cell).ceil().min(48.0) as usize;
                let rows = (h / cell).ceil().min(48.0) as usize;
                let cw = w / cols.max(1) as f32;
                let ch = h / rows.max(1) as f32;
                for r in 0..rows {
                    for c in 0..cols {
                        let tone = if (r + c) & 1 == 0 {
                            rgba(0x1E293BD8)
                        } else {
                            rgba(0x334155D8)
                        };
                        window.paint_quad(fill(
                            Bounds::new(
                                point(px(lx + c as f32 * cw), px(ty + r as f32 * ch)),
                                size(px(cw + 0.5), px(ch + 0.5)),
                            ),
                            tone,
                        ));
                    }
                }
                window.paint_quad(gpui::outline(b, rgba(0x94A3B8CC), gpui::BorderStyle::Dashed));
            }
            AnnotationTool::Highlight => {
                let lx = x0.min(x1);
                let ty = y0.min(y1);
                let w = (x1 - x0).abs().max(2.0);
                let h = (y1 - y0).abs().max(2.0);
                let hi = rgba((item.color.hex_u32() & 0xFFFFFF00) | 0x5C);
                window.paint_quad(fill(
                    Bounds::new(point(px(lx), px(ty)), size(px(w), px(h))),
                    hi,
                ));
            }
            AnnotationTool::Rect => {
                let lx = x0.min(x1);
                let ty = y0.min(y1);
                let w = (x1 - x0).abs().max(2.0);
                let h = (y1 - y0).abs().max(2.0);
                let t = stroke.min(w * 0.5).min(h * 0.5);
                window.paint_quad(fill(Bounds::new(point(px(lx), px(ty)), size(px(w), px(t))), col));
                window.paint_quad(fill(
                    Bounds::new(point(px(lx), px(ty + h - t)), size(px(w), px(t))),
                    col,
                ));
                window.paint_quad(fill(Bounds::new(point(px(lx), px(ty)), size(px(t), px(h))), col));
                window.paint_quad(fill(
                    Bounds::new(point(px(lx + w - t), px(ty)), size(px(t), px(h))),
                    col,
                ));
            }
            AnnotationTool::Line | AnnotationTool::Arrow => {
                let dx = x1 - x0;
                let dy = y1 - y0;
                let len = (dx * dx + dy * dy).sqrt();
                let steps = ((len / (stroke * 0.45).max(1.5)).ceil() as usize).clamp(1, 220);
                let dot = stroke.max(2.0);
                for i in 0..=steps {
                    let frac = i as f32 / steps as f32;
                    let cx = x0 + dx * frac - dot * 0.5;
                    let cy = y0 + dy * frac - dot * 0.5;
                    window.paint_quad(fill(
                        Bounds::new(point(px(cx), px(cy)), size(px(dot), px(dot))),
                        col,
                    ));
                }
                if item.tool == AnnotationTool::Arrow && len >= 6.0 {
                    let ux = dx / len;
                    let uy = dy / len;
                    let px_n = -uy;
                    let py_n = ux;
                    let hlen = (stroke * 4.0).clamp(12.0, 32.0).min(len * 0.65);
                    let hw = hlen * 0.48;
                    for tip_side in [1.0_f32, -1.0] {
                        let ex = x1 - ux * hlen + px_n * hw * tip_side;
                        let ey = y1 - uy * hlen + py_n * hw * tip_side;
                        let wsteps = 12usize;
                        for i in 0..=wsteps {
                            let f = i as f32 / wsteps as f32;
                            let cx = x1 + (ex - x1) * f - dot * 0.5;
                            let cy = y1 + (ey - y1) * f - dot * 0.5;
                            window.paint_quad(fill(
                                Bounds::new(point(px(cx), px(cy)), size(px(dot), px(dot))),
                                col,
                            ));
                        }
                    }
                }
            }
            AnnotationTool::Text => {}
        }
    };

    for item in items {
        paint_one(window, item);
    }
    if let Some(d) = draft {
        paint_one(window, d);
    }
}
