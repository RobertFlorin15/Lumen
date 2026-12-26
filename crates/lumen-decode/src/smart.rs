use lumen_core::{QrPayload, TileSource, TransformState};

/// Hamming distance between two 64-bit perceptual difference hashes.
#[inline]
pub fn dhash_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

/// Computes a 64-bit perceptual difference hash (dHash) from BGRA8 pixels.
///
/// Area-samples the frame into a 9×8 grayscale luminance grid and compares each
/// horizontal neighbor (`left < right`) so identical/resized/recompressed shots
/// produce near-zero Hamming distance.
pub fn compute_dhash_bgra(pixels: &[u8], width: u32, height: u32) -> Option<u64> {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || pixels.len() < w.checked_mul(h)?.checked_mul(4)? {
        return None;
    }

    const GW: usize = 9;
    const GH: usize = 8;
    let mut grid = [0.0f64; GW * GH];

    for gy in 0..GH {
        let y0 = gy * h / GH;
        let y1 = ((gy + 1) * h / GH).max(y0 + 1).min(h);
        for gx in 0..GW {
            let x0 = gx * w / GW;
            let x1 = ((gx + 1) * w / GW).max(x0 + 1).min(w);
            let mut sum = 0.0f64;
            let mut count = 0u64;
            for y in y0..y1 {
                let row = y * w * 4;
                for x in x0..x1 {
                    let i = row + x * 4;
                    let b = pixels[i] as f64;
                    let g = pixels[i + 1] as f64;
                    let r = pixels[i + 2] as f64;
                    // BT.601 luma
                    sum += 0.299 * r + 0.587 * g + 0.114 * b;
                    count += 1;
                }
            }
            grid[gy * GW + gx] = if count > 0 { sum / count as f64 } else { 0.0 };
        }
    }

    let mut hash = 0u64;
    let mut bit = 0u32;
    for gy in 0..GH {
        let row = gy * GW;
        for gx in 0..8 {
            if grid[row + gx] < grid[row + gx + 1] {
                hash |= 1u64 << bit;
            }
            bit += 1;
        }
    }
    Some(hash)
}

/// Computes a fast 64-bit dHash for any `TileSource` using a tiny 72×64 viewport render.
pub fn compute_dhash_for_source(source: &dyn TileSource) -> Option<u64> {
    let frame = source
        .render_viewport_frame(72, 64, TransformState::default(), false)
        .ok()?;
    compute_dhash_bgra(&frame.pixels, frame.width, frame.height)
}

/// Detects and decodes QR codes from a BGRA8 image buffer using pure-Rust `rqrr`.
///
/// Images larger than `1200 px` on the long edge are downscaled to keep detection fast
/// and memory-bounded on background `P2Metadata` workers.
#[cfg(feature = "qr")]
pub fn detect_qr_codes_bgra(pixels: &[u8], width: u32, height: u32) -> Vec<QrPayload> {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let Some(expected) = w.checked_mul(h).and_then(|n| n.checked_mul(4)) else {
        return Vec::new();
    };
    if pixels.len() < expected {
        return Vec::new();
    }

    const MAX_DIM: usize = 1200;
    let (gw, gh) = if w > MAX_DIM || h > MAX_DIM {
        let scale = (MAX_DIM as f64 / w.max(h) as f64).min(1.0);
        (
            ((w as f64 * scale).round() as usize).max(1),
            ((h as f64 * scale).round() as usize).max(1),
        )
    } else {
        (w, h)
    };

    let mut luma = Vec::with_capacity(gw * gh);
    for gy in 0..gh {
        let y0 = gy * h / gh;
        let y1 = ((gy + 1) * h / gh).max(y0 + 1).min(h);
        for gx in 0..gw {
            let x0 = gx * w / gw;
            let x1 = ((gx + 1) * w / gw).max(x0 + 1).min(w);
            let mut sum = 0u64;
            let mut count = 0u64;
            for y in y0..y1 {
                let row = y * w * 4;
                for x in x0..x1 {
                    let i = row + x * 4;
                    let b = pixels[i] as u64;
                    let g = pixels[i + 1] as u64;
                    let r = pixels[i + 2] as u64;
                    // Integer BT.601 luma scaled by 256.
                    sum += (77 * r + 150 * g + 29 * b) >> 8;
                    count += 1;
                }
            }
            luma.push(sum.checked_div(count).unwrap_or(0) as u8);
        }
    }

    let mut img = rqrr::PreparedImage::prepare_from_greyscale(gw, gh, |x, y| luma[y * gw + x]);
    let mut out: Vec<QrPayload> = Vec::new();
    for grid in img.detect_grids() {
        if let Ok((_meta, content)) = grid.decode() {
            let payload = QrPayload::new(content);
            if !payload.content.is_empty() && !out.iter().any(|p| p.content == payload.content) {
                out.push(payload);
            }
        }
    }
    out
}

#[cfg(not(feature = "qr"))]
pub fn detect_qr_codes_bgra(_pixels: &[u8], _width: u32, _height: u32) -> Vec<QrPayload> {
    Vec::new()
}

/// Renders a bounded frame from `source` and scans it for QR codes.
pub fn detect_qr_for_source(source: &dyn TileSource, transform: TransformState) -> Vec<QrPayload> {
    let Ok(frame) = source.render_viewport_frame(1200, 1200, transform, false) else {
        return Vec::new();
    };
    detect_qr_codes_bgra(&frame.pixels, frame.width, frame.height)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_gradient_bgra(w: u32, h: u32, invert: bool, bias: i16) -> Vec<u8> {
        let mut buf = vec![255u8; (w as usize) * (h as usize) * 4];
        for y in 0..h {
            for x in 0..w {
                let mut v = ((x * 255) / w.max(1)) as i16 + ((y * 64) / h.max(1)) as i16;
                v = v.clamp(0, 255);
                if invert {
                    v = 255 - v;
                }
                let p = (v + bias).clamp(0, 255) as u8;
                let idx = ((y * w + x) as usize) * 4;
                buf[idx] = p;
                buf[idx + 1] = p;
                buf[idx + 2] = p;
                buf[idx + 3] = 255;
            }
        }
        buf
    }

    #[test]
    fn dhash_is_invariant_to_scale_and_brightness_and_separates_inverted() {
        let small = make_gradient_bgra(36, 32, false, 0);
        let large = make_gradient_bgra(180, 160, false, 0);
        let brighter = make_gradient_bgra(72, 64, false, 20);
        let inverted = make_gradient_bgra(72, 64, true, 0);

        let h_small = compute_dhash_bgra(&small, 36, 32).unwrap();
        let h_large = compute_dhash_bgra(&large, 180, 160).unwrap();
        let h_bright = compute_dhash_bgra(&brighter, 72, 64).unwrap();
        let h_inv = compute_dhash_bgra(&inverted, 72, 64).unwrap();

        assert!(dhash_distance(h_small, h_large) <= 2);
        assert!(dhash_distance(h_small, h_bright) <= 6);
        assert!(dhash_distance(h_small, h_inv) >= 48);
        assert_eq!(dhash_distance(h_small, h_small), 0);
    }

    #[test]
    fn dhash_rejects_empty_or_truncated_buffers() {
        assert_eq!(compute_dhash_bgra(&[], 0, 0), None);
        assert_eq!(compute_dhash_bgra(&[0; 12], 2, 2), None);
    }

    #[test]
    fn qr_detector_handles_blank_and_noise_safely() {
        let white = vec![255u8; 64 * 64 * 4];
        assert!(detect_qr_codes_bgra(&white, 64, 64).is_empty());

        let mut noise = vec![255u8; 128 * 128 * 4];
        let mut seed = 0x1234_5678u32;
        for px in noise.as_chunks_mut::<4>().0 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let v = (seed >> 24) as u8;
            px[0] = v;
            px[1] = v;
            px[2] = v;
            px[3] = 255;
        }
        assert!(detect_qr_codes_bgra(&noise, 128, 128).is_empty());
        assert!(detect_qr_codes_bgra(&[], 0, 0).is_empty());
    }
}
