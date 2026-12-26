use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

use jxl_oxide::JxlImage;
use lumen_core::{
    CancellationToken, ColorSpaceInfo, DecodedFrame, LumenError, PixelFormat,
};

use crate::cms::{classify_icc_profile, convert_icc_to_srgb_bgra, is_srgb_icc};

pub struct DecodedJxl {
    pub width: u32,
    pub height: u32,
    pub has_alpha: bool,
    pub color_space: ColorSpaceInfo,
    pub frames: Vec<DecodedFrame>,
}

/// Decodes JPEG XL images (static or animated) via pure-Rust `jxl-oxide`.
///
/// `jxl-oxide` already applies container orientation, so callers must not apply EXIF orientation again.
pub fn decode_jxl_bgra(
    bytes: &[u8],
    apply_icc: bool,
    cancel: &CancellationToken,
) -> Result<DecodedJxl, LumenError> {
    if cancel.is_cancelled() {
        return Err(LumenError::Cancelled);
    }

    let image = JxlImage::builder()
        .read(Cursor::new(bytes))
        .map_err(|e| LumenError::Decode(format!("JXL decode failed: {e}")))?;

    let width = image.width();
    let height = image.height();
    let orig_icc = image.original_icc();
    let color_space = orig_icc
        .map(classify_icc_profile)
        .unwrap_or(ColorSpaceInfo::SRgb);
    let rendered_icc = image.rendered_icc();
    let rendered_info = classify_icc_profile(&rendered_icc);
    let need_cms = apply_icc && !rendered_icc.is_empty() && !is_srgb_icc(&rendered_info);

    let keyframes = image.num_loaded_keyframes().max(1);
    let mut frames = Vec::with_capacity(keyframes.min(120));
    let mut has_alpha = false;

    for kf in 0..keyframes {
        if cancel.is_cancelled() {
            return Err(LumenError::Cancelled);
        }
        let render = image
            .render_frame(kf)
            .map_err(|e| LumenError::Decode(format!("JXL frame {kf} render failed: {e}")))?;
        let fb = render.image_all_channels();
        let channels = fb.channels();
        let fw = fb.width() as u32;
        let fh = fb.height() as u32;
        let samples = fb.buf();

        let mut bgra = Vec::with_capacity((fw as usize) * (fh as usize) * 4);
        let to_u8 = |v: f32| -> u8 { (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8 };

        match channels {
            1 => {
                for px in samples {
                    let g = to_u8(*px);
                    bgra.extend_from_slice(&[g, g, g, 255]);
                }
            }
            2 => {
                for px in samples.as_chunks::<2>().0 {
                    let g = to_u8(px[0]);
                    let a = to_u8(px[1]);
                    if a < 255 {
                        has_alpha = true;
                    }
                    bgra.extend_from_slice(&[g, g, g, a]);
                }
            }
            3 => {
                for px in samples.as_chunks::<3>().0 {
                    bgra.extend_from_slice(&[to_u8(px[2]), to_u8(px[1]), to_u8(px[0]), 255]);
                }
            }
            n if n >= 4 => {
                for px in samples.chunks_exact(n) {
                    let a = to_u8(px[3]);
                    if a < 255 {
                        has_alpha = true;
                    }
                    bgra.extend_from_slice(&[to_u8(px[2]), to_u8(px[1]), to_u8(px[0]), a]);
                }
            }
            _ => return Err(LumenError::Decode("JXL produced zero channels".into())),
        }

        if need_cms {
            let _ = convert_icc_to_srgb_bgra(&rendered_icc, &mut bgra);
        }

        let delay = if keyframes > 1 {
            let dur_ms = (render.duration() as u64).max(16);
            Some(Duration::from_millis(dur_ms))
        } else {
            None
        };

        frames.push(DecodedFrame {
            width: fw,
            height: fh,
            format: PixelFormat::Bgra8,
            pixels: Arc::from(bgra),
            delay,
        });
    }

    Ok(DecodedJxl {
        width,
        height,
        has_alpha,
        color_space,
        frames,
    })
}
