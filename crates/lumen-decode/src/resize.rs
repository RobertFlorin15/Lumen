use std::cell::RefCell;

use fast_image_resize::images::{Image, ImageRef};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use lumen_core::LumenError;

thread_local! {
    static RESIZER: RefCell<Resizer> = RefCell::new(Resizer::new());
}

const MAX_RETAINED_SCRATCH_BYTES: usize = 4 * 1024 * 1024;

fn select_resize_alg(
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    high_quality: bool,
) -> ResizeAlg {
    let filter = if high_quality {
        FilterType::Lanczos3
    } else {
        FilterType::CatmullRom
    };
    if src_w >= dst_w.saturating_mul(3) && src_h >= dst_h.saturating_mul(3) {
        ResizeAlg::SuperSampling(filter, 2)
    } else {
        ResizeAlg::Convolution(filter)
    }
}

/// Resizes a tightly packed 4-byte-per-pixel (BGRA8 or RGBA8) buffer using SIMD.
///
/// When `has_alpha` is `false`, skips alpha premultiply/divide passes and avoids allocating
/// a full-image `alpha_buffer` inside the thread-local `Resizer`.
pub fn resize_u8x4(
    src_w: u32,
    src_h: u32,
    src: &[u8],
    dst_w: u32,
    dst_h: u32,
    high_quality: bool,
    has_alpha: bool,
) -> Result<Vec<u8>, LumenError> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return Err(LumenError::Decode("cannot resize zero-sized image".into()));
    }
    if src_w == dst_w && src_h == dst_h {
        return Ok(src.to_vec());
    }

    let src_img = ImageRef::new(src_w, src_h, src, PixelType::U8x4)
        .map_err(|e| LumenError::Decode(format!("resize source view failed: {e}")))?;
    let mut dst_img = Image::new(dst_w, dst_h, PixelType::U8x4);

    let options = ResizeOptions::new()
        .resize_alg(select_resize_alg(src_w, src_h, dst_w, dst_h, high_quality))
        .use_alpha(has_alpha);

    RESIZER.with(|cell| {
        let mut resizer = cell.borrow_mut();
        let res = resizer
            .resize(&src_img, &mut dst_img, &options)
            .map_err(|e| LumenError::Decode(format!("SIMD resize failed: {e}")));
        if resizer.size_of_internal_buffers() > MAX_RETAINED_SCRATCH_BYTES {
            resizer.reset_internal_buffers();
        }
        res
    })?;

    Ok(dst_img.into_vec())
}

/// Resizes a tightly packed 3-byte-per-pixel (RGB8) buffer using SIMD.
pub fn resize_u8x3(
    src_w: u32,
    src_h: u32,
    src: &[u8],
    dst_w: u32,
    dst_h: u32,
    high_quality: bool,
) -> Result<Vec<u8>, LumenError> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return Err(LumenError::Decode("cannot resize zero-sized image".into()));
    }
    if src_w == dst_w && src_h == dst_h {
        return Ok(src.to_vec());
    }

    let src_img = ImageRef::new(src_w, src_h, src, PixelType::U8x3)
        .map_err(|e| LumenError::Decode(format!("resize RGB source view failed: {e}")))?;
    let mut dst_img = Image::new(dst_w, dst_h, PixelType::U8x3);

    let options = ResizeOptions::new()
        .resize_alg(select_resize_alg(src_w, src_h, dst_w, dst_h, high_quality))
        .use_alpha(false);

    RESIZER.with(|cell| {
        let mut resizer = cell.borrow_mut();
        let res = resizer
            .resize(&src_img, &mut dst_img, &options)
            .map_err(|e| LumenError::Decode(format!("SIMD RGB resize failed: {e}")));
        if resizer.size_of_internal_buffers() > MAX_RETAINED_SCRATCH_BYTES {
            resizer.reset_internal_buffers();
        }
        res
    })?;

    Ok(dst_img.into_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supersampling_resize_u8x3_and_u8x4_preserve_dimensions_and_color() {
        let rgb = [10u8, 120, 220].repeat(1200 * 900);
        let out3 = resize_u8x3(1200, 900, &rgb, 300, 225, true).unwrap();
        assert_eq!(out3.len(), 300 * 225 * 3);
        assert_eq!(&out3[0..3], &[10, 120, 220]);
        assert_eq!(&out3[out3.len() - 3..], &[10, 120, 220]);

        let rgba = [20u8, 140, 240, 255].repeat(1200 * 900);
        let out4 = resize_u8x4(1200, 900, &rgba, 300, 225, true, false).unwrap();
        assert_eq!(out4.len(), 300 * 225 * 4);
        assert_eq!(&out4[0..4], &[20, 140, 240, 255]);
        assert_eq!(&out4[out4.len() - 4..], &[20, 140, 240, 255]);
    }
}
