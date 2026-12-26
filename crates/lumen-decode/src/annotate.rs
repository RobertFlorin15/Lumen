use lumen_core::{AnnotationItem, AnnotationTool};

/// Renders non-destructive markup annotations onto an RGBA8 image buffer in-place.
pub fn apply_annotations_rgba(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    items: &[AnnotationItem],
) {
    if width == 0 || height == 0 || items.is_empty() {
        return;
    }
    let expected = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if rgba.len() < expected {
        return;
    }

    for item in items {
        let color = item.color.rgba();
        let stroke = item.stroke_px.clamp(1.0, 24.0);
        match item.tool {
            AnnotationTool::Blur => {
                let block = (stroke * 3.5).clamp(10.0, 32.0) as u32;
                pixelate_rect(rgba, width, height, item.x0, item.y0, item.x1, item.y1, block);
            }
            AnnotationTool::Highlight => {
                let mut hi = color;
                hi[3] = 92; // ~36% alpha highlighter wash
                fill_rect_blend(rgba, width, height, item.x0, item.y0, item.x1, item.y1, hi);
            }
            AnnotationTool::Rect => {
                stroke_rect(rgba, width, height, item.x0, item.y0, item.x1, item.y1, stroke, color);
            }
            AnnotationTool::Line => {
                draw_segment(rgba, width, height, item.x0, item.y0, item.x1, item.y1, stroke, color);
            }
            AnnotationTool::Arrow => {
                draw_segment(rgba, width, height, item.x0, item.y0, item.x1, item.y1, stroke, color);
                draw_arrowhead(rgba, width, height, item.x0, item.y0, item.x1, item.y1, stroke, color);
            }
            AnnotationTool::Text => {
                if !item.text.trim().is_empty() {
                    let scale = (stroke / 1.5).round().clamp(2.0, 6.0) as u32;
                    draw_text_badge(rgba, width, height, item.x0, item.y0, &item.text, scale, color);
                }
            }
        }
    }
}

fn norm_rect(
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    w: u32,
    h: u32,
) -> Option<(u32, u32, u32, u32)> {
    let min_x = x0.min(x1).floor().max(0.0) as u32;
    let min_y = y0.min(y1).floor().max(0.0) as u32;
    let max_x = x0.max(x1).ceil().clamp(0.0, w as f32) as u32;
    let max_y = y0.max(y1).ceil().clamp(0.0, h as f32) as u32;
    if max_x <= min_x || max_y <= min_y {
        None
    } else {
        Some((min_x, min_y, max_x, max_y))
    }
}

#[inline]
fn blend_pixel(rgba: &mut [u8], w: u32, x: u32, y: u32, src: [u8; 4], alpha_mul: f32) {
    let a = ((src[3] as f32 / 255.0) * alpha_mul).clamp(0.0, 1.0);
    if a <= 0.002 {
        return;
    }
    let idx = ((y as usize) * (w as usize) + (x as usize)) * 4;
    let inv = 1.0 - a;
    rgba[idx] = (src[0] as f32 * a + rgba[idx] as f32 * inv).round().clamp(0.0, 255.0) as u8;
    rgba[idx + 1] =
        (src[1] as f32 * a + rgba[idx + 1] as f32 * inv).round().clamp(0.0, 255.0) as u8;
    rgba[idx + 2] =
        (src[2] as f32 * a + rgba[idx + 2] as f32 * inv).round().clamp(0.0, 255.0) as u8;
    rgba[idx + 3] = (255.0 * (a + (rgba[idx + 3] as f32 / 255.0) * inv))
        .round()
        .clamp(0.0, 255.0) as u8;
}

#[allow(clippy::too_many_arguments)]
fn pixelate_rect(
    rgba: &mut [u8],
    w: u32,
    h: u32,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    block: u32,
) {
    let Some((lx, ty, rx, by)) = norm_rect(x0, y0, x1, y1, w, h) else {
        return;
    };
    let step = block.max(4);
    let mut y = ty;
    while y < by {
        let y_end = (y + step).min(by);
        let mut x = lx;
        while x < rx {
            let x_end = (x + step).min(rx);
            let mut sr = 0u64;
            let mut sg = 0u64;
            let mut sb = 0u64;
            let mut sa = 0u64;
            let mut count = 0u64;
            for py in y..y_end {
                for px in x..x_end {
                    let idx = ((py as usize) * (w as usize) + (px as usize)) * 4;
                    sr += rgba[idx] as u64;
                    sg += rgba[idx + 1] as u64;
                    sb += rgba[idx + 2] as u64;
                    sa += rgba[idx + 3] as u64;
                    count += 1;
                }
            }
            if let (Some(ar), Some(ag), Some(ab), Some(aa)) = (
                sr.checked_div(count),
                sg.checked_div(count),
                sb.checked_div(count),
                sa.checked_div(count),
            ) {
                let (ar, ag, ab, aa) = (ar as u8, ag as u8, ab as u8, aa as u8);
                for py in y..y_end {
                    for px in x..x_end {
                        let idx = ((py as usize) * (w as usize) + (px as usize)) * 4;
                        rgba[idx] = ar;
                        rgba[idx + 1] = ag;
                        rgba[idx + 2] = ab;
                        rgba[idx + 3] = aa;
                    }
                }
            }
            x += step;
        }
        y += step;
    }
}

#[allow(clippy::too_many_arguments)]
fn fill_rect_blend(
    rgba: &mut [u8],
    w: u32,
    h: u32,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    color: [u8; 4],
) {
    let Some((lx, ty, rx, by)) = norm_rect(x0, y0, x1, y1, w, h) else {
        return;
    };
    for py in ty..by {
        for px in lx..rx {
            blend_pixel(rgba, w, px, py, color, 1.0);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn stroke_rect(
    rgba: &mut [u8],
    w: u32,
    h: u32,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    stroke: f32,
    color: [u8; 4],
) {
    let Some((lx, ty, rx, by)) = norm_rect(x0, y0, x1, y1, w, h) else {
        return;
    };
    let t = stroke.round().max(1.0) as u32;
    for py in ty..by {
        let on_v = py < ty + t || py + t >= by;
        for px in lx..rx {
            let on_h = px < lx + t || px + t >= rx;
            if on_v || on_h {
                blend_pixel(rgba, w, px, py, color, 1.0);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_segment(
    rgba: &mut [u8],
    w: u32,
    h: u32,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    stroke: f32,
    color: [u8; 4],
) {
    let radius = (stroke * 0.5).max(0.75);
    let pad = radius + 1.5;
    let min_x = x0.min(x1).sub_pad(pad).max(0.0) as u32;
    let min_y = y0.min(y1).sub_pad(pad).max(0.0) as u32;
    let max_x = (x0.max(x1) + pad).ceil().clamp(0.0, w as f32) as u32;
    let max_y = (y0.max(y1) + pad).ceil().clamp(0.0, h as f32) as u32;

    let dx = x1 - x0;
    let dy = y1 - y0;
    let len_sq = dx * dx + dy * dy;

    for py in min_y..max_y {
        let fy = py as f32 + 0.5;
        for px in min_x..max_x {
            let fx = px as f32 + 0.5;
            let dist = if len_sq < 1e-4 {
                ((fx - x0).powi(2) + (fy - y0).powi(2)).sqrt()
            } else {
                let t = (((fx - x0) * dx + (fy - y0) * dy) / len_sq).clamp(0.0, 1.0);
                let cx = x0 + t * dx;
                let cy = y0 + t * dy;
                ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt()
            };
            if dist <= radius + 0.75 {
                let cov = (radius + 0.75 - dist).clamp(0.0, 1.0);
                blend_pixel(rgba, w, px, py, color, cov);
            }
        }
    }
}

trait SubPad {
    fn sub_pad(self, pad: f32) -> f32;
}
impl SubPad for f32 {
    fn sub_pad(self, pad: f32) -> f32 {
        (self - pad).floor()
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_arrowhead(
    rgba: &mut [u8],
    w: u32,
    h: u32,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    stroke: f32,
    color: [u8; 4],
) {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 4.0 {
        return;
    }
    let ux = dx / len;
    let uy = dy / len;
    let px = -uy;
    let py = ux;
    let head_len = (stroke * 4.5).clamp(12.0, 42.0).min(len * 0.7);
    let head_w = head_len * 0.52;

    let bx = x1 - ux * head_len;
    let by = y1 - uy * head_len;
    let l = (bx + px * head_w, by + py * head_w);
    let r = (bx - px * head_w, by - py * head_w);

    let min_x = x1.min(l.0).min(r.0).floor().max(0.0) as u32;
    let min_y = y1.min(l.1).min(r.1).floor().max(0.0) as u32;
    let max_x = x1.max(l.0).max(r.0).ceil().clamp(0.0, w as f32) as u32;
    let max_y = y1.max(l.1).max(r.1).ceil().clamp(0.0, h as f32) as u32;

    for y in min_y..max_y {
        let fy = y as f32 + 0.5;
        for x in min_x..max_x {
            let fx = x as f32 + 0.5;
            if point_in_triangle((fx, fy), (x1, y1), l, r) {
                blend_pixel(rgba, w, x, y, color, 1.0);
            }
        }
    }
}

fn point_in_triangle(p: (f32, f32), a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> bool {
    let sign = |p1: (f32, f32), p2: (f32, f32), p3: (f32, f32)| {
        (p1.0 - p3.0) * (p2.1 - p3.1) - (p2.0 - p3.0) * (p1.1 - p3.1)
    };
    let d1 = sign(p, a, b);
    let d2 = sign(p, b, c);
    let d3 = sign(p, c, a);
    let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(has_neg && has_pos)
}

#[allow(clippy::too_many_arguments)]
fn draw_text_badge(
    rgba: &mut [u8],
    w: u32,
    h: u32,
    x0: f32,
    y0: f32,
    text: &str,
    scale: u32,
    color: [u8; 4],
) {
    let s = scale.max(1);
    let char_w = 5 * s;
    let gap = s;
    let pad_x = 4 * s;
    let pad_y = 3 * s;
    let chars: Vec<char> = text.chars().collect();
    let badge_w = (chars.len() as u32) * (char_w + gap) + pad_x * 2;
    let badge_h = 7 * s + pad_y * 2;
    let bx = x0.max(0.0) as u32;
    let by = y0.max(0.0) as u32;

    fill_rect_blend(
        rgba,
        w,
        h,
        bx as f32,
        by as f32,
        (bx + badge_w) as f32,
        (by + badge_h) as f32,
        [15, 23, 42, 210],
    );

    let mut cx = bx + pad_x;
    let cy = by + pad_y;
    for ch in chars {
        let glyph = glyph_5x7(ch);
        for (row, &bits) in glyph.iter().enumerate() {
            for col in 0..5u32 {
                if (bits >> (4 - col)) & 1 == 1 {
                    let gx0 = cx + col * s;
                    let gy0 = cy + (row as u32) * s;
                    for dy in 0..s {
                        let py = gy0 + dy;
                        if py >= h {
                            continue;
                        }
                        for dx in 0..s {
                            let px = gx0 + dx;
                            if px < w {
                                blend_pixel(rgba, w, px, py, color, 1.0);
                            }
                        }
                    }
                }
            }
        }
        cx += char_w + gap;
    }
}

/// Compact built-in 5×7 bitmap font (uppercase + digits + common punctuation).
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        'C' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        'D' => [0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100],
        'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'G' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110],
        'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100],
        'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b11100],
        '!' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00000, 0b00100],
        '?' => [0b01110, 0b10001, 0b00001, 0b00110, 0b00100, 0b00000, 0b00100],
        '.' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100],
        ',' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00100, 0b00100, 0b01000],
        ':' => [0b00000, 0b01100, 0b01100, 0b00000, 0b01100, 0b01100, 0b00000],
        '-' => [0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000],
        '_' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b11111],
        '/' => [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000],
        '(' => [0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010],
        ')' => [0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000],
        ' ' => [0; 7],
        _ => [0b11111, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11111],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_core::AnnotationColor;

    #[test]
    fn blur_homogenizes_region_and_shapes_render_safely() {
        let (w, h) = (32u32, 32u32);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                buf[idx] = if (x + y) % 2 == 0 { 255 } else { 0 };
                buf[idx + 3] = 255;
            }
        }
        let items = vec![
            AnnotationItem {
                tool: AnnotationTool::Blur,
                x0: 0.0,
                y0: 0.0,
                x1: 12.0,
                y1: 12.0,
                color: AnnotationColor::Red,
                stroke_px: 4.0,
                text: String::new(),
            },
            AnnotationItem {
                tool: AnnotationTool::Rect,
                x0: 14.0,
                y0: 2.0,
                x1: 30.0,
                y1: 18.0,
                color: AnnotationColor::Green,
                stroke_px: 2.0,
                text: String::new(),
            },
            AnnotationItem {
                tool: AnnotationTool::Arrow,
                x0: 2.0,
                y0: 20.0,
                x1: 28.0,
                y1: 28.0,
                color: AnnotationColor::Red,
                stroke_px: 3.0,
                text: String::new(),
            },
            AnnotationItem {
                tool: AnnotationTool::Highlight,
                x0: 0.0,
                y0: 20.0,
                x1: 10.0,
                y1: 30.0,
                color: AnnotationColor::Amber,
                stroke_px: 2.0,
                text: String::new(),
            },
            AnnotationItem {
                tool: AnnotationTool::Text,
                x0: 18.0,
                y0: 22.0,
                x1: 0.0,
                y1: 0.0,
                color: AnnotationColor::White,
                stroke_px: 2.0,
                text: "OK".into(),
            },
        ];
        apply_annotations_rgba(&mut buf, w, h, &items);
        // Rect top edge pixel should carry green tint
        let rect_idx = ((2 * w + 20) * 4) as usize;
        assert!(buf[rect_idx + 1] > 150);
    }
}
