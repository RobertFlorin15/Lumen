/// Computes a resolution-aware blur radius (in image pixels) from the annotation stroke setting.
pub fn blur_radius_for_image(stroke_px: f32, image_w: u32, image_h: u32) -> f32 {
    let ref_dim = image_w.max(image_h).max(1) as f32;
    let scale = (ref_dim / 1000.0).clamp(0.6, 4.0);
    (stroke_px.clamp(1.0, 24.0) * 4.0 * scale).clamp(6.0, 120.0)
}

/// Applies a smooth 3-pass separable O(1)-per-pixel sliding-window box blur (Gaussian approximation)
/// to `[x0..x1, y0..y1]` in a tightly packed 4-channel buffer (works identically for RGBA8 & BGRA8).
///
/// Pixels outside the clamped rectangle are left strictly untouched.
#[allow(clippy::too_many_arguments)]
pub fn blur_4ch_region(
    buf: &mut [u8],
    stride_w: u32,
    stride_h: u32,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    radius: u32,
) {
    if stride_w == 0 || stride_h == 0 || radius == 0 {
        return;
    }
    let Some(expected) = (stride_w as usize)
        .checked_mul(stride_h as usize)
        .and_then(|n| n.checked_mul(4))
    else {
        return;
    };
    if buf.len() < expected {
        return;
    }

    let lx = x0.min(stride_w);
    let ty = y0.min(stride_h);
    let rx = x1.min(stride_w);
    let by = y1.min(stride_h);
    if rx <= lx || by <= ty {
        return;
    }

    let rw = (rx - lx) as usize;
    let rh = (by - ty) as usize;
    if rw * rh <= 1 {
        return;
    }

    // Cap radius so u32 channel sums (`<= 513 * 255 = 130_815`) can never overflow.
    let r = radius.min(256) as usize;
    let d = 2 * r + 1;
    let half = d / 2;

    let mut a = vec![0u8; rw * rh * 4];
    let mut b = vec![0u8; rw * rh * 4];

    // Copy ROI out of the full image buffer.
    let stride_bytes = (stride_w as usize) * 4;
    let row_bytes = rw * 4;
    for y in 0..rh {
        let src_off = (ty as usize + y) * stride_bytes + (lx as usize) * 4;
        let dst_off = y * row_bytes;
        a[dst_off..dst_off + row_bytes].copy_from_slice(&buf[src_off..src_off + row_bytes]);
    }

    let max_x = rw - 1;
    let max_y = rh - 1;
    let d_u32 = d as u32;
    let half_u32 = half as u32;

    for _pass in 0..3 {
        // Horizontal sliding-window pass: a -> b.
        for y in 0..rh {
            let row_off = y * row_bytes;
            let mut sum = [0u32; 4];

            // Initialize window centered at x = 0 with edge clamping.
            for k in 0..d {
                let sx = (k as isize - r as isize).clamp(0, max_x as isize) as usize;
                let si = row_off + sx * 4;
                sum[0] += a[si] as u32;
                sum[1] += a[si + 1] as u32;
                sum[2] += a[si + 2] as u32;
                sum[3] += a[si + 3] as u32;
            }

            for x in 0..rw {
                let di = row_off + x * 4;
                b[di] = ((sum[0] + half_u32) / d_u32) as u8;
                b[di + 1] = ((sum[1] + half_u32) / d_u32) as u8;
                b[di + 2] = ((sum[2] + half_u32) / d_u32) as u8;
                b[di + 3] = ((sum[3] + half_u32) / d_u32) as u8;

                if x + 1 < rw {
                    let remove_x = x.saturating_sub(r);
                    let add_x = (x + r + 1).min(max_x);
                    let ri = row_off + remove_x * 4;
                    let ai = row_off + add_x * 4;
                    sum[0] = sum[0] + a[ai] as u32 - a[ri] as u32;
                    sum[1] = sum[1] + a[ai + 1] as u32 - a[ri + 1] as u32;
                    sum[2] = sum[2] + a[ai + 2] as u32 - a[ri + 2] as u32;
                    sum[3] = sum[3] + a[ai + 3] as u32 - a[ri + 3] as u32;
                }
            }
        }

        // Vertical sliding-window pass: b -> a.
        for x in 0..rw {
            let col_off = x * 4;
            let mut sum = [0u32; 4];

            for k in 0..d {
                let sy = (k as isize - r as isize).clamp(0, max_y as isize) as usize;
                let si = sy * row_bytes + col_off;
                sum[0] += b[si] as u32;
                sum[1] += b[si + 1] as u32;
                sum[2] += b[si + 2] as u32;
                sum[3] += b[si + 3] as u32;
            }

            for y in 0..rh {
                let di = y * row_bytes + col_off;
                a[di] = ((sum[0] + half_u32) / d_u32) as u8;
                a[di + 1] = ((sum[1] + half_u32) / d_u32) as u8;
                a[di + 2] = ((sum[2] + half_u32) / d_u32) as u8;
                a[di + 3] = ((sum[3] + half_u32) / d_u32) as u8;

                if y + 1 < rh {
                    let remove_y = y.saturating_sub(r);
                    let add_y = (y + r + 1).min(max_y);
                    let ri = remove_y * row_bytes + col_off;
                    let ai = add_y * row_bytes + col_off;
                    sum[0] = sum[0] + b[ai] as u32 - b[ri] as u32;
                    sum[1] = sum[1] + b[ai + 1] as u32 - b[ri + 1] as u32;
                    sum[2] = sum[2] + b[ai + 2] as u32 - b[ri + 2] as u32;
                    sum[3] = sum[3] + b[ai + 3] as u32 - b[ri + 3] as u32;
                }
            }
        }
    }

    // Copy blurred ROI back into buf.
    for y in 0..rh {
        let src_off = y * row_bytes;
        let dst_off = (ty as usize + y) * stride_bytes + (lx as usize) * 4;
        buf[dst_off..dst_off + row_bytes].copy_from_slice(&a[src_off..src_off + row_bytes]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blur_homogenizes_roi_and_preserves_outside_pixels() {
        let (w, h) = (32u32, 32u32);
        let mut buf = vec![255u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let v = if (x + y) % 2 == 0 { 255u8 } else { 0u8 };
                let i = ((y * w + x) * 4) as usize;
                buf[i] = v;
                buf[i + 1] = v;
                buf[i + 2] = v;
                buf[i + 3] = 255;
            }
        }

        blur_4ch_region(&mut buf, w, h, 4, 4, 24, 24, 4);

        for y in 6..22 {
            for x in 6..22 {
                let i = ((y * w + x) * 4) as usize;
                assert!(
                    (100..=155).contains(&buf[i]),
                    "expected smooth blurred pixel at ({x},{y}), got {}",
                    buf[i]
                );
                assert_eq!(buf[i + 3], 255);
            }
        }

        // Outside ROI must remain strictly untouched (0 or 255).
        for y in 0..h {
            for x in 0..w {
                if (4..24).contains(&x) && (4..24).contains(&y) {
                    continue;
                }
                let expected = if (x + y) % 2 == 0 { 255u8 } else { 0u8 };
                let i = ((y * w + x) * 4) as usize;
                assert_eq!(buf[i], expected, "pixel outside ROI modified at ({x},{y})");
            }
        }
    }

    #[test]
    fn blur_handles_radius_larger_than_roi_and_edge_cases() {
        let mut buf = vec![100u8; 4 * 4 * 4];
        blur_4ch_region(&mut buf, 4, 4, 0, 0, 4, 4, 50);
        blur_4ch_region(&mut buf, 4, 4, 2, 2, 2, 4, 4);
        blur_4ch_region(&mut buf, 4, 4, 1, 1, 2, 2, 10);
        blur_4ch_region(&mut buf, 4, 4, 0, 0, 4, 4, 0);
        blur_4ch_region(&mut buf[..8], 4, 4, 0, 0, 4, 4, 2);
        assert!(buf.iter().all(|&b| b == 100));

        assert!(blur_radius_for_image(4.0, 2000, 1500) > blur_radius_for_image(4.0, 800, 600));
    }
}
