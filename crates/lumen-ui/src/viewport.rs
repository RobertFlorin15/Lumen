use std::sync::Arc;

use gpui::{Bounds, Corners, Hsla, Pixels, RenderImage, Window, fill, point, px, rgba, size};
use lumen_core::{
    AnnotationItem, AnnotationTool, DecodedFrame, PIXEL_GRID_MIN_ZOOM, PixelFormat,
    PixelSamplePatch, blur_4ch_region, blur_radius_for_image,
};

use crate::atlas::into_render_image;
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

/// Cached blurred GPU patch for a single live `AnnotationTool::Blur` region.
#[derive(Clone)]
pub struct BlurPatch {
    pub image: Arc<RenderImage>,
    /// Clamped rectangle in image pixel coordinates `(min_x, min_y, max_x, max_y)` matching `image`.
    pub clamped_img_rect: (f32, f32, f32, f32),
}

/// Extracts, downscales (max 160 px long edge), blurs (3-pass separable box blur), and wraps a
/// BGRA8 region from the resident Tier-1 frame into a GPUI `RenderImage` patch.
pub fn build_blur_patch(
    frame_bgra: &[u8],
    frame_w: u32,
    frame_h: u32,
    effective_size: (u32, u32),
    item: &AnnotationItem,
) -> Option<BlurPatch> {
    if frame_w == 0 || frame_h == 0 {
        return None;
    }
    let expected = (frame_w as usize)
        .checked_mul(frame_h as usize)?
        .checked_mul(4)?;
    if frame_bgra.len() < expected {
        return None;
    }

    let ew = effective_size.0.max(1) as f32;
    let eh = effective_size.1.max(1) as f32;
    let cx0 = item.x0.min(item.x1).clamp(0.0, ew);
    let cy0 = item.y0.min(item.y1).clamp(0.0, eh);
    let cx1 = item.x0.max(item.x1).clamp(0.0, ew);
    let cy1 = item.y0.max(item.y1).clamp(0.0, eh);
    if cx1 - cx0 < 1.0 || cy1 - cy0 < 1.0 {
        return None;
    }

    let sx0 = ((cx0 / ew) * frame_w as f32).floor().clamp(0.0, (frame_w - 1) as f32) as usize;
    let sy0 = ((cy0 / eh) * frame_h as f32).floor().clamp(0.0, (frame_h - 1) as f32) as usize;
    let sx1 = ((cx1 / ew) * frame_w as f32)
        .ceil()
        .clamp((sx0 + 1) as f32, frame_w as f32) as usize;
    let sy1 = ((cy1 / eh) * frame_h as f32)
        .ceil()
        .clamp((sy0 + 1) as f32, frame_h as f32) as usize;
    let roi_w = sx1.saturating_sub(sx0);
    let roi_h = sy1.saturating_sub(sy0);
    if roi_w == 0 || roi_h == 0 {
        return None;
    }

    const MAX_PATCH_EDGE: usize = 160;
    let (pw, ph) = if roi_w > MAX_PATCH_EDGE || roi_h > MAX_PATCH_EDGE {
        let scale = (MAX_PATCH_EDGE as f32 / roi_w.max(roi_h) as f32).min(1.0);
        (
            ((roi_w as f32 * scale).round() as usize).max(1),
            ((roi_h as f32 * scale).round() as usize).max(1),
        )
    } else {
        (roi_w, roi_h)
    };

    let fw_usize = frame_w as usize;
    let mut buf = vec![0u8; pw * ph * 4];
    if pw == roi_w && ph == roi_h {
        let row_bytes = roi_w * 4;
        for y in 0..roi_h {
            let src_off = ((sy0 + y) * fw_usize + sx0) * 4;
            let dst_off = y * row_bytes;
            buf[dst_off..dst_off + row_bytes]
                .copy_from_slice(&frame_bgra[src_off..src_off + row_bytes]);
        }
    } else {
        for py in 0..ph {
            let y0 = sy0 + py * roi_h / ph;
            let y1 = (sy0 + (py + 1) * roi_h / ph).max(y0 + 1).min(sy1);
            for px_x in 0..pw {
                let x0 = sx0 + px_x * roi_w / pw;
                let x1 = (sx0 + (px_x + 1) * roi_w / pw).max(x0 + 1).min(sx1);
                let mut sum = [0u64; 4];
                let mut count = 0u64;
                for y in y0..y1 {
                    let row = y * fw_usize * 4;
                    for x in x0..x1 {
                        let i = row + x * 4;
                        sum[0] += frame_bgra[i] as u64;
                        sum[1] += frame_bgra[i + 1] as u64;
                        sum[2] += frame_bgra[i + 2] as u64;
                        sum[3] += frame_bgra[i + 3] as u64;
                        count += 1;
                    }
                }
                let di = (py * pw + px_x) * 4;
                if let (Some(b0), Some(b1), Some(b2), Some(b3)) = (
                    sum[0].checked_div(count),
                    sum[1].checked_div(count),
                    sum[2].checked_div(count),
                    sum[3].checked_div(count),
                ) {
                    buf[di] = b0 as u8;
                    buf[di + 1] = b1 as u8;
                    buf[di + 2] = b2 as u8;
                    buf[di + 3] = b3 as u8;
                }
            }
        }
    }

    let radius_img = blur_radius_for_image(item.stroke_px, effective_size.0, effective_size.1);
    let r_patch = ((radius_img * (pw as f32 / (cx1 - cx0).max(1.0))).round() as u32).clamp(2, 48);
    blur_4ch_region(&mut buf, pw as u32, ph as u32, 0, 0, pw as u32, ph as u32, r_patch);

    let image = into_render_image(DecodedFrame {
        width: pw as u32,
        height: ph as u32,
        format: PixelFormat::Bgra8,
        pixels: Arc::new(buf),
        delay: None,
    })?;

    Some(BlurPatch {
        image,
        clamped_img_rect: (cx0, cy0, cx1, cy1),
    })
}

/// Paints live GPU previews of non-destructive Screenshot Markup annotations, real blurred
/// region patches, and crisp selection/resize handles when Markup mode is active.
/// `Text` badges are rendered as crisp GPUI `div` overlays on top of the canvas.
#[allow(clippy::too_many_arguments)]
pub fn paint_annotations(
    window: &mut Window,
    viewport_bounds: Bounds<Pixels>,
    image_rect_local: (f32, f32, f32, f32),
    effective_size: (u32, u32),
    items: &[AnnotationItem],
    blur_patches: &[Option<BlurPatch>],
    draft: Option<&AnnotationItem>,
    draft_blur: Option<&BlurPatch>,
    annotate_active: bool,
    selected_index: Option<usize>,
    accent: Hsla,
) {
    let (ew, eh) = (effective_size.0.max(1) as f32, effective_size.1.max(1) as f32);
    let sx = image_rect_local.2 / ew;
    let sy = image_rect_local.3 / eh;
    let ox = viewport_bounds.origin.x.as_f32() + image_rect_local.0;
    let oy = viewport_bounds.origin.y.as_f32() + image_rect_local.1;
    let image_bounds = Bounds::new(
        point(px(ox), px(oy)),
        size(px(image_rect_local.2), px(image_rect_local.3)),
    );
    let image_clip = viewport_bounds.intersect(&image_bounds);

    let to_screen = |ix: f32, iy: f32| (ox + ix * sx, oy + iy * sy);

    let paint_handle = |window: &mut Window, hx: f32, hy: f32| {
        let hs = 9.0_f32;
        let hh = hs * 0.5;
        window.paint_quad(gpui::quad(
            Bounds::new(point(px(hx - hh), px(hy - hh)), size(px(hs), px(hs))),
            Corners::all(px(2.0)),
            rgba(0xFFFFFFF2),
            gpui::Edges::all(px(1.5)),
            accent,
            gpui::BorderStyle::Solid,
        ));
    };

    let paint_one =
        |window: &mut Window, item: &AnnotationItem, blur_patch: Option<&BlurPatch>, is_selected: bool| {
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
                    if let Some(patch) = blur_patch {
                        let (cx0, cy0, cx1, cy1) = patch.clamped_img_rect;
                        let (px0, py0) = to_screen(cx0, cy0);
                        let (px1, py1) = to_screen(cx1, cy1);
                        let patch_bounds = Bounds::new(
                            point(px(px0), px(py0)),
                            size(px((px1 - px0).max(1.0)), px((py1 - py0).max(1.0))),
                        );
                        if image_clip.size.width > Pixels::ZERO
                            && image_clip.size.height > Pixels::ZERO
                        {
                            let _ = window.paint_image(
                                image_clip,
                                patch_bounds,
                                Corners::default(),
                                patch.image.clone(),
                                0,
                                false,
                            );
                        }
                    }
                    if annotate_active {
                        let b = Bounds::new(point(px(lx), px(ty)), size(px(w), px(h)));
                        let outline_color = if is_selected {
                            accent
                        } else {
                            rgba(0xFFFFFF66).into()
                        };
                        window.paint_quad(gpui::outline(b, outline_color, gpui::BorderStyle::Solid));
                    }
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
                    if annotate_active && is_selected {
                        window.paint_quad(gpui::outline(
                            Bounds::new(point(px(lx), px(ty)), size(px(w), px(h))),
                            accent,
                            gpui::BorderStyle::Solid,
                        ));
                    }
                }
                AnnotationTool::Rect => {
                    let lx = x0.min(x1);
                    let ty = y0.min(y1);
                    let w = (x1 - x0).abs().max(2.0);
                    let h = (y1 - y0).abs().max(2.0);
                    let t = stroke.min(w * 0.5).min(h * 0.5);
                    window.paint_quad(fill(
                        Bounds::new(point(px(lx), px(ty)), size(px(w), px(t))),
                        col,
                    ));
                    window.paint_quad(fill(
                        Bounds::new(point(px(lx), px(ty + h - t)), size(px(w), px(t))),
                        col,
                    ));
                    window.paint_quad(fill(
                        Bounds::new(point(px(lx), px(ty)), size(px(t), px(h))),
                        col,
                    ));
                    window.paint_quad(fill(
                        Bounds::new(point(px(lx + w - t), px(ty)), size(px(t), px(h))),
                        col,
                    ));
                    if annotate_active && is_selected {
                        window.paint_quad(gpui::outline(
                            Bounds::new(
                                point(px(lx - 2.0), px(ty - 2.0)),
                                size(px(w + 4.0), px(h + 4.0)),
                            ),
                            accent,
                            gpui::BorderStyle::Dashed,
                        ));
                    }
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

            if annotate_active && is_selected {
                match item.tool {
                    AnnotationTool::Arrow | AnnotationTool::Line => {
                        paint_handle(window, x0, y0);
                        paint_handle(window, x1, y1);
                    }
                    AnnotationTool::Rect | AnnotationTool::Highlight | AnnotationTool::Blur => {
                        let lx = x0.min(x1);
                        let ty = y0.min(y1);
                        let rx = x0.max(x1);
                        let by = y0.max(y1);
                        paint_handle(window, lx, ty);
                        paint_handle(window, rx, ty);
                        paint_handle(window, lx, by);
                        paint_handle(window, rx, by);
                    }
                    AnnotationTool::Text => {}
                }
            }
        };

    for (idx, item) in items.iter().enumerate() {
        let bp = blur_patches.get(idx).and_then(Option::as_ref);
        let is_selected = selected_index == Some(idx);
        paint_one(window, item, bp, is_selected);
    }
    if let Some(d) = draft {
        paint_one(window, d, draft_blur, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_core::AnnotationColor;

    #[test]
    fn build_blur_patch_clamps_bounds_and_blurs_pixels() {
        let (fw, fh) = (32u32, 32u32);
        let mut frame = vec![255u8; (fw * fh * 4) as usize];
        for y in 0..fh {
            for x in 0..fw {
                let v = if (x + y) % 2 == 0 { 255u8 } else { 0u8 };
                let i = ((y * fw + x) * 4) as usize;
                frame[i] = v;
                frame[i + 1] = v;
                frame[i + 2] = v;
                frame[i + 3] = 255;
            }
        }
        let item = AnnotationItem {
            tool: AnnotationTool::Blur,
            x0: -10.0,
            y0: 4.0,
            x1: 24.0,
            y1: 40.0,
            color: AnnotationColor::Red,
            stroke_px: 4.0,
            text: String::new(),
        };
        let patch = build_blur_patch(&frame, fw, fh, (32, 32), &item).expect("valid patch");
        assert_eq!(patch.clamped_img_rect, (0.0, 4.0, 24.0, 32.0));
        let bytes = patch.image.as_bytes(0).expect("render image bytes");
        assert_eq!(bytes.len(), 24 * 28 * 4);
        // Interior pixel should be smoothed around ~127 instead of alternating 0/255.
        let mid = (14 * 24 + 12) * 4;
        assert!(
            (90..=165).contains(&bytes[mid]),
            "expected blurred patch pixel, got {}",
            bytes[mid]
        );
    }
}
