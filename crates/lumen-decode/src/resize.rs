use std::cell::RefCell;

use fast_image_resize::images::{Image, ImageRef};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use lumen_core::LumenError;

thread_local! {
    static RESIZER: RefCell<Resizer> = RefCell::new(Resizer::new());
}

const MAX_RETAINED_SCRATCH_BYTES: usize = 4 * 1024 * 1024;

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

    let filter = if high_quality {
        FilterType::Lanczos3
    } else {
        FilterType::CatmullRom
    };
    let options = ResizeOptions::new()
        .resize_alg(ResizeAlg::Convolution(filter))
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
