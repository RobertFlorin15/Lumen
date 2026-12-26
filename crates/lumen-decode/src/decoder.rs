use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use image::ImageEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::{ColorType, ExtendedColorType};
use image_webp::WebPDecoder;
use lumen_core::{
    AnnotationItem, CancellationToken, ColorSpaceInfo, DecodeRequest, DecodedAsset, DecodedFrame,
    ExifMetadata, ExifOrientation, ExportFormat, ExportRequest, HistogramData, ImageDecoder,
    ImageFormat, ImageKey, LumenError, PixelFormat, ProbeInfo, RawDecodeMode, TileSource,
    TransformState,
};
use zune_jpeg::errors::DecodeErrors as JpegDecodeErrors;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;
use zune_jpeg::{CancelCheck, JpegDecoder, JpegScale};
use zune_png::PngDecoder;

use crate::animation::{
    decode_apng_bgra, decode_gif_bgra, decode_multipage_tiff_bgra, decode_webp_animated_bgra,
    png_is_apng,
};
use crate::annotate::apply_annotations_rgba;
use crate::bgra::{
    apply_exif_orientation_bgra, luma_to_bgra, lumaa_to_bgra, rgb_to_bgra, rgba_vec_to_bgra,
    swap_rb_in_place,
};
use crate::cms::apply_icc_if_needed;
use crate::exif::{parse_exif, patch_jpeg_exif_orientation, read_orientation};
use crate::hdr::{decode_exr_bgra, decode_hdr_bgra};
use crate::resize::{resize_u8x3, resize_u8x4};
use crate::tile_source::{
    AnimatedTileSource, LazyJpegTileSource, LazyRasterTileSource, RasterTileSource,
    fit_within_bounds,
};

/// Uncompressed BGRA byte threshold (> 16 MiB = > 4 MP) above which compressed static rasters
/// keep only a viewport preview + compressed bytes until zoomed/tiled/sampled.
const LAZY_RASTER_THRESHOLD_BYTES: usize = 16 * 1024 * 1024;

struct ZuneCancel(CancellationToken);

impl CancelCheck for ZuneCancel {
    #[inline]
    fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }

    #[inline]
    fn may_cancel(&self) -> bool {
        true
    }
}

/// Selects the largest reduced-IDCT JPEG denominator (`1/8`, `1/4`, `1/2`) whose output
/// still covers `(target_w, target_h)` without upscaling.
pub(crate) fn choose_jpeg_scale(
    raw_w: u32,
    raw_h: u32,
    target_w: u32,
    target_h: u32,
) -> Option<JpegScale> {
    if raw_w == 0 || raw_h == 0 || target_w == 0 || target_h == 0 {
        return None;
    }
    for (denom, scale) in [
        (8u32, JpegScale::Eighth),
        (4u32, JpegScale::Quarter),
        (2u32, JpegScale::Half),
    ] {
        if raw_w.div_ceil(denom) >= target_w && raw_h.div_ceil(denom) >= target_h {
            return Some(scale);
        }
    }
    None
}

/// Decodes a JPEG at full native resolution and applies ICC + EXIF orientation.
pub(crate) fn decode_full_jpeg_oriented(
    bytes: &[u8],
    orientation: ExifOrientation,
    apply_icc: bool,
) -> Result<(u32, u32, Vec<u8>), LumenError> {
    let (raw_w, raw_h, raw_bgra, _has_alpha, _cs) = LumenDecoder::decode_jpeg_bgra(bytes, apply_icc)?;
    let (nw, nh, oriented) = apply_exif_orientation_bgra(raw_w, raw_h, raw_bgra, orientation);
    Ok((nw, nh, oriented))
}

/// Decodes a static non-JPEG raster at full native resolution and applies ICC + EXIF orientation.
pub(crate) fn decode_full_raster_oriented(
    format: ImageFormat,
    bytes: &[u8],
    orientation: ExifOrientation,
    apply_icc: bool,
) -> Result<(u32, u32, Vec<u8>, bool), LumenError> {
    let (raw_w, raw_h, raw_bgra, has_alpha) = match format {
        ImageFormat::Png => {
            let (w, h, b, a, _) = LumenDecoder::decode_png_bgra(bytes, apply_icc)?;
            (w, h, b, a)
        }
        ImageFormat::WebP => {
            let (w, h, b, a, _) = LumenDecoder::decode_webp_bgra(bytes, apply_icc)?;
            (w, h, b, a)
        }
        #[cfg(feature = "avif")]
        ImageFormat::Avif => {
            let (w, h, b, a, _) = crate::avif::decode_avif_bgra(
                bytes,
                apply_icc,
                &lumen_core::GenerationTracker::never_cancelled(),
            )?;
            (w, h, b, a)
        }
        #[cfg(feature = "jxl")]
        ImageFormat::Jxl => {
            let mut jxl = crate::jxl::decode_jxl_bgra(
                bytes,
                apply_icc,
                &lumen_core::GenerationTracker::never_cancelled(),
            )?;
            let first = Arc::unwrap_or_clone(jxl.frames.swap_remove(0).pixels);
            // jxl-oxide already applies container orientation.
            return Ok((jxl.width, jxl.height, first, jxl.has_alpha));
        }
        #[cfg(feature = "heif")]
        ImageFormat::Heif => {
            let (w, h, b, a, _) = crate::heif::decode_heif_bgra(
                bytes,
                apply_icc,
                &lumen_core::GenerationTracker::never_cancelled(),
            )?;
            // libheif already applies ISOBMFF irot/imir orientation transforms.
            return Ok((w, h, b, a));
        }
        ImageFormat::Hdr => {
            let (w, h, b, a, _) = crate::hdr::decode_hdr_bgra(bytes)?;
            return Ok((w, h, b, a));
        }
        ImageFormat::Exr => {
            let (w, h, b, a, _) = crate::hdr::decode_exr_bgra(bytes)?;
            return Ok((w, h, b, a));
        }
        _ => LumenDecoder::decode_fallback_bgra(bytes)?,
    };
    let (nw, nh, oriented) = apply_exif_orientation_bgra(raw_w, raw_h, raw_bgra, orientation);
    Ok((nw, nh, oriented, has_alpha))
}

fn should_use_lazy_raster(raw_w: u32, raw_h: u32, compressed_len: usize) -> bool {
    let Some(full_bytes) = (raw_w as usize)
        .checked_mul(raw_h as usize)
        .and_then(|p| p.checked_mul(4))
    else {
        return false;
    };
    full_bytes > LAZY_RASTER_THRESHOLD_BYTES && compressed_len < full_bytes / 2
}

#[allow(clippy::too_many_arguments)]
fn build_lazy_raster_asset(
    key: ImageKey,
    format: ImageFormat,
    compressed_bytes: Vec<u8>,
    native_width: u32,
    native_height: u32,
    orientation: ExifOrientation,
    has_alpha: bool,
    color_space: ColorSpaceInfo,
    apply_icc: bool,
    preview_width: u32,
    preview_height: u32,
    preview_bgra: Vec<u8>,
) -> DecodedAsset {
    let preview_arc = Arc::new(preview_bgra);
    let initial_frame = Some(DecodedFrame {
        width: preview_width,
        height: preview_height,
        format: PixelFormat::Bgra8,
        pixels: Arc::clone(&preview_arc),
        delay: None,
    });
    let source = Arc::new(LazyRasterTileSource::new(
        Arc::new(compressed_bytes),
        format,
        native_width,
        native_height,
        orientation,
        has_alpha,
        apply_icc,
        preview_width,
        preview_height,
        preview_arc,
    ));
    DecodedAsset {
        key,
        info: ProbeInfo {
            format,
            native_width,
            native_height,
            orientation,
            has_alpha,
            is_animated: false,
            color_space,
            is_raw_preview_available: false,
        },
        source,
        initial_frame,
    }
}

fn try_decode_lazy_png(
    req: &DecodeRequest,
    bytes: &[u8],
    cancel: &CancellationToken,
) -> Result<Option<DecodedAsset>, LumenError> {
    let Some((tw, th)) = req.target_viewport_px else {
        return Ok(None);
    };
    let options = DecoderOptions::new_fast().png_set_strip_to_8bit(true);
    let mut decoder = PngDecoder::new_with_options(Cursor::new(bytes), options);
    if decoder.decode_headers().is_err() {
        return Ok(None);
    }
    let Some((raw_w_usz, raw_h_usz)) = decoder.dimensions() else {
        return Ok(None);
    };
    let raw_w = raw_w_usz as u32;
    let raw_h = raw_h_usz as u32;
    if !should_use_lazy_raster(raw_w, raw_h, bytes.len()) {
        return Ok(None);
    }
    let Some(colorspace) = decoder.colorspace() else {
        return Ok(None);
    };
    if !matches!(colorspace, ColorSpace::RGB | ColorSpace::RGBA) {
        return Ok(None);
    }
    let icc = decoder.info().and_then(|i| i.icc_profile.clone());
    let orientation = if req.apply_exif_orientation {
        read_orientation(bytes)
    } else {
        ExifOrientation::Normal
    };
    let (native_width, native_height) = orientation.oriented_dimensions(raw_w, raw_h);
    let (fit_w, fit_h) = fit_within_bounds(native_width, native_height, tw, th);
    let (pre_w, pre_h) = if orientation.swaps_axes() {
        (fit_h.min(raw_w), fit_w.min(raw_h))
    } else {
        (fit_w.min(raw_w), fit_h.min(raw_h))
    };
    if pre_w >= raw_w && pre_h >= raw_h {
        return Ok(None);
    }
    if cancel.is_cancelled() {
        return Err(LumenError::Cancelled);
    }
    let Ok(raw) = decoder.decode_raw() else {
        return Ok(None);
    };
    if cancel.is_cancelled() {
        return Err(LumenError::Cancelled);
    }

    let (mut preview_bgra, has_alpha) = match colorspace {
        ColorSpace::RGB => {
            if raw.len() != raw_w_usz * raw_h_usz * 3 {
                return Ok(None);
            }
            let resized_rgb = resize_u8x3(raw_w, raw_h, &raw, pre_w, pre_h, true)?;
            drop(raw);
            (rgb_to_bgra(&resized_rgb), false)
        }
        ColorSpace::RGBA => {
            if raw.len() != raw_w_usz * raw_h_usz * 4 {
                return Ok(None);
            }
            let has_alpha = raw.as_chunks::<4>().0.iter().any(|p| p[3] < 255);
            let mut resized = resize_u8x4(raw_w, raw_h, &raw, pre_w, pre_h, true, has_alpha)?;
            drop(raw);
            swap_rb_in_place(&mut resized);
            (resized, has_alpha)
        }
        _ => return Ok(None),
    };

    if cancel.is_cancelled() {
        return Err(LumenError::Cancelled);
    }
    let color_space = apply_icc_if_needed(icc.as_deref(), &mut preview_bgra, req.apply_icc_to_srgb);
    let (pw, ph, oriented_preview) =
        apply_exif_orientation_bgra(pre_w, pre_h, preview_bgra, orientation);

    Ok(Some(build_lazy_raster_asset(
        req.key.clone(),
        ImageFormat::Png,
        bytes.to_vec(),
        native_width,
        native_height,
        orientation,
        has_alpha,
        color_space,
        req.apply_icc_to_srgb,
        pw,
        ph,
        oriented_preview,
    )))
}

fn try_decode_lazy_webp(
    req: &DecodeRequest,
    bytes: &[u8],
    cancel: &CancellationToken,
) -> Result<Option<DecodedAsset>, LumenError> {
    let Some((tw, th)) = req.target_viewport_px else {
        return Ok(None);
    };
    let Ok(mut decoder) = WebPDecoder::new(Cursor::new(bytes)) else {
        return Ok(None);
    };
    let (raw_w, raw_h) = decoder.dimensions();
    if !should_use_lazy_raster(raw_w, raw_h, bytes.len()) {
        return Ok(None);
    }
    let has_alpha = decoder.has_alpha();
    let icc = decoder.icc_profile().ok().flatten();
    let Some(buf_size) = decoder.output_buffer_size() else {
        return Ok(None);
    };
    let orientation = if req.apply_exif_orientation {
        read_orientation(bytes)
    } else {
        ExifOrientation::Normal
    };
    let (native_width, native_height) = orientation.oriented_dimensions(raw_w, raw_h);
    let (fit_w, fit_h) = fit_within_bounds(native_width, native_height, tw, th);
    let (pre_w, pre_h) = if orientation.swaps_axes() {
        (fit_h.min(raw_w), fit_w.min(raw_h))
    } else {
        (fit_w.min(raw_w), fit_h.min(raw_h))
    };
    if pre_w >= raw_w && pre_h >= raw_h {
        return Ok(None);
    }
    if cancel.is_cancelled() {
        return Err(LumenError::Cancelled);
    }
    let mut raw = vec![0u8; buf_size];
    if decoder.read_image(&mut raw).is_err() {
        return Ok(None);
    }
    if cancel.is_cancelled() {
        return Err(LumenError::Cancelled);
    }

    let expected_rgb = (raw_w as usize) * (raw_h as usize) * 3;
    let expected_rgba = (raw_w as usize) * (raw_h as usize) * 4;
    let mut preview_bgra = if !has_alpha && raw.len() == expected_rgb {
        let resized_rgb = resize_u8x3(raw_w, raw_h, &raw, pre_w, pre_h, true)?;
        drop(raw);
        rgb_to_bgra(&resized_rgb)
    } else if has_alpha && raw.len() == expected_rgba {
        let mut resized = resize_u8x4(raw_w, raw_h, &raw, pre_w, pre_h, true, true)?;
        drop(raw);
        swap_rb_in_place(&mut resized);
        resized
    } else {
        return Ok(None);
    };

    if cancel.is_cancelled() {
        return Err(LumenError::Cancelled);
    }
    let color_space = apply_icc_if_needed(icc.as_deref(), &mut preview_bgra, req.apply_icc_to_srgb);
    let (pw, ph, oriented_preview) =
        apply_exif_orientation_bgra(pre_w, pre_h, preview_bgra, orientation);

    Ok(Some(build_lazy_raster_asset(
        req.key.clone(),
        ImageFormat::WebP,
        bytes.to_vec(),
        native_width,
        native_height,
        orientation,
        has_alpha,
        color_space,
        req.apply_icc_to_srgb,
        pw,
        ph,
        oriented_preview,
    )))
}

/// Pure-Rust SIMD image decoder pipeline (JPEG, PNG/APNG, WebP, GIF, SVG, JXL, AVIF, RAW + fallbacks).
#[derive(Debug, Default, Clone, Copy)]
pub struct LumenDecoder;

impl LumenDecoder {
    pub fn new() -> Self {
        Self
    }

    /// Sniffs the container format from magic bytes, falling back to file extension.
    pub fn sniff_format(bytes: &[u8], path: &Path) -> ImageFormat {
        if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
            return ImageFormat::Jpeg;
        }
        if bytes.len() >= 8 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n" {
            return ImageFormat::Png;
        }
        if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
            return ImageFormat::WebP;
        }
        if bytes.len() >= 6 && (&bytes[0..6] == b"GIF87a" || &bytes[0..6] == b"GIF89a") {
            return ImageFormat::Gif;
        }
        // JPEG XL codestream or container signature.
        if (bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0x0A)
            || (bytes.len() >= 12
                && &bytes[0..12] == b"\x00\x00\x00\x0cJXL \r\n\x87\n")
        {
            return ImageFormat::Jxl;
        }
        // AVIF / HEIC / HEIF ISOBMFF ftyp brand check.
        if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
            let ftyp_size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
            let ftyp_end = ftyp_size.min(bytes.len()).min(64);
            let major = &bytes[8..12];
            let is_avif_brand = |b: &[u8]| b == b"avif" || b == b"avis";
            let is_heif_brand = |b: &[u8]| {
                matches!(
                    b,
                    b"heic" | b"heix" | b"hevc" | b"hevx" | b"heim" | b"heis" | b"hevm" | b"hevs"
                )
            };
            if is_avif_brand(major) {
                return ImageFormat::Avif;
            }
            if is_heif_brand(major) {
                return ImageFormat::Heif;
            }
            if major == b"mif1" || major == b"msf1" {
                let mut pos = 16;
                while pos + 4 <= ftyp_end {
                    let compat = &bytes[pos..pos + 4];
                    if is_avif_brand(compat) {
                        return ImageFormat::Avif;
                    }
                    if is_heif_brand(compat) {
                        return ImageFormat::Heif;
                    }
                    pos += 4;
                }
                if let Some(ext) = path.extension().and_then(|e| e.to_str())
                    && ext.eq_ignore_ascii_case("avif")
                {
                    return ImageFormat::Avif;
                }
                return ImageFormat::Heif;
            }
        }
        // SVG / SVGZ sniffing.
        if bytes.len() >= 2
            && bytes[0] == 0x1F
            && bytes[1] == 0x8B
            && let Some(ext) = path.extension().and_then(|e| e.to_str())
            && ext.eq_ignore_ascii_case("svgz")
        {
            return ImageFormat::Svg;
        }
        if looks_like_svg(bytes) {
            return ImageFormat::Svg;
        }
        // Check RAW extension before TIFF magic because CR2/NEF/ARW/DNG are TIFF-based containers!
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            let by_ext = ImageFormat::from_extension(ext);
            if by_ext == ImageFormat::Raw {
                return ImageFormat::Raw;
            }
        }
        if bytes.len() >= 4 && (&bytes[0..4] == b"II*\0" || &bytes[0..4] == b"MM\0*") {
            return ImageFormat::Tiff;
        }
        if bytes.len() >= 4 && bytes[0..4] == [0x76, 0x2F, 0x31, 0x01] {
            return ImageFormat::Exr;
        }
        if bytes.len() >= 6 && (bytes.starts_with(b"#?RADIANCE") || bytes.starts_with(b"#?RGBE")) {
            return ImageFormat::Hdr;
        }
        if bytes.len() >= 2 && &bytes[0..2] == b"BM" {
            return ImageFormat::Bmp;
        }
        if bytes.len() >= 4 && &bytes[0..4] == b"qoif" {
            return ImageFormat::Qoi;
        }
        if bytes.len() >= 4 && bytes[0..4] == [0, 0, 1, 0] {
            return ImageFormat::Ico;
        }

        path.extension()
            .and_then(|e| e.to_str())
            .map(ImageFormat::from_extension)
            .unwrap_or(ImageFormat::Other)
    }

    fn decode_jpeg_bgra(
        bytes: &[u8],
        apply_icc: bool,
    ) -> Result<(u32, u32, Vec<u8>, bool, ColorSpaceInfo), LumenError> {
        let options = DecoderOptions::new_fast().jpeg_set_out_colorspace(ColorSpace::BGRA);
        let mut decoder = JpegDecoder::new_with_options(Cursor::new(bytes), options);
        let mut pixels = decoder
            .decode()
            .map_err(|e| LumenError::Decode(format!("JPEG decode failed: {e}")))?;
        let icc = decoder.icc_profile();
        let (w, h) = decoder
            .dimensions()
            .ok_or_else(|| LumenError::Decode("JPEG missing dimensions".into()))?;
        let expected = w * h * 4;
        if pixels.len() != expected {
            let (fw, fh, fbgra, fa) = Self::decode_fallback_bgra(bytes)?;
            return Ok((fw, fh, fbgra, fa, ColorSpaceInfo::SRgb));
        }
        let cs = apply_icc_if_needed(icc.as_deref(), &mut pixels, apply_icc);
        Ok((w as u32, h as u32, pixels, false, cs))
    }

    fn decode_png_bgra(
        bytes: &[u8],
        apply_icc: bool,
    ) -> Result<(u32, u32, Vec<u8>, bool, ColorSpaceInfo), LumenError> {
        let header_options = DecoderOptions::new_fast().png_set_strip_to_8bit(true);
        let mut decoder = PngDecoder::new_with_options(Cursor::new(bytes), header_options);
        if decoder.decode_headers().is_err() {
            let (fw, fh, fbgra, fa) = Self::decode_fallback_bgra(bytes)?;
            return Ok((fw, fh, fbgra, fa, ColorSpaceInfo::SRgb));
        }
        let source_has_alpha = matches!(
            decoder.colorspace(),
            Some(ColorSpace::RGBA | ColorSpace::LumaA)
        );
        let icc = decoder.info().and_then(|i| i.icc_profile.clone());
        let Some((w, h)) = decoder.dimensions() else {
            let (fw, fh, fbgra, fa) = Self::decode_fallback_bgra(bytes)?;
            return Ok((fw, fh, fbgra, fa, ColorSpaceInfo::SRgb));
        };
        decoder.set_options(
            DecoderOptions::new_fast()
                .png_set_strip_to_8bit(true)
                .png_set_add_alpha_channel(true),
        );
        let Some(colorspace) = decoder.colorspace() else {
            let (fw, fh, fbgra, fa) = Self::decode_fallback_bgra(bytes)?;
            return Ok((fw, fh, fbgra, fa, ColorSpaceInfo::SRgb));
        };
        let Ok(raw) = decoder.decode_raw() else {
            let (fw, fh, fbgra, fa) = Self::decode_fallback_bgra(bytes)?;
            return Ok((fw, fh, fbgra, fa, ColorSpaceInfo::SRgb));
        };

        let mut bgra = match colorspace {
            ColorSpace::RGBA => rgba_vec_to_bgra(raw),
            ColorSpace::RGB => rgb_to_bgra(&raw),
            ColorSpace::LumaA => lumaa_to_bgra(&raw),
            ColorSpace::Luma => luma_to_bgra(&raw),
            _ => {
                let (fw, fh, fbgra, fa) = Self::decode_fallback_bgra(bytes)?;
                return Ok((fw, fh, fbgra, fa, ColorSpaceInfo::SRgb));
            }
        };
        if bgra.len() != w * h * 4 {
            let (fw, fh, fbgra, fa) = Self::decode_fallback_bgra(bytes)?;
            return Ok((fw, fh, fbgra, fa, ColorSpaceInfo::SRgb));
        }
        let cs = apply_icc_if_needed(icc.as_deref(), &mut bgra, apply_icc);
        let has_alpha =
            source_has_alpha && bgra.as_chunks::<4>().0.iter().any(|p| p[3] < 255);
        Ok((w as u32, h as u32, bgra, has_alpha, cs))
    }

    fn decode_webp_bgra(
        bytes: &[u8],
        apply_icc: bool,
    ) -> Result<(u32, u32, Vec<u8>, bool, ColorSpaceInfo), LumenError> {
        let mut decoder = WebPDecoder::new(Cursor::new(bytes))
            .map_err(|e| LumenError::Decode(format!("WebP init failed: {e}")))?;
        let (w, h) = decoder.dimensions();
        let has_alpha = decoder.has_alpha();
        let icc = decoder.icc_profile().ok().flatten();
        let Some(buf_size) = decoder.output_buffer_size() else {
            let (fw, fh, fbgra, fa) = Self::decode_fallback_bgra(bytes)?;
            return Ok((fw, fh, fbgra, fa, ColorSpaceInfo::SRgb));
        };
        let mut raw = vec![0u8; buf_size];
        if decoder.read_image(&mut raw).is_err() {
            let (fw, fh, fbgra, fa) = Self::decode_fallback_bgra(bytes)?;
            return Ok((fw, fh, fbgra, fa, ColorSpaceInfo::SRgb));
        }
        let mut bgra = if has_alpha {
            rgba_vec_to_bgra(raw)
        } else {
            rgb_to_bgra(&raw)
        };
        if bgra.len() != (w as usize) * (h as usize) * 4 {
            let (fw, fh, fbgra, fa) = Self::decode_fallback_bgra(bytes)?;
            return Ok((fw, fh, fbgra, fa, ColorSpaceInfo::SRgb));
        }
        let cs = apply_icc_if_needed(icc.as_deref(), &mut bgra, apply_icc);
        Ok((w, h, bgra, has_alpha, cs))
    }

    fn decode_fallback_bgra(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>, bool), LumenError> {
        let img = image::load_from_memory(bytes)
            .map_err(|e| LumenError::Decode(format!("image decode failed: {e}")))?;
        let has_alpha = img.color().has_alpha();
        let rgba = img.to_rgba8();
        let (w, h) = rgba.dimensions();
        let bgra = rgba_vec_to_bgra(rgba.into_raw());
        Ok((w, h, bgra, has_alpha))
    }

    /// Fast thumbnail decoding for the isolated `ThumbPool` (uses embedded preview for RAW
    /// and direct small rasterization for SVG).
    pub fn decode_thumbnail(
        &self,
        path: &Path,
        max_edge: u32,
        cancel: &CancellationToken,
    ) -> Result<DecodedFrame, LumenError> {
        let req = DecodeRequest {
            key: ImageKey::from_path_only(path.to_path_buf()),
            target_viewport_px: Some((max_edge, max_edge)),
            raw_mode: RawDecodeMode::FastEmbeddedPreview,
            apply_icc_to_srgb: true,
            apply_exif_orientation: true,
        };
        let asset = self.decode(&req, cancel)?;
        if let Some(frame) = asset.initial_frame {
            return Ok(frame);
        }
        let (nw, nh) = asset.source.native_size();
        let (tw, th) = fit_within_bounds(nw, nh, max_edge, max_edge);
        asset
            .source
            .render_viewport_frame(tw, th, TransformState::default(), false)
    }

    /// Encodes the full transformed source image (with optional markup annotations) as PNG bytes.
    pub fn encode_png_bytes(
        &self,
        source: &dyn TileSource,
        transform: TransformState,
        annotations: &[AnnotationItem],
    ) -> Result<Vec<u8>, LumenError> {
        let (nw, nh) = source.native_size();
        let (ew, eh) = transform.effective_size(nw, nh);
        let full = source.render_viewport_frame(ew, eh, transform, true)?;
        let (fw, fh) = (full.width, full.height);
        let mut rgba = Arc::unwrap_or_clone(full.pixels);
        swap_rb_in_place(&mut rgba);
        apply_annotations_rgba(&mut rgba, fw, fh, annotations);
        let mut out = Vec::new();
        PngEncoder::new(&mut out)
            .write_image(&rgba, fw, fh, ExtendedColorType::Rgba8)
            .map_err(|e| LumenError::Export(format!("PNG encode failed: {e}")))?;
        Ok(out)
    }

    /// Exports a single animation frame (or TIFF page) as a sibling PNG file.
    pub fn export_animation_frame(
        &self,
        source: &dyn TileSource,
        frame_index: usize,
        transform: TransformState,
        orig_path: &Path,
    ) -> Result<PathBuf, LumenError> {
        let frames = source.animation_frames();
        let frame_bgra = if let Some(list) = frames
            && !list.is_empty()
        {
            let f = &list[frame_index.min(list.len() - 1)];
            let (nw, nh) = (f.width, f.height);
            let temp = RasterTileSource::new(nw, nh, (*f.pixels).clone());
            let (ew, eh) = transform.effective_size(nw, nh);
            temp.render_viewport_frame(ew, eh, transform, true)?
        } else {
            let (nw, nh) = source.native_size();
            let (ew, eh) = transform.effective_size(nw, nh);
            source.render_viewport_frame(ew, eh, transform, true)?
        };
        let (w, h) = (frame_bgra.width, frame_bgra.height);
        let mut rgba = Arc::unwrap_or_clone(frame_bgra.pixels);
        swap_rb_in_place(&mut rgba);

        let parent = orig_path.parent().unwrap_or_else(|| Path::new("."));
        let stem = orig_path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("frame");
        let mut out_path = parent.join(format!("{stem}_frame{:03}.png", frame_index + 1));
        let mut n = 2usize;
        while out_path.exists() && n < 10_000 {
            out_path = parent.join(format!("{stem}_frame{:03}_{n}.png", frame_index + 1));
            n += 1;
        }
        let mut file = fs::File::create(&out_path).map_err(|e| LumenError::io(&out_path, e))?;
        PngEncoder::new(&mut file)
            .write_image(&rgba, w, h, ExtendedColorType::Rgba8)
            .map_err(|e| LumenError::Export(format!("frame PNG export failed: {e}")))?;
        Ok(out_path)
    }

    /// Losslessly rotates/flips a JPEG on disk by composing its EXIF Orientation tag (`0x0112`)
    /// and writing atomically via a temporary sibling file.
    pub fn save_lossless_jpeg_orientation(
        path: &Path,
        transform: TransformState,
    ) -> Result<ExifOrientation, LumenError> {
        let bytes = fs::read(path).map_err(|e| LumenError::io(path, e))?;
        let orig = read_orientation(&bytes);
        let composed = orig.compose(transform);
        let patched = patch_jpeg_exif_orientation(&bytes, composed)?;

        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let tmp_name = format!(
            ".{}.lumen_tmp_{}",
            path.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("image.jpg"),
            std::process::id()
        );
        let tmp_path = parent.join(tmp_name);
        if let Ok(meta) = fs::metadata(path) {
            fs::write(&tmp_path, &patched).map_err(|e| LumenError::io(&tmp_path, e))?;
            let _ = fs::set_permissions(&tmp_path, meta.permissions());
        } else {
            fs::write(&tmp_path, &patched).map_err(|e| LumenError::io(&tmp_path, e))?;
        }
        if let Err(e) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(LumenError::io(path, e));
        }
        Ok(composed)
    }

    /// Renders and encodes the transformed image as a high-quality RGB JPEG (alpha composited
    /// over white, longest edge capped at 4800 px) ready for embedding in a print PDF.
    pub fn encode_print_jpeg_bytes(
        &self,
        source: &dyn TileSource,
        transform: TransformState,
    ) -> Result<(Vec<u8>, u32, u32), LumenError> {
        let (nw, nh) = source.native_size();
        let (ew, eh) = transform.effective_size(nw, nh);
        let (target_w, target_h) = fit_within_bounds(ew, eh, 4800, 4800);
        let frame = source.render_viewport_frame(target_w, target_h, transform, true)?;
        let (w, h) = (frame.width, frame.height);
        let mut rgb = vec![0u8; (w as usize) * (h as usize) * 3];
        for (dst, px) in rgb
            .as_chunks_mut::<3>()
            .0
            .iter_mut()
            .zip(frame.pixels.as_chunks::<4>().0)
        {
            let a = px[3] as u32;
            let inv = 255 - a;
            let r = ((px[2] as u32 * a + 255 * inv + 127) / 255) as u8;
            let g = ((px[1] as u32 * a + 255 * inv + 127) / 255) as u8;
            let b = ((px[0] as u32 * a + 255 * inv + 127) / 255) as u8;
            *dst = [r, g, b];
        }
        let mut out = Vec::new();
        JpegEncoder::new_with_quality(&mut out, 95)
            .encode(&rgb, w, h, ColorType::Rgb8.into())
            .map_err(|e| LumenError::Export(format!("Print JPEG encode failed: {e}")))?;
        Ok((out, w, h))
    }

    /// Generates a non-colliding sibling path for non-destructive crop/copy export.
    pub fn non_destructive_export_path(
        original: &Path,
        format: ExportFormat,
        is_crop: bool,
    ) -> PathBuf {
        let parent = original.parent().unwrap_or_else(|| Path::new("."));
        let stem = original
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("image");
        let ext = match format {
            ExportFormat::Png => "png",
            ExportFormat::Jpeg => "jpg",
            ExportFormat::WebP => "webp",
        };
        let suffix = if is_crop { "crop" } else { "copy" };
        let first = parent.join(format!("{stem}_{suffix}.{ext}"));
        if first != original && !first.exists() {
            return first;
        }
        for n in 2..10_000 {
            let candidate = parent.join(format!("{stem}_{suffix}_{n}.{ext}"));
            if candidate != original && !candidate.exists() {
                return candidate;
            }
        }
        parent.join(format!("{stem}_{suffix}_export.{ext}"))
    }
}

fn looks_like_svg(bytes: &[u8]) -> bool {
    let sample_len = bytes.len().min(1024);
    let sample = &bytes[..sample_len];
    let trimmed = sample.trim_ascii_start();
    let lower = String::from_utf8_lossy(trimmed).to_ascii_lowercase();
    lower.starts_with("<svg")
        || (lower.starts_with("<?xml") && lower.contains("<svg"))
        || (lower.starts_with("<!doctype svg"))
}

fn webp_is_animated(bytes: &[u8]) -> bool {
    WebPDecoder::new(Cursor::new(bytes))
        .map(|d| d.is_animated() && d.num_frames() > 1)
        .unwrap_or(false)
}

impl ImageDecoder for LumenDecoder {
    #[allow(clippy::match_like_matches_macro)]
    fn supports_extension(&self, ext: &str) -> bool {
        match ImageFormat::from_extension(ext) {
            ImageFormat::Svg => cfg!(feature = "svg"),
            ImageFormat::Jxl => cfg!(feature = "jxl"),
            ImageFormat::Avif => cfg!(feature = "avif"),
            ImageFormat::Heif => cfg!(feature = "heif"),
            ImageFormat::Raw => cfg!(feature = "raw"),
            ImageFormat::Other => false,
            _ => true,
        }
    }

    fn probe(&self, path: &Path) -> Result<ProbeInfo, LumenError> {
        let bytes = fs::read(path).map_err(|e| LumenError::io(path, e))?;
        let format = Self::sniff_format(&bytes, path);
        match format {
            ImageFormat::Svg => {
                #[cfg(feature = "svg")]
                {
                    let src = crate::svg::SvgTileSource::from_bytes(&bytes)?;
                    let (w, h) = src.base_size();
                    Ok(ProbeInfo {
                        format,
                        native_width: w,
                        native_height: h,
                        orientation: ExifOrientation::Normal,
                        has_alpha: true,
                        is_animated: false,
                        color_space: ColorSpaceInfo::SRgb,
                        is_raw_preview_available: false,
                    })
                }
                #[cfg(not(feature = "svg"))]
                {
                    Err(LumenError::UnsupportedFormat("SVG support not enabled".into()))
                }
            }
            _ => {
                let orientation = read_orientation(&bytes);
                let (nw, nh) = image::ImageReader::new(Cursor::new(&bytes))
                    .with_guessed_format()
                    .map_err(|e| LumenError::Decode(e.to_string()))?
                    .into_dimensions()
                    .map_err(|e| LumenError::Decode(e.to_string()))?;
                let (native_width, native_height) = orientation.oriented_dimensions(nw, nh);
                Ok(ProbeInfo {
                    format,
                    native_width,
                    native_height,
                    orientation,
                    has_alpha: matches!(
                        format,
                        ImageFormat::Png | ImageFormat::WebP | ImageFormat::Gif | ImageFormat::Ico
                    ),
                    is_animated: (format == ImageFormat::Png && png_is_apng(&bytes))
                        || (format == ImageFormat::WebP && webp_is_animated(&bytes)),
                    color_space: ColorSpaceInfo::SRgb,
                    is_raw_preview_available: false,
                })
            }
        }
    }

    fn decode(
        &self,
        req: &DecodeRequest,
        cancel: &CancellationToken,
    ) -> Result<DecodedAsset, LumenError> {
        if cancel.is_cancelled() {
            return Err(LumenError::Cancelled);
        }

        let bytes = fs::read(&req.key.path).map_err(|e| LumenError::io(&req.key.path, e))?;
        if cancel.is_cancelled() {
            return Err(LumenError::Cancelled);
        }

        let format = Self::sniff_format(&bytes, &req.key.path);

        // Vector SVG fast path (retains Arc<usvg::Tree> for infinite zoom).
        if format == ImageFormat::Svg {
            #[cfg(feature = "svg")]
            {
                let source = Arc::new(crate::svg::SvgTileSource::from_bytes(&bytes)?);
                let (native_width, native_height) = source.base_size();
                let initial_frame = if let Some((tw, th)) = req.target_viewport_px {
                    Some(source.render_viewport_frame(
                        tw,
                        th,
                        TransformState::default(),
                        true,
                    )?)
                } else {
                    None
                };
                return Ok(DecodedAsset {
                    key: req.key.clone(),
                    info: ProbeInfo {
                        format,
                        native_width,
                        native_height,
                        orientation: ExifOrientation::Normal,
                        has_alpha: true,
                        is_animated: false,
                        color_space: ColorSpaceInfo::SRgb,
                        is_raw_preview_available: false,
                    },
                    source,
                    initial_frame,
                });
            }
            #[cfg(not(feature = "svg"))]
            {
                return Err(LumenError::UnsupportedFormat("SVG codec feature disabled".into()));
            }
        }

        // Fast JPEG path: decode headers once, skip EXIF parser if absent, and use
        // reduced-IDCT scaling wrapped in `LazyJpegTileSource` when viewport-bounded.
        if format == ImageFormat::Jpeg {
            let options = DecoderOptions::new_fast().jpeg_set_out_colorspace(ColorSpace::BGRA);
            let mut decoder = JpegDecoder::new_with_options(Cursor::new(&bytes), options);
            decoder.set_cancel(ZuneCancel(cancel.clone()));
            let hdr_res = decoder.decode_headers();
            if let Err(JpegDecodeErrors::Cancelled) = hdr_res {
                return Err(LumenError::Cancelled);
            }
            if hdr_res.is_ok()
                && let Some((raw_w_usz, raw_h_usz)) = decoder.dimensions()
            {
                let raw_w = raw_w_usz as u32;
                let raw_h = raw_h_usz as u32;
                let has_exif = decoder.exif().is_some();
                let orientation = if req.apply_exif_orientation && has_exif {
                    read_orientation(&bytes)
                } else {
                    ExifOrientation::Normal
                };
                let (native_width, native_height) = orientation.oriented_dimensions(raw_w, raw_h);
                if let Some((tw, th)) = req.target_viewport_px {
                    let (fit_w, fit_h) = fit_within_bounds(native_width, native_height, tw, th);
                    let (coded_w, coded_h) = if orientation.swaps_axes() {
                        (fit_h, fit_w)
                    } else {
                        (fit_w, fit_h)
                    };
                    if let Some(scale) = choose_jpeg_scale(raw_w, raw_h, coded_w, coded_h)
                        && let Some((sw, sh)) = decoder.scaled_dimensions(scale)
                        && let Some(buf_len) = decoder.scaled_output_buffer_size(scale)
                    {
                        let mut scaled_pixels = vec![0u8; buf_len];
                        match decoder.decode_scaled_into(scale, &mut scaled_pixels) {
                            Ok(()) => {
                                if cancel.is_cancelled() {
                                    return Err(LumenError::Cancelled);
                                }
                                let icc = decoder.icc_profile();
                                let color_space = apply_icc_if_needed(
                                    icc.as_deref(),
                                    &mut scaled_pixels,
                                    req.apply_icc_to_srgb,
                                );
                                let (pw, ph, oriented_preview) = apply_exif_orientation_bgra(
                                    sw as u32,
                                    sh as u32,
                                    scaled_pixels,
                                    orientation,
                                );
                                let source = Arc::new(LazyJpegTileSource::new(
                                    Arc::new(bytes),
                                    native_width,
                                    native_height,
                                    orientation,
                                    req.apply_icc_to_srgb,
                                    pw,
                                    ph,
                                    oriented_preview,
                                ));
                                let initial_frame =
                                    make_initial_frame(source.as_ref(), req.target_viewport_px)?;
                                if cancel.is_cancelled() {
                                    return Err(LumenError::Cancelled);
                                }
                                return Ok(DecodedAsset {
                                    key: req.key.clone(),
                                    info: ProbeInfo {
                                        format,
                                        native_width,
                                        native_height,
                                        orientation,
                                        has_alpha: false,
                                        is_animated: false,
                                        color_space,
                                        is_raw_preview_available: false,
                                    },
                                    source,
                                    initial_frame,
                                });
                            }
                            Err(JpegDecodeErrors::Cancelled) => {
                                return Err(LumenError::Cancelled);
                            }
                            Err(_) => {
                                // Fall through to full JPEG decode for exotic streams.
                            }
                        }
                    }
                }
                if cancel.is_cancelled() {
                    return Err(LumenError::Cancelled);
                }
                let mut pixels = match decoder.decode() {
                    Ok(p) => p,
                    Err(JpegDecodeErrors::Cancelled) => return Err(LumenError::Cancelled),
                    Err(e) => {
                        return Err(LumenError::Decode(format!("JPEG decode failed: {e}")));
                    }
                };
                if pixels.len() != raw_w_usz * raw_h_usz * 4 {
                    let (fw, fh, fbgra, fa) = Self::decode_fallback_bgra(&bytes)?;
                    let (nw, nh, oriented) =
                        apply_exif_orientation_bgra(fw, fh, fbgra, orientation);
                    let source = Arc::new(RasterTileSource::with_alpha(nw, nh, oriented, fa));
                    let initial_frame =
                        make_initial_frame(source.as_ref(), req.target_viewport_px)?;
                    return Ok(DecodedAsset {
                        key: req.key.clone(),
                        info: ProbeInfo {
                            format,
                            native_width: nw,
                            native_height: nh,
                            orientation,
                            has_alpha: fa,
                            is_animated: false,
                            color_space: ColorSpaceInfo::SRgb,
                            is_raw_preview_available: false,
                        },
                        source,
                        initial_frame,
                    });
                }
                let icc = decoder.icc_profile();
                let color_space =
                    apply_icc_if_needed(icc.as_deref(), &mut pixels, req.apply_icc_to_srgb);
                let (nw, nh, oriented) =
                    apply_exif_orientation_bgra(raw_w, raw_h, pixels, orientation);
                let source = Arc::new(RasterTileSource::with_alpha(nw, nh, oriented, false));
                let initial_frame = make_initial_frame(source.as_ref(), req.target_viewport_px)?;
                if cancel.is_cancelled() {
                    return Err(LumenError::Cancelled);
                }
                return Ok(DecodedAsset {
                    key: req.key.clone(),
                    info: ProbeInfo {
                        format,
                        native_width: nw,
                        native_height: nh,
                        orientation,
                        has_alpha: false,
                        is_animated: false,
                        color_space,
                        is_raw_preview_available: false,
                    },
                    source,
                    initial_frame,
                });
            }
        }

        // Animated GIF path.
        if format == ImageFormat::Gif {
            let mut anim = decode_gif_bgra(&bytes, cancel)?;
            let is_animated = anim.frames.len() > 1;
            let source: Arc<dyn TileSource> = if is_animated {
                Arc::new(AnimatedTileSource::with_alpha(
                    anim.width,
                    anim.height,
                    anim.frames,
                    anim.has_alpha,
                ))
            } else {
                let first = Arc::unwrap_or_clone(anim.frames.swap_remove(0).pixels);
                Arc::new(RasterTileSource::with_alpha(
                    anim.width,
                    anim.height,
                    first,
                    anim.has_alpha,
                ))
            };
            let initial_frame = make_initial_frame(source.as_ref(), req.target_viewport_px)?;
            return Ok(DecodedAsset {
                key: req.key.clone(),
                info: ProbeInfo {
                    format,
                    native_width: anim.width,
                    native_height: anim.height,
                    orientation: ExifOrientation::Normal,
                    has_alpha: anim.has_alpha,
                    is_animated,
                    color_space: anim.color_space,
                    is_raw_preview_available: false,
                },
                source,
                initial_frame,
            });
        }

        // Animated PNG (APNG) path.
        if format == ImageFormat::Png && png_is_apng(&bytes) {
            let mut anim = decode_apng_bgra(&bytes, req.apply_icc_to_srgb, cancel)?;
            let is_animated = anim.frames.len() > 1;
            let source: Arc<dyn TileSource> = if is_animated {
                Arc::new(AnimatedTileSource::with_alpha(
                    anim.width,
                    anim.height,
                    anim.frames,
                    anim.has_alpha,
                ))
            } else {
                let first = Arc::unwrap_or_clone(anim.frames.swap_remove(0).pixels);
                Arc::new(RasterTileSource::with_alpha(
                    anim.width,
                    anim.height,
                    first,
                    anim.has_alpha,
                ))
            };
            let initial_frame = make_initial_frame(source.as_ref(), req.target_viewport_px)?;
            return Ok(DecodedAsset {
                key: req.key.clone(),
                info: ProbeInfo {
                    format,
                    native_width: anim.width,
                    native_height: anim.height,
                    orientation: ExifOrientation::Normal,
                    has_alpha: anim.has_alpha,
                    is_animated,
                    color_space: anim.color_space,
                    is_raw_preview_available: false,
                },
                source,
                initial_frame,
            });
        }

        // Multi-page TIFF path (manual page stepping via delay=ZERO).
        if format == ImageFormat::Tiff
            && let Some(anim) = decode_multipage_tiff_bgra(&bytes, cancel)?
        {
            let source: Arc<dyn TileSource> = Arc::new(AnimatedTileSource::with_alpha(
                anim.width,
                anim.height,
                anim.frames,
                anim.has_alpha,
            ));
            let initial_frame = make_initial_frame(source.as_ref(), req.target_viewport_px)?;
            return Ok(DecodedAsset {
                key: req.key.clone(),
                info: ProbeInfo {
                    format,
                    native_width: anim.width,
                    native_height: anim.height,
                    orientation: ExifOrientation::Normal,
                    has_alpha: anim.has_alpha,
                    is_animated: true,
                    color_space: anim.color_space,
                    is_raw_preview_available: false,
                },
                source,
                initial_frame,
            });
        }

        // Radiance HDR & OpenEXR paths (ACES filmic tone-mapped to sRGB BGRA8).
        if format == ImageFormat::Hdr || format == ImageFormat::Exr {
            let (w, h, bgra, has_alpha, color_space) = if format == ImageFormat::Hdr {
                decode_hdr_bgra(&bytes)?
            } else {
                decode_exr_bgra(&bytes)?
            };
            let source: Arc<dyn TileSource> =
                Arc::new(RasterTileSource::with_alpha(w, h, bgra, has_alpha));
            let initial_frame = make_initial_frame(source.as_ref(), req.target_viewport_px)?;
            return Ok(DecodedAsset {
                key: req.key.clone(),
                info: ProbeInfo {
                    format,
                    native_width: w,
                    native_height: h,
                    orientation: ExifOrientation::Normal,
                    has_alpha,
                    is_animated: false,
                    color_space,
                    is_raw_preview_available: false,
                },
                source,
                initial_frame,
            });
        }

        // Animated WebP path.
        if format == ImageFormat::WebP && webp_is_animated(&bytes) {
            let mut anim = decode_webp_animated_bgra(&bytes, req.apply_icc_to_srgb, cancel)?;
            let is_animated = anim.frames.len() > 1;
            let source: Arc<dyn TileSource> = if is_animated {
                Arc::new(AnimatedTileSource::with_alpha(
                    anim.width,
                    anim.height,
                    anim.frames,
                    anim.has_alpha,
                ))
            } else {
                let first = Arc::unwrap_or_clone(anim.frames.swap_remove(0).pixels);
                Arc::new(RasterTileSource::with_alpha(
                    anim.width,
                    anim.height,
                    first,
                    anim.has_alpha,
                ))
            };
            let initial_frame = make_initial_frame(source.as_ref(), req.target_viewport_px)?;
            return Ok(DecodedAsset {
                key: req.key.clone(),
                info: ProbeInfo {
                    format,
                    native_width: anim.width,
                    native_height: anim.height,
                    orientation: ExifOrientation::Normal,
                    has_alpha: anim.has_alpha,
                    is_animated,
                    color_space: anim.color_space,
                    is_raw_preview_available: false,
                },
                source,
                initial_frame,
            });
        }

        // JPEG XL path (orientation already applied by jxl-oxide).
        if format == ImageFormat::Jxl {
            #[cfg(feature = "jxl")]
            {
                let mut jxl = crate::jxl::decode_jxl_bgra(&bytes, req.apply_icc_to_srgb, cancel)?;
                let is_animated = jxl.frames.len() > 1;
                if !is_animated
                    && let Some((tw, th)) = req.target_viewport_px
                    && should_use_lazy_raster(jxl.width, jxl.height, bytes.len())
                {
                    let (fit_w, fit_h) = fit_within_bounds(jxl.width, jxl.height, tw, th);
                    let first = Arc::unwrap_or_clone(jxl.frames.swap_remove(0).pixels);
                    let preview = resize_u8x4(
                        jxl.width,
                        jxl.height,
                        &first,
                        fit_w,
                        fit_h,
                        true,
                        jxl.has_alpha,
                    )?;
                    drop(first);
                    return Ok(build_lazy_raster_asset(
                        req.key.clone(),
                        format,
                        bytes,
                        jxl.width,
                        jxl.height,
                        ExifOrientation::Normal,
                        jxl.has_alpha,
                        jxl.color_space,
                        req.apply_icc_to_srgb,
                        fit_w,
                        fit_h,
                        preview,
                    ));
                }
                let source: Arc<dyn TileSource> = if is_animated {
                    Arc::new(AnimatedTileSource::with_alpha(
                        jxl.width,
                        jxl.height,
                        jxl.frames,
                        jxl.has_alpha,
                    ))
                } else {
                    let first = Arc::unwrap_or_clone(jxl.frames.swap_remove(0).pixels);
                    Arc::new(RasterTileSource::with_alpha(
                        jxl.width,
                        jxl.height,
                        first,
                        jxl.has_alpha,
                    ))
                };
                let initial_frame = make_initial_frame(source.as_ref(), req.target_viewport_px)?;
                return Ok(DecodedAsset {
                    key: req.key.clone(),
                    info: ProbeInfo {
                        format,
                        native_width: jxl.width,
                        native_height: jxl.height,
                        orientation: ExifOrientation::Normal,
                        has_alpha: jxl.has_alpha,
                        is_animated,
                        color_space: jxl.color_space,
                        is_raw_preview_available: false,
                    },
                    source,
                    initial_frame,
                });
            }
            #[cfg(not(feature = "jxl"))]
            {
                return Err(LumenError::UnsupportedFormat("JXL codec feature disabled".into()));
            }
        }

        // AVIF path.
        if format == ImageFormat::Avif {
            #[cfg(feature = "avif")]
            {
                let (rw, rh, rbgra, has_alpha, color_space) =
                    crate::avif::decode_avif_bgra(&bytes, req.apply_icc_to_srgb, cancel)?;
                let orientation = if req.apply_exif_orientation {
                    read_orientation(&bytes)
                } else {
                    ExifOrientation::Normal
                };
                let (nw, nh, oriented) =
                    apply_exif_orientation_bgra(rw, rh, rbgra, orientation);
                if let Some((tw, th)) = req.target_viewport_px
                    && should_use_lazy_raster(nw, nh, bytes.len())
                {
                    let (fit_w, fit_h) = fit_within_bounds(nw, nh, tw, th);
                    let preview =
                        resize_u8x4(nw, nh, &oriented, fit_w, fit_h, true, has_alpha)?;
                    drop(oriented);
                    return Ok(build_lazy_raster_asset(
                        req.key.clone(),
                        format,
                        bytes,
                        nw,
                        nh,
                        orientation,
                        has_alpha,
                        color_space,
                        req.apply_icc_to_srgb,
                        fit_w,
                        fit_h,
                        preview,
                    ));
                }
                let source = Arc::new(RasterTileSource::with_alpha(nw, nh, oriented, has_alpha));
                let initial_frame = make_initial_frame(source.as_ref(), req.target_viewport_px)?;
                return Ok(DecodedAsset {
                    key: req.key.clone(),
                    info: ProbeInfo {
                        format,
                        native_width: nw,
                        native_height: nh,
                        orientation,
                        has_alpha,
                        is_animated: false,
                        color_space,
                        is_raw_preview_available: false,
                    },
                    source,
                    initial_frame,
                });
            }
            #[cfg(not(feature = "avif"))]
            {
                return Err(LumenError::UnsupportedFormat("AVIF codec feature disabled".into()));
            }
        }

        // HEIC / HEIF path via lazy runtime `libheif.so.1` (orientation applied by libheif).
        if format == ImageFormat::Heif {
            #[cfg(feature = "heif")]
            {
                let (nw, nh, bgra, has_alpha, color_space) =
                    crate::heif::decode_heif_bgra(&bytes, req.apply_icc_to_srgb, cancel)?;
                if let Some((tw, th)) = req.target_viewport_px
                    && should_use_lazy_raster(nw, nh, bytes.len())
                {
                    let (fit_w, fit_h) = fit_within_bounds(nw, nh, tw, th);
                    let preview = resize_u8x4(nw, nh, &bgra, fit_w, fit_h, true, has_alpha)?;
                    drop(bgra);
                    return Ok(build_lazy_raster_asset(
                        req.key.clone(),
                        format,
                        bytes,
                        nw,
                        nh,
                        ExifOrientation::Normal,
                        has_alpha,
                        color_space,
                        req.apply_icc_to_srgb,
                        fit_w,
                        fit_h,
                        preview,
                    ));
                }
                let source = Arc::new(RasterTileSource::with_alpha(nw, nh, bgra, has_alpha));
                let initial_frame = make_initial_frame(source.as_ref(), req.target_viewport_px)?;
                return Ok(DecodedAsset {
                    key: req.key.clone(),
                    info: ProbeInfo {
                        format,
                        native_width: nw,
                        native_height: nh,
                        orientation: ExifOrientation::Normal,
                        has_alpha,
                        is_animated: false,
                        color_space,
                        is_raw_preview_available: false,
                    },
                    source,
                    initial_frame,
                });
            }
            #[cfg(not(feature = "heif"))]
            {
                return Err(LumenError::UnsupportedFormat("HEIF codec feature disabled".into()));
            }
        }

        // Camera RAW path (fast embedded JPEG preview or full demosaic).
        if format == ImageFormat::Raw {
            #[cfg(feature = "raw")]
            {
                let raw = crate::raw::decode_raw_bgra(
                    &bytes,
                    req.raw_mode,
                    req.apply_exif_orientation,
                    cancel,
                )?;
                let source = Arc::new(RasterTileSource::with_alpha(
                    raw.width,
                    raw.height,
                    raw.bgra,
                    false,
                ));
                let initial_frame = make_initial_frame(source.as_ref(), req.target_viewport_px)?;
                return Ok(DecodedAsset {
                    key: req.key.clone(),
                    info: ProbeInfo {
                        format,
                        native_width: raw.width,
                        native_height: raw.height,
                        orientation: raw.orientation,
                        has_alpha: false,
                        is_animated: false,
                        color_space: raw.color_space,
                        is_raw_preview_available: raw.is_preview,
                    },
                    source,
                    initial_frame,
                });
            }
            #[cfg(not(feature = "raw"))]
            {
                return Err(LumenError::UnsupportedFormat("RAW codec feature disabled".into()));
            }
        }

        // Fast lazy viewport-direct paths for large static PNG / WebP (> 16 MiB uncompressed).
        if format == ImageFormat::Png
            && let Some(asset) = try_decode_lazy_png(req, &bytes, cancel)?
        {
            return Ok(asset);
        }
        if format == ImageFormat::WebP
            && let Some(asset) = try_decode_lazy_webp(req, &bytes, cancel)?
        {
            return Ok(asset);
        }

        // Static raster fast path (JPEG fallback / PNG / WebP / BMP / ICO / TIFF / QOI / TGA).
        let orientation = if req.apply_exif_orientation
            && matches!(
                format,
                ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP | ImageFormat::Tiff
            )
        {
            read_orientation(&bytes)
        } else {
            ExifOrientation::Normal
        };

        let (raw_w, raw_h, raw_bgra, has_alpha, color_space) = match format {
            ImageFormat::Jpeg => Self::decode_jpeg_bgra(&bytes, req.apply_icc_to_srgb)?,
            ImageFormat::Png => Self::decode_png_bgra(&bytes, req.apply_icc_to_srgb)?,
            ImageFormat::WebP => Self::decode_webp_bgra(&bytes, req.apply_icc_to_srgb)?,
            _ => {
                let (w, h, b, a) = Self::decode_fallback_bgra(&bytes)?;
                (w, h, b, a, ColorSpaceInfo::SRgb)
            }
        };

        if cancel.is_cancelled() {
            return Err(LumenError::Cancelled);
        }

        let (native_width, native_height, oriented_bgra) =
            apply_exif_orientation_bgra(raw_w, raw_h, raw_bgra, orientation);

        if cancel.is_cancelled() {
            return Err(LumenError::Cancelled);
        }

        if format != ImageFormat::Jpeg
            && let Some((tw, th)) = req.target_viewport_px
            && should_use_lazy_raster(native_width, native_height, bytes.len())
        {
            let (fit_w, fit_h) = fit_within_bounds(native_width, native_height, tw, th);
            let preview = resize_u8x4(
                native_width,
                native_height,
                &oriented_bgra,
                fit_w,
                fit_h,
                true,
                has_alpha,
            )?;
            drop(oriented_bgra);
            if cancel.is_cancelled() {
                return Err(LumenError::Cancelled);
            }
            return Ok(build_lazy_raster_asset(
                req.key.clone(),
                format,
                bytes,
                native_width,
                native_height,
                orientation,
                has_alpha,
                color_space,
                req.apply_icc_to_srgb,
                fit_w,
                fit_h,
                preview,
            ));
        }

        let source = Arc::new(RasterTileSource::with_alpha(
            native_width,
            native_height,
            oriented_bgra,
            has_alpha,
        ));
        let initial_frame = make_initial_frame(source.as_ref(), req.target_viewport_px)?;

        if cancel.is_cancelled() {
            return Err(LumenError::Cancelled);
        }

        Ok(DecodedAsset {
            key: req.key.clone(),
            info: ProbeInfo {
                format,
                native_width,
                native_height,
                orientation,
                has_alpha,
                is_animated: false,
                color_space,
                is_raw_preview_available: false,
            },
            source,
            initial_frame,
        })
    }

    fn extract_exif(&self, path: &Path) -> Result<ExifMetadata, LumenError> {
        let meta = fs::metadata(path).map_err(|e| LumenError::io(path, e))?;
        let bytes = fs::read(path).map_err(|e| LumenError::io(path, e))?;
        let dims = image::ImageReader::new(Cursor::new(&bytes))
            .with_guessed_format()
            .ok()
            .and_then(|r| r.into_dimensions().ok())
            .unwrap_or((0, 0));
        Ok(parse_exif(&bytes, dims, meta.len()))
    }

    fn compute_histogram(&self, source: &dyn TileSource) -> HistogramData {
        let (w, h) = source.native_size();
        let (sw, sh) = if w.max(h) > 1024 {
            fit_within_bounds(w, h, 1024, 1024)
        } else {
            (w.max(1), h.max(1))
        };
        let Ok(frame) = source.render_viewport_frame(sw, sh, TransformState::default(), false)
        else {
            return HistogramData::default();
        };

        let mut hist = HistogramData::default();
        for px in frame.pixels.as_chunks::<4>().0 {
            let (b, g, r) = (px[0], px[1], px[2]);
            hist.red[r as usize] += 1;
            hist.green[g as usize] += 1;
            hist.blue[b as usize] += 1;
            let y = ((r as u32 * 54 + g as u32 * 183 + b as u32 * 19) >> 8) as usize;
            hist.luma[y.min(255)] += 1;
        }
        hist.max_count = hist
            .red
            .iter()
            .chain(hist.green.iter())
            .chain(hist.blue.iter())
            .chain(hist.luma.iter())
            .copied()
            .max()
            .unwrap_or(0);
        hist
    }

    fn export_crop(&self, source: &dyn TileSource, req: &ExportRequest) -> Result<(), LumenError> {
        let (nw, nh) = source.native_size();
        // Use post-transform effective dimensions so rotated rectangular images are never downscaled!
        let (ew, eh) = req.transform.effective_size(nw, nh);
        let full = source.render_viewport_frame(ew, eh, req.transform, true)?;
        let (tw, th, mut rgba_buf) = {
            let (fw, fh) = (full.width, full.height);
            let mut v = Arc::unwrap_or_clone(full.pixels);
            swap_rb_in_place(&mut v);
            (fw, fh, v)
        };
        apply_annotations_rgba(&mut rgba_buf, tw, th, &req.annotations);

        let (out_w, out_h, final_rgba) = if let Some(crop) = req.crop {
            if crop.width == 0
                || crop.height == 0
                || crop.x.saturating_add(crop.width) > tw
                || crop.y.saturating_add(crop.height) > th
            {
                return Err(LumenError::InvalidCrop(format!(
                    "{}x{}+{}+{} exceeds {}x{}",
                    crop.width, crop.height, crop.x, crop.y, tw, th
                )));
            }
            let mut cropped = vec![0u8; (crop.width as usize) * (crop.height as usize) * 4];
            let src_stride = tw as usize * 4;
            let dst_stride = crop.width as usize * 4;
            for r in 0..crop.height as usize {
                let s = (crop.y as usize + r) * src_stride + crop.x as usize * 4;
                let d = r * dst_stride;
                cropped[d..d + dst_stride].copy_from_slice(&rgba_buf[s..s + dst_stride]);
            }
            (crop.width, crop.height, cropped)
        } else {
            (tw, th, rgba_buf)
        };

        let mut file = fs::File::create(&req.output_path)
            .map_err(|e| LumenError::io(&req.output_path, e))?;

        match req.format {
            ExportFormat::Png => {
                PngEncoder::new(&mut file)
                    .write_image(&final_rgba, out_w, out_h, ExtendedColorType::Rgba8)
                    .map_err(|e| LumenError::Export(e.to_string()))?;
            }
            ExportFormat::Jpeg => {
                let mut rgb = Vec::with_capacity((out_w * out_h * 3) as usize);
                for px in final_rgba.as_chunks::<4>().0 {
                    rgb.extend_from_slice(&px[0..3]);
                }
                let q = req.quality.clamp(1, 100);
                JpegEncoder::new_with_quality(&mut file, q)
                    .encode(&rgb, out_w, out_h, ColorType::Rgb8.into())
                    .map_err(|e| LumenError::Export(e.to_string()))?;
            }
            ExportFormat::WebP => {
                image_webp::WebPEncoder::new(&mut file)
                    .encode(&final_rgba, out_w, out_h, image_webp::ColorType::Rgba8)
                    .map_err(|e| LumenError::Export(e.to_string()))?;
            }
        }

        Ok(())
    }
}

fn make_initial_frame(
    source: &dyn TileSource,
    target_viewport_px: Option<(u32, u32)>,
) -> Result<Option<DecodedFrame>, LumenError> {
    let Some((tw, th)) = target_viewport_px else {
        return Ok(None);
    };
    let (nw, nh) = source.native_size();
    let (fit_w, fit_h) = fit_within_bounds(nw, nh, tw, th);
    let mut frame = source.render_viewport_frame(fit_w, fit_h, TransformState::default(), true)?;
    frame.format = PixelFormat::Bgra8;
    Ok(Some(frame))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat as ImgFmt, Rgba, RgbaImage};
    use lumen_core::{GenerationTracker, TileCoord};
    use std::path::PathBuf;
    use std::time::SystemTime;

    fn make_solid_png_bytes(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
        let img = RgbaImage::from_pixel(w, h, Rgba(rgba));
        let mut bytes = Vec::new();
        img.write_to(&mut Cursor::new(&mut bytes), ImgFmt::Png)
            .unwrap();
        bytes
    }

    fn make_solid_jpeg_bytes(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(w, h, image::Rgb(rgb));
        let mut bytes = Vec::new();
        img.write_to(&mut Cursor::new(&mut bytes), ImgFmt::Jpeg)
            .unwrap();
        bytes
    }

    #[test]
    fn sniff_and_decode_png_jpeg_webp_to_bgra() {
        let png = make_solid_png_bytes(32, 16, [200, 100, 50, 255]);
        assert_eq!(LumenDecoder::sniff_format(&png, Path::new("x.bin")), ImageFormat::Png);
        let (pw, ph, pbgra, _, _) = LumenDecoder::decode_png_bgra(&png, false).unwrap();
        assert_eq!((pw, ph), (32, 16));
        assert_eq!(&pbgra[0..4], &[50, 100, 200, 255]);

        let jpg = make_solid_jpeg_bytes(32, 16, [240, 20, 10]);
        assert_eq!(LumenDecoder::sniff_format(&jpg, Path::new("x.bin")), ImageFormat::Jpeg);
        let (jw, jh, jbgra, _, _) = LumenDecoder::decode_jpeg_bgra(&jpg, false).unwrap();
        assert_eq!((jw, jh), (32, 16));
        assert!(jbgra[2] > 220 && jbgra[0] < 35);

        let mut webp = Vec::new();
        let rgba_raw = [10u8, 200, 40, 255].repeat(8 * 8);
        image_webp::WebPEncoder::new(&mut webp)
            .encode(&rgba_raw, 8, 8, image_webp::ColorType::Rgba8)
            .unwrap();
        assert_eq!(LumenDecoder::sniff_format(&webp, Path::new("x.bin")), ImageFormat::WebP);
        let (ww, wh, wbgra, _, _) = LumenDecoder::decode_webp_bgra(&webp, false).unwrap();
        assert_eq!((ww, wh), (8, 8));
        assert_eq!(wbgra.len(), 8 * 8 * 4);
    }

    #[test]
    fn sniff_extended_formats() {
        assert_eq!(
            LumenDecoder::sniff_format(b"<svg xmlns='http://www.w3.org/2000/svg'></svg>", Path::new("a.xml")),
            ImageFormat::Svg
        );
        assert_eq!(
            LumenDecoder::sniff_format(b"\xFF\x0A\x00\x00", Path::new("a.bin")),
            ImageFormat::Jxl
        );
        assert_eq!(
            LumenDecoder::sniff_format(b"\x00\x00\x00\x1cftypavif\x00\x00\x00\x00", Path::new("a.bin")),
            ImageFormat::Avif
        );
        assert_eq!(
            LumenDecoder::sniff_format(b"II*\0\x08\x00\x00\x00", Path::new("photo.cr2")),
            ImageFormat::Raw
        );
    }

    #[test]
    fn tile_slicing_and_histogram_work() {
        let src = RasterTileSource::new(600, 550, [10, 20, 30, 255].repeat(600 * 550));
        let t00 = src
            .render_tile(TileCoord {
                col: 0,
                row: 0,
                zoom_bucket_hundredths: 100,
            })
            .unwrap();
        assert_eq!((t00.width, t00.height), (512, 512));

        let t11 = src
            .render_tile(TileCoord {
                col: 1,
                row: 1,
                zoom_bucket_hundredths: 100,
            })
            .unwrap();
        assert_eq!((t11.width, t11.height), (88, 38));

        let dec = LumenDecoder::new();
        let hist = dec.compute_histogram(&src);
        let total_r: u32 = hist.red.iter().sum();
        assert_eq!(total_r, 600 * 550);
    }

    #[test]
    fn decode_thumbnail_fits_aspect_ratio() {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("lumen_thumb_src_{nanos}.png"));
        let png = make_solid_png_bytes(400, 200, [12, 34, 56, 255]);
        fs::write(&path, png).unwrap();

        let frame = LumenDecoder::new()
            .decode_thumbnail(&path, 128, &GenerationTracker::never_cancelled())
            .unwrap();
        assert_eq!((frame.width, frame.height), (128, 64));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn cancelled_token_aborts_decode() {
        let tracker = Arc::new(GenerationTracker::new());
        let g1 = tracker.next_nav();
        let tok = tracker.token_for_nav(g1);
        tracker.next_nav();

        let req = DecodeRequest::fast_viewport(
            ImageKey::from_path_only(PathBuf::from("/nonexistent.jpg")),
            (1280, 800),
        );
        let res = LumenDecoder::new().decode(&req, &tok);
        assert!(matches!(res, Err(LumenError::Cancelled)));
    }

    #[test]
    fn export_crop_preserves_rotated_rectangular_dimensions_and_png_clipboard() {
        let src = RasterTileSource::new(40, 20, [10, 20, 200, 255].repeat(40 * 20));
        let mut transform = TransformState::default();
        transform.rotate_cw(); // now 20x40

        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let orig = std::env::temp_dir().join(format!("lumen_crop_test_{nanos}.png"));
        let out_path = LumenDecoder::non_destructive_export_path(&orig, ExportFormat::Png, true);
        assert_ne!(out_path, orig);

        let dec = LumenDecoder::new();
        dec.export_crop(
            &src,
            &ExportRequest {
                output_path: out_path.clone(),
                format: ExportFormat::Png,
                quality: 92,
                crop: Some(lumen_core::CropRect {
                    x: 2,
                    y: 4,
                    width: 16,
                    height: 30,
                }),
                transform,
                annotations: Vec::new(),
                strip_metadata: true,
            },
        )
        .unwrap();

        let dims = image::ImageReader::open(&out_path)
            .unwrap()
            .into_dimensions()
            .unwrap();
        assert_eq!(dims, (16, 30));

        let next_path = LumenDecoder::non_destructive_export_path(&orig, ExportFormat::Png, true);
        assert_ne!(next_path, out_path);

        let png_bytes = dec.encode_png_bytes(&src, transform, &[]).unwrap();
        assert!(png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));

        let _ = fs::remove_file(&out_path);
    }

    #[test]
    fn choose_jpeg_scale_selects_largest_non_upscaling_scale() {
        assert!(matches!(
            choose_jpeg_scale(4000, 3000, 400, 300),
            Some(JpegScale::Eighth)
        ));
        assert!(matches!(
            choose_jpeg_scale(4000, 3000, 900, 600),
            Some(JpegScale::Quarter)
        ));
        assert!(matches!(
            choose_jpeg_scale(4000, 3000, 1280, 800),
            Some(JpegScale::Half)
        ));
        assert!(choose_jpeg_scale(4000, 3000, 2500, 1800).is_none());
        assert!(choose_jpeg_scale(800, 600, 800, 600).is_none());
    }

    #[test]
    fn lazy_jpeg_tile_source_decodes_scaled_and_upgrades_on_tile_or_sample() {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("lumen_lazy_jpeg_{nanos}.jpg"));
        let jpg = make_solid_jpeg_bytes(1600, 1200, [20, 180, 90]);
        fs::write(&path, &jpg).unwrap();

        let req = DecodeRequest::fast_viewport(ImageKey::from_path_only(path.clone()), (400, 300));
        let asset = LumenDecoder::new()
            .decode(&req, &GenerationTracker::never_cancelled())
            .unwrap();

        assert_eq!(asset.source.native_size(), (1600, 1200));
        let init = asset.initial_frame.as_ref().unwrap();
        assert_eq!((init.width, init.height), (400, 300));

        let initial_bytes = asset.source.estimated_bytes();
        let full_bgra_bytes = 1600 * 1200 * 4;
        assert!(
            initial_bytes < full_bgra_bytes / 2,
            "expected lazy preview footprint ({initial_bytes}) << full ({full_bgra_bytes})"
        );

        // Accessing a tile triggers full-res decode transparently.
        let tile = asset
            .source
            .render_tile(TileCoord {
                col: 0,
                row: 0,
                zoom_bucket_hundredths: 100,
            })
            .unwrap();
        assert_eq!((tile.width, tile.height), (512, 512));
        assert!(asset.source.estimated_bytes() >= full_bgra_bytes);

        let sample = asset.source.sample_region(10, 10, 1, 1).unwrap();
        assert!(sample[0][1] > 150 && sample[0][0] < 50 && sample[0][2] < 120);

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn opaque_rgb_png_skips_alpha_and_rgba_png_detects_alpha() {
        let rgb_img = image::RgbImage::from_pixel(16, 16, image::Rgb([100, 150, 200]));
        let mut rgb_png = Vec::new();
        rgb_img
            .write_to(&mut Cursor::new(&mut rgb_png), ImgFmt::Png)
            .unwrap();
        let (rw, rh, _rbgra, r_has_alpha, _) = LumenDecoder::decode_png_bgra(&rgb_png, false).unwrap();
        assert_eq!((rw, rh), (16, 16));
        assert!(!r_has_alpha);

        let rgba_opaque = make_solid_png_bytes(16, 16, [100, 150, 200, 255]);
        let (_, _, _, opaque_has_alpha, _) =
            LumenDecoder::decode_png_bgra(&rgba_opaque, false).unwrap();
        assert!(!opaque_has_alpha);

        let rgba_trans = make_solid_png_bytes(16, 16, [100, 150, 200, 128]);
        let (_, _, _, trans_has_alpha, _) =
            LumenDecoder::decode_png_bgra(&rgba_trans, false).unwrap();
        assert!(trans_has_alpha);
    }

    #[test]
    fn lazy_raster_tile_source_decodes_large_png_and_upgrades_on_tile() {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("lumen_lazy_png_{nanos}.png"));
        let rgb_img = image::RgbImage::from_pixel(2200, 2000, image::Rgb([30, 170, 210]));
        let mut png_bytes = Vec::new();
        rgb_img
            .write_to(&mut Cursor::new(&mut png_bytes), ImgFmt::Png)
            .unwrap();
        fs::write(&path, &png_bytes).unwrap();

        let req = DecodeRequest::fast_viewport(ImageKey::from_path_only(path.clone()), (640, 400));
        let asset = LumenDecoder::new()
            .decode(&req, &GenerationTracker::never_cancelled())
            .unwrap();

        assert_eq!(asset.source.native_size(), (2200, 2000));
        let init = asset.initial_frame.as_ref().unwrap();
        assert_eq!((init.width, init.height), (440, 400));
        assert!(
            asset.source.estimated_bytes() < 2 * 1024 * 1024,
            "expected lazy raster < 2 MiB, got {}",
            asset.source.estimated_bytes()
        );

        let tile = asset
            .source
            .render_tile(TileCoord {
                col: 0,
                row: 0,
                zoom_bucket_hundredths: 100,
            })
            .unwrap();
        assert_eq!((tile.width, tile.height), (512, 512));
        assert!(asset.source.estimated_bytes() >= 2200 * 2000 * 4);

        let sample = asset.source.sample_region(12, 12, 1, 1).unwrap();
        assert_eq!(sample[0], [30, 170, 210, 255]);

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn sniff_distinguishes_avif_and_heif_isobmff_brands() {
        assert_eq!(
            LumenDecoder::sniff_format(b"\x00\x00\x00\x1cftypavif\x00\x00\x00\x00avif", Path::new("a.bin")),
            ImageFormat::Avif
        );
        assert_eq!(
            LumenDecoder::sniff_format(b"\x00\x00\x00\x1cftypheic\x00\x00\x00\x00heic", Path::new("a.bin")),
            ImageFormat::Heif
        );
        assert_eq!(
            LumenDecoder::sniff_format(b"\x00\x00\x00\x18ftypmif1\x00\x00\x00\x00heic", Path::new("a.bin")),
            ImageFormat::Heif
        );
        assert_eq!(
            LumenDecoder::sniff_format(b"\x00\x00\x00\x18ftypmif1\x00\x00\x00\x00avif", Path::new("a.bin")),
            ImageFormat::Avif
        );
        assert_eq!(
            LumenDecoder::sniff_format(b"", Path::new("photo.hif")),
            ImageFormat::Heif
        );
    }

    #[test]
    fn encode_print_jpeg_composites_alpha_over_white_and_rotates() {
        // 4x2 transparent image -> rotated 90 CW becomes 2x4 white JPEG.
        let src = RasterTileSource::with_alpha(4, 2, [0, 0, 0, 0].repeat(8), true);
        let mut t = TransformState::default();
        t.rotate_cw();
        let (jpeg, w, h) = LumenDecoder::new().encode_print_jpeg_bytes(&src, t).unwrap();
        assert_eq!((w, h), (2, 4));
        let decoded = image::load_from_memory(&jpeg).unwrap().to_rgb8();
        assert_eq!(decoded.dimensions(), (2, 4));
        let p = decoded.get_pixel(0, 0).0;
        assert!(p[0] > 245 && p[1] > 245 && p[2] > 245, "expected white, got {p:?}");
    }
}
