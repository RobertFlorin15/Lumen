use lumen_core::{
    CancellationToken, ColorSpaceInfo, ExifOrientation, LumenError, RawDecodeMode,
};
use rawler::decoders::RawDecodeParams;
use rawler::imgop::develop::RawDevelop;
use rawler::rawsource::RawSource;

use crate::bgra::{apply_exif_orientation_bgra, rgba_vec_to_bgra};

pub struct DecodedRaw {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    pub orientation: ExifOrientation,
    pub color_space: ColorSpaceInfo,
    pub is_preview: bool,
}

/// Decodes camera RAW files (`.cr2`, `.cr3`, `.nef`, `.arw`, `.dng`, `.orf`, `.raf`, `.rw2`, etc.)
/// using fast embedded JPEG preview first, or full `RawDevelop` demosaic when requested.
pub fn decode_raw_bgra(
    bytes: &[u8],
    mode: RawDecodeMode,
    apply_orientation: bool,
    cancel: &CancellationToken,
) -> Result<DecodedRaw, LumenError> {
    if cancel.is_cancelled() {
        return Err(LumenError::Cancelled);
    }

    let raw_source = RawSource::new_from_slice(bytes);
    let decoder = rawler::get_decoder(&raw_source)
        .map_err(|e| LumenError::Decode(format!("RAW format unsupported: {e}")))?;
    let params = RawDecodeParams::default();

    let orientation = decoder
        .raw_metadata(&raw_source, &params)
        .ok()
        .and_then(|md| md.exif.orientation)
        .map(ExifOrientation::from_u16)
        .unwrap_or(ExifOrientation::Normal);

    // Fast path: try embedded full/preview/thumbnail JPEG before doing a full demosaic.
    if mode == RawDecodeMode::FastEmbeddedPreview {
        let preview_opt = decoder
            .full_image(&raw_source, &params)
            .ok()
            .flatten()
            .filter(|img| img.width().max(img.height()) >= 320)
            .or_else(|| {
                decoder
                    .preview_image(&raw_source, &params)
                    .ok()
                    .flatten()
                    .filter(|img| img.width().max(img.height()) >= 320)
            })
            .or_else(|| decoder.thumbnail_image(&raw_source, &params).ok().flatten());

        if let Some(dyn_img) = preview_opt {
            if cancel.is_cancelled() {
                return Err(LumenError::Cancelled);
            }
            let rgba = dyn_img.to_rgba8();
            let (pw, ph) = rgba.dimensions();
            let bgra = rgba_vec_to_bgra(rgba.into_raw());
            let (ow, oh, out_bgra) = if apply_orientation {
                apply_exif_orientation_bgra(pw, ph, bgra, orientation)
            } else {
                (pw, ph, bgra)
            };
            return Ok(DecodedRaw {
                width: ow,
                height: oh,
                bgra: out_bgra,
                orientation,
                color_space: ColorSpaceInfo::SRgb,
                is_preview: true,
            });
        }
    }

    if cancel.is_cancelled() {
        return Err(LumenError::Cancelled);
    }

    let raw_image = decoder
        .raw_image(&raw_source, &params, false)
        .map_err(|e| LumenError::Decode(format!("RAW demosaic load failed: {e}")))?;
    let raw_orient = ExifOrientation::from_u16(raw_image.orientation.to_u16());

    if cancel.is_cancelled() {
        return Err(LumenError::Cancelled);
    }

    let developed = RawDevelop::default()
        .develop_intermediate(&raw_image)
        .map_err(|e| LumenError::Decode(format!("RAW develop failed: {e}")))?
        .to_dynamic_image()
        .ok_or_else(|| LumenError::Decode("RAW develop produced no image".into()))?;

    let rgba = developed.to_rgba8();
    let (dw, dh) = rgba.dimensions();
    let bgra = rgba_vec_to_bgra(rgba.into_raw());
    let final_orient = if raw_orient != ExifOrientation::Normal {
        raw_orient
    } else {
        orientation
    };
    let (ow, oh, out_bgra) = if apply_orientation {
        apply_exif_orientation_bgra(dw, dh, bgra, final_orient)
    } else {
        (dw, dh, bgra)
    };

    Ok(DecodedRaw {
        width: ow,
        height: oh,
        bgra: out_bgra,
        orientation: final_orient,
        color_space: ColorSpaceInfo::SRgb,
        is_preview: false,
    })
}
