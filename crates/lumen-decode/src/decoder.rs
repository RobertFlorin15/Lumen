use std::fs;
use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;

use image::ImageEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::{ColorType, ExtendedColorType};
use image_webp::WebPDecoder;
use lumen_core::{
    CancellationToken, ColorSpaceInfo, DecodeRequest, DecodedAsset, ExifMetadata,
    ExifOrientation, ExportFormat, ExportRequest, HistogramData, ImageDecoder, ImageFormat,
    LumenError, ProbeInfo, TileSource, TransformState,
};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;
use zune_png::PngDecoder;

use crate::bgra::{
    apply_exif_orientation_bgra, luma_to_bgra, lumaa_to_bgra, rgb_to_bgra, rgba_vec_to_bgra,
    swap_rb_in_place,
};
use crate::exif::{parse_exif, read_orientation};
use crate::tile_source::RasterTileSource;

/// Pure-Rust SIMD image decoder pipeline (JPEG, PNG, WebP + `image` crate fallbacks).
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
        if bytes.len() >= 4 && (&bytes[0..4] == b"II*\0" || &bytes[0..4] == b"MM\0*") {
            return ImageFormat::Tiff;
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

    fn decode_jpeg_bgra(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>, bool), LumenError> {
        let options = DecoderOptions::new_fast().jpeg_set_out_colorspace(ColorSpace::BGRA);
        let mut decoder = JpegDecoder::new_with_options(Cursor::new(bytes), options);
        let pixels = decoder
            .decode()
            .map_err(|e| LumenError::Decode(format!("JPEG decode failed: {e}")))?;
        let (w, h) = decoder
            .dimensions()
            .ok_or_else(|| LumenError::Decode("JPEG missing dimensions".into()))?;
        let expected = w * h * 4;
        if pixels.len() != expected {
            // Fallback for rare grayscale/CMYK JPEGs where zune outputs non-BGRA.
            return Self::decode_fallback_bgra(bytes);
        }
        Ok((w as u32, h as u32, pixels, false))
    }

    fn decode_png_bgra(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>, bool), LumenError> {
        let options = DecoderOptions::new_fast()
            .png_set_add_alpha_channel(true)
            .png_set_strip_to_8bit(true);
        let mut decoder = PngDecoder::new_with_options(Cursor::new(bytes), options);
        if decoder.decode_headers().is_err() {
            return Self::decode_fallback_bgra(bytes);
        }
        let Some((w, h)) = decoder.dimensions() else {
            return Self::decode_fallback_bgra(bytes);
        };
        let Some(colorspace) = decoder.colorspace() else {
            return Self::decode_fallback_bgra(bytes);
        };
        let Ok(raw) = decoder.decode_raw() else {
            return Self::decode_fallback_bgra(bytes);
        };

        let bgra = match colorspace {
            ColorSpace::RGBA => rgba_vec_to_bgra(raw),
            ColorSpace::RGB => rgb_to_bgra(&raw),
            ColorSpace::LumaA => lumaa_to_bgra(&raw),
            ColorSpace::Luma => luma_to_bgra(&raw),
            _ => return Self::decode_fallback_bgra(bytes),
        };
        if bgra.len() != w * h * 4 {
            return Self::decode_fallback_bgra(bytes);
        }
        let has_alpha = bgra.as_chunks::<4>().0.iter().any(|p| p[3] < 255);
        Ok((w as u32, h as u32, bgra, has_alpha))
    }

    fn decode_webp_bgra(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>, bool), LumenError> {
        let mut decoder = WebPDecoder::new(Cursor::new(bytes))
            .map_err(|e| LumenError::Decode(format!("WebP init failed: {e}")))?;
        let (w, h) = decoder.dimensions();
        let has_alpha = decoder.has_alpha();
        let Some(buf_size) = decoder.output_buffer_size() else {
            return Self::decode_fallback_bgra(bytes);
        };
        let mut raw = vec![0u8; buf_size];
        if decoder.read_image(&mut raw).is_err() {
            return Self::decode_fallback_bgra(bytes);
        }
        let bgra = if has_alpha {
            rgba_vec_to_bgra(raw)
        } else {
            rgb_to_bgra(&raw)
        };
        if bgra.len() != (w as usize) * (h as usize) * 4 {
            return Self::decode_fallback_bgra(bytes);
        }
        Ok((w, h, bgra, has_alpha))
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
}

impl ImageDecoder for LumenDecoder {
    fn supports_extension(&self, ext: &str) -> bool {
        ImageFormat::is_supported_extension(ext)
    }

    fn probe(&self, path: &Path) -> Result<ProbeInfo, LumenError> {
        let bytes = fs::read(path).map_err(|e| LumenError::io(path, e))?;
        let format = Self::sniff_format(&bytes, path);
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
            has_alpha: matches!(format, ImageFormat::Png | ImageFormat::WebP | ImageFormat::Gif | ImageFormat::Ico),
            is_animated: false,
            color_space: ColorSpaceInfo::SRgb,
            is_raw_preview_available: false,
        })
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
        let orientation = if req.apply_exif_orientation {
            read_orientation(&bytes)
        } else {
            ExifOrientation::Normal
        };

        let (raw_w, raw_h, raw_bgra, has_alpha) = match format {
            ImageFormat::Jpeg => Self::decode_jpeg_bgra(&bytes)?,
            ImageFormat::Png => Self::decode_png_bgra(&bytes)?,
            ImageFormat::WebP => Self::decode_webp_bgra(&bytes)?,
            _ => Self::decode_fallback_bgra(&bytes)?,
        };

        if cancel.is_cancelled() {
            return Err(LumenError::Cancelled);
        }

        let (native_width, native_height, oriented_bgra) =
            apply_exif_orientation_bgra(raw_w, raw_h, raw_bgra, orientation);

        if cancel.is_cancelled() {
            return Err(LumenError::Cancelled);
        }

        let source = Arc::new(RasterTileSource::new(
            native_width,
            native_height,
            oriented_bgra,
        ));

        let initial_frame = if let Some((tw, th)) = req.target_viewport_px {
            let (fit_w, fit_h) = fit_within_bounds(native_width, native_height, tw, th);
            Some(source.render_viewport_frame(fit_w, fit_h, TransformState::default(), true)?)
        } else {
            None
        };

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
                color_space: ColorSpaceInfo::SRgb,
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
        // Downsample very large images before histogramming for sub-millisecond responsiveness.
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
            // Rec.709 integer luminance approximation.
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
        let full = source.render_viewport_frame(nw, nh, req.transform, true)?;
        let (tw, th, rgba_buf) = {
            let mut v = full.pixels.to_vec();
            swap_rb_in_place(&mut v);
            (full.width, full.height, v)
        };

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

/// Computes aspect-preserving dimensions that fit inside `(max_w, max_h)` without upscaling.
fn fit_within_bounds(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if src_w == 0 || src_h == 0 || max_w == 0 || max_h == 0 {
        return (src_w.max(1), src_h.max(1));
    }
    let scale = (max_w as f32 / src_w as f32)
        .min(max_h as f32 / src_h as f32)
        .min(1.0);
    (
        (src_w as f32 * scale).round().max(1.0) as u32,
        (src_h as f32 * scale).round().max(1.0) as u32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat as ImgFmt, Rgba, RgbaImage};
    use lumen_core::{GenerationTracker, ImageKey, TileCoord};
    use std::path::PathBuf;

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
        let (pw, ph, pbgra, _) = LumenDecoder::decode_png_bgra(&png).unwrap();
        assert_eq!((pw, ph), (32, 16));
        assert_eq!(&pbgra[0..4], &[50, 100, 200, 255]); // BGRA order!

        let jpg = make_solid_jpeg_bytes(32, 16, [240, 20, 10]);
        assert_eq!(LumenDecoder::sniff_format(&jpg, Path::new("x.bin")), ImageFormat::Jpeg);
        let (jw, jh, jbgra, _) = LumenDecoder::decode_jpeg_bgra(&jpg).unwrap();
        assert_eq!((jw, jh), (32, 16));
        assert!(jbgra[2] > 220 && jbgra[0] < 35); // R > 220, B < 35 in BGRA!

        // WebP encode via image-webp
        let mut webp = Vec::new();
        let rgba_raw = [10u8, 200, 40, 255].repeat(8 * 8);
        image_webp::WebPEncoder::new(&mut webp)
            .encode(&rgba_raw, 8, 8, image_webp::ColorType::Rgba8)
            .unwrap();
        assert_eq!(LumenDecoder::sniff_format(&webp, Path::new("x.bin")), ImageFormat::WebP);
        let (ww, wh, wbgra, _) = LumenDecoder::decode_webp_bgra(&webp).unwrap();
        assert_eq!((ww, wh), (8, 8));
        assert_eq!(wbgra.len(), 8 * 8 * 4);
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
    fn cancelled_token_aborts_decode() {
        let tracker = Arc::new(GenerationTracker::new());
        let g1 = tracker.next_nav();
        let tok = tracker.token_for_nav(g1);
        tracker.next_nav(); // invalidate g1

        let req = DecodeRequest::fast_viewport(
            ImageKey::from_path_only(PathBuf::from("/nonexistent.jpg")),
            (1280, 800),
        );
        let res = LumenDecoder::new().decode(&req, &tok);
        assert!(matches!(res, Err(LumenError::Cancelled)));
    }
}
