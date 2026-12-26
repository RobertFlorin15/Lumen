use image::ImageFormat as ImgFmt;
use lumen_core::{ColorSpaceInfo, LumenError};

/// ACES filmic tone-mapping curve (Narkowicz 2015) converting scene-linear HDR to `[0, 1]`.
#[inline]
pub fn aces_tonemap(x: f32) -> f32 {
    if !x.is_finite() || x <= 0.0 {
        return 0.0;
    }
    let a = 2.51;
    let b = 0.03;
    let c = 2.43;
    let d = 0.59;
    let e = 0.14;
    ((x * (a * x + b)) / (x * (c * x + d) + e)).clamp(0.0, 1.0)
}

#[inline]
fn linear_to_srgb_u8(linear: f32) -> u8 {
    let v = linear.clamp(0.0, 1.0);
    let srgb = if v <= 0.003_130_8 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    };
    (srgb * 255.0).round().clamp(0.0, 255.0) as u8
}

fn decode_linear_hdr_bgra(
    bytes: &[u8],
    fmt: ImgFmt,
    label: &str,
) -> Result<(u32, u32, Vec<u8>, bool, ColorSpaceInfo), LumenError> {
    let img = image::load_from_memory_with_format(bytes, fmt)
        .map_err(|e| LumenError::Decode(format!("{label} decode failed: {e}")))?;
    let has_alpha = img.color().has_alpha();
    let f32_img = img.to_rgba32f();
    let (w, h) = f32_img.dimensions();
    let src = f32_img.as_raw();
    let mut bgra = vec![0u8; src.len()];

    for (dst, px) in bgra.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
        let r = linear_to_srgb_u8(aces_tonemap(px[0]));
        let g = linear_to_srgb_u8(aces_tonemap(px[1]));
        let b = linear_to_srgb_u8(aces_tonemap(px[2]));
        let a = if has_alpha && px[3].is_finite() {
            (px[3].clamp(0.0, 1.0) * 255.0).round() as u8
        } else {
            255
        };
        *dst = [b, g, r, a];
    }
    Ok((w, h, bgra, has_alpha, ColorSpaceInfo::SRgb))
}

/// Decodes a Radiance HDR (`.hdr`) image to ACES tone-mapped BGRA8.
pub fn decode_hdr_bgra(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>, bool, ColorSpaceInfo), LumenError> {
    decode_linear_hdr_bgra(bytes, ImgFmt::Hdr, "HDR")
}

/// Decodes an OpenEXR (`.exr`) image to ACES tone-mapped BGRA8.
pub fn decode_exr_bgra(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>, bool, ColorSpaceInfo), LumenError> {
    decode_linear_hdr_bgra(bytes, ImgFmt::OpenExr, "OpenEXR")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aces_tonemap_handles_hdr_zero_and_non_finite() {
        assert_eq!(aces_tonemap(0.0), 0.0);
        assert_eq!(aces_tonemap(-1.0), 0.0);
        assert_eq!(aces_tonemap(f32::NAN), 0.0);
        assert_eq!(aces_tonemap(f32::INFINITY), 0.0);
        let mid = aces_tonemap(1.0);
        let bright = aces_tonemap(10.0);
        assert!(mid > 0.5 && mid < 1.0);
        assert!(bright > mid && bright <= 1.0);
    }

    #[test]
    fn decodes_minimal_radiance_hdr_image() {
        // Minimal uncompressed 2x1 Radiance RGBE HDR file.
        let mut bytes = b"#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y 1 +X 2\n".to_vec();
        bytes.extend_from_slice(&[128, 128, 128, 128]); // ~0.5 neutral gray
        bytes.extend_from_slice(&[200, 100, 50, 130]); // bright warm HDR pixel
        let (w, h, bgra, has_alpha, _) = decode_hdr_bgra(&bytes).unwrap();
        assert_eq!((w, h), (2, 1));
        assert!(!has_alpha);
        assert_eq!(bgra.len(), 8);
        assert!(bgra[6] > bgra[4]); // warm red > blue on pixel 1
    }
}
