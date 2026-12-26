use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

use image_webp::WebPDecoder;
use lumen_core::{CancellationToken, ColorSpaceInfo, DecodedFrame, LumenError, PixelFormat};

use crate::bgra::{rgb_to_bgra, rgba_vec_to_bgra};
use crate::cms::apply_icc_if_needed;

/// Safety cap for decoded animation frame buffers (256 MiB total).
const MAX_ANIMATION_BYTES: usize = 256 * 1024 * 1024;
const MIN_FRAME_DELAY: Duration = Duration::from_millis(16);
const ZERO_GIF_DELAY: Duration = Duration::from_millis(100);

pub struct DecodedAnimation {
    pub width: u32,
    pub height: u32,
    pub has_alpha: bool,
    pub color_space: ColorSpaceInfo,
    pub frames: Vec<DecodedFrame>,
}

/// Fast chunk scan to detect APNG (`acTL` with `num_frames > 1` before `IDAT`).
pub fn png_is_apng(bytes: &[u8]) -> bool {
    if bytes.len() < 8 || &bytes[0..8] != b"\x89PNG\r\n\x1a\n" {
        return false;
    }
    let mut pos = 8usize;
    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let kind = &bytes[pos + 4..pos + 8];
        if kind == b"acTL" && len >= 4 && pos + 12 <= bytes.len() {
            let num_frames = u32::from_be_bytes([
                bytes[pos + 8],
                bytes[pos + 9],
                bytes[pos + 10],
                bytes[pos + 11],
            ]);
            return num_frames > 1;
        }
        if kind == b"IDAT" || kind == b"IEND" {
            return false;
        }
        match pos.checked_add(12).and_then(|p| p.checked_add(len)) {
            Some(next) if next <= bytes.len() => pos = next,
            _ => return false,
        }
    }
    false
}

/// Decodes single- or multi-frame GIF files into composited BGRA8 frames.
pub fn decode_gif_bgra(
    bytes: &[u8],
    cancel: &CancellationToken,
) -> Result<DecodedAnimation, LumenError> {
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    let mut decoder = options
        .read_info(Cursor::new(bytes))
        .map_err(|e| LumenError::Decode(format!("GIF init failed: {e}")))?;

    let w = decoder.width() as u32;
    let h = decoder.height() as u32;
    if w == 0 || h == 0 {
        return Err(LumenError::Decode("GIF has zero dimensions".into()));
    }
    let frame_bytes = (w as usize)
        .checked_mul(h as usize)
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| LumenError::Decode("GIF dimensions overflow".into()))?;

    let mut canvas = vec![0u8; frame_bytes];
    let mut frames = Vec::new();
    let mut total_bytes = 0usize;
    let mut has_alpha = false;

    while let Some(frame) = decoder
        .read_next_frame()
        .map_err(|e| LumenError::Decode(format!("GIF frame decode failed: {e}")))?
    {
        if cancel.is_cancelled() {
            return Err(LumenError::Cancelled);
        }
        let dispose = frame.dispose;
        let left = frame.left as usize;
        let top = frame.top as usize;
        let fw = frame.width as usize;
        let fh = frame.height as usize;

        let backup = (dispose == gif::DisposalMethod::Previous).then(|| canvas.clone());

        for row in 0..fh {
            let cy = top + row;
            if cy >= h as usize {
                break;
            }
            for col in 0..fw {
                let cx = left + col;
                if cx >= w as usize {
                    break;
                }
                let si = (row * fw + col) * 4;
                if si + 3 >= frame.buffer.len() {
                    break;
                }
                let sa = frame.buffer[si + 3];
                if sa == 0 {
                    continue;
                }
                let di = (cy * w as usize + cx) * 4;
                if sa == 255 {
                    canvas[di..di + 4].copy_from_slice(&frame.buffer[si..si + 4]);
                } else {
                    alpha_over_rgba(&mut canvas[di..di + 4], &frame.buffer[si..si + 4]);
                }
            }
        }

        if !has_alpha {
            has_alpha = canvas.as_chunks::<4>().0.iter().any(|p| p[3] < 255);
        }

        let delay_ms = frame.delay as u64 * 10;
        let delay = if delay_ms == 0 {
            ZERO_GIF_DELAY
        } else {
            Duration::from_millis(delay_ms).max(MIN_FRAME_DELAY)
        };

        let bgra = rgba_vec_to_bgra(canvas.clone());
        total_bytes = total_bytes.saturating_add(bgra.len());
        frames.push(DecodedFrame {
            width: w,
            height: h,
            format: PixelFormat::Bgra8,
            pixels: Arc::new(bgra),
            delay: Some(delay),
        });

        match dispose {
            gif::DisposalMethod::Background => {
                clear_rgba_rect(&mut canvas, w as usize, h as usize, left, top, fw, fh);
            }
            gif::DisposalMethod::Previous => {
                if let Some(prev) = backup {
                    canvas = prev;
                }
            }
            gif::DisposalMethod::Keep | gif::DisposalMethod::Any => {}
        }

        if total_bytes >= MAX_ANIMATION_BYTES {
            break;
        }
    }

    if frames.is_empty() {
        return Err(LumenError::Decode("GIF contained no frames".into()));
    }
    if frames.len() == 1 {
        frames[0].delay = None;
    }

    Ok(DecodedAnimation {
        width: w,
        height: h,
        has_alpha,
        color_space: ColorSpaceInfo::SRgb,
        frames,
    })
}

/// Decodes an animated PNG (APNG) into composited BGRA8 frames.
pub fn decode_apng_bgra(
    bytes: &[u8],
    apply_icc: bool,
    cancel: &CancellationToken,
) -> Result<DecodedAnimation, LumenError> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(
        png::Transformations::EXPAND | png::Transformations::STRIP_16 | png::Transformations::ALPHA,
    );
    let mut reader = decoder
        .read_info()
        .map_err(|e| LumenError::Decode(format!("APNG header failed: {e}")))?;

    let info = reader.info();
    let w = info.width;
    let h = info.height;
    let icc_profile = info.icc_profile.as_deref().map(|v| v.to_vec());
    let expected_frames = info.animation_control.map(|a| a.num_frames).unwrap_or(1);

    let buf_bytes = (w as usize)
        .checked_mul(h as usize)
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| LumenError::Decode("APNG dimensions overflow".into()))?;

    let mut canvas = vec![0u8; buf_bytes];
    let mut frame_buf = vec![0u8; reader.output_buffer_size().unwrap_or(buf_bytes)];
    let mut frames = Vec::new();
    let mut total_bytes = 0usize;
    let mut has_alpha = false;
    let mut color_space = ColorSpaceInfo::SRgb;

    for _ in 0..expected_frames {
        if cancel.is_cancelled() {
            return Err(LumenError::Cancelled);
        }
        let Ok(output) = reader.next_frame(&mut frame_buf) else {
            break;
        };
        let fc = reader.info().frame_control;
        let (x_off, y_off, fw, fh, dispose, blend, delay) = if let Some(fc) = fc {
            let delay = apng_delay(fc.delay_num, fc.delay_den);
            (
                fc.x_offset as usize,
                fc.y_offset as usize,
                fc.width as usize,
                fc.height as usize,
                fc.dispose_op,
                fc.blend_op,
                delay,
            )
        } else {
            (
                0,
                0,
                output.width as usize,
                output.height as usize,
                png::DisposeOp::None,
                png::BlendOp::Source,
                ZERO_GIF_DELAY,
            )
        };

        let backup = (dispose == png::DisposeOp::Previous).then(|| canvas.clone());
        let src_data = &frame_buf[..output.buffer_size()];
        let bpp = match output.color_type {
            png::ColorType::Rgba => 4,
            png::ColorType::Rgb => 3,
            png::ColorType::GrayscaleAlpha => 2,
            _ => 1,
        };

        for row in 0..fh {
            let cy = y_off + row;
            if cy >= h as usize {
                break;
            }
            for col in 0..fw {
                let cx = x_off + col;
                if cx >= w as usize {
                    break;
                }
                let si = (row * fw + col) * bpp;
                if si + bpp > src_data.len() {
                    break;
                }
                let rgba = match bpp {
                    4 => [
                        src_data[si],
                        src_data[si + 1],
                        src_data[si + 2],
                        src_data[si + 3],
                    ],
                    3 => [src_data[si], src_data[si + 1], src_data[si + 2], 255],
                    2 => [src_data[si], src_data[si], src_data[si], src_data[si + 1]],
                    _ => [src_data[si], src_data[si], src_data[si], 255],
                };
                let di = (cy * w as usize + cx) * 4;
                match blend {
                    png::BlendOp::Source => canvas[di..di + 4].copy_from_slice(&rgba),
                    png::BlendOp::Over => alpha_over_rgba(&mut canvas[di..di + 4], &rgba),
                }
            }
        }

        if !has_alpha {
            has_alpha = canvas.as_chunks::<4>().0.iter().any(|p| p[3] < 255);
        }

        let mut bgra = rgba_vec_to_bgra(canvas.clone());
        color_space = apply_icc_if_needed(icc_profile.as_deref(), &mut bgra, apply_icc);
        total_bytes = total_bytes.saturating_add(bgra.len());
        frames.push(DecodedFrame {
            width: w,
            height: h,
            format: PixelFormat::Bgra8,
            pixels: Arc::new(bgra),
            delay: Some(delay),
        });

        match dispose {
            png::DisposeOp::None => {}
            png::DisposeOp::Background => {
                clear_rgba_rect(&mut canvas, w as usize, h as usize, x_off, y_off, fw, fh);
            }
            png::DisposeOp::Previous => {
                if let Some(prev) = backup {
                    canvas = prev;
                }
            }
        }

        if total_bytes >= MAX_ANIMATION_BYTES {
            break;
        }
    }

    if frames.is_empty() {
        return Err(LumenError::Decode("APNG contained no frames".into()));
    }
    if frames.len() == 1 {
        frames[0].delay = None;
    }

    Ok(DecodedAnimation {
        width: w,
        height: h,
        has_alpha,
        color_space,
        frames,
    })
}

/// Decodes an animated WebP file into BGRA8 frames.
pub fn decode_webp_animated_bgra(
    bytes: &[u8],
    apply_icc: bool,
    cancel: &CancellationToken,
) -> Result<DecodedAnimation, LumenError> {
    let mut decoder = WebPDecoder::new(Cursor::new(bytes))
        .map_err(|e| LumenError::Decode(format!("WebP init failed: {e}")))?;
    let (w, h) = decoder.dimensions();
    let has_alpha = decoder.has_alpha();
    let icc_profile = decoder.icc_profile().ok().flatten();
    let num_frames = decoder.num_frames().max(1);
    let buf_size = decoder
        .output_buffer_size()
        .ok_or_else(|| LumenError::Decode("WebP missing output buffer size".into()))?;

    let mut raw = vec![0u8; buf_size];
    let mut frames = Vec::with_capacity(num_frames.min(120) as usize);
    let mut total_bytes = 0usize;
    let mut color_space = ColorSpaceInfo::SRgb;

    for _ in 0..num_frames {
        if cancel.is_cancelled() {
            return Err(LumenError::Cancelled);
        }
        let duration_ms = decoder
            .read_frame(&mut raw)
            .map_err(|e| LumenError::Decode(format!("WebP frame decode failed: {e}")))?;
        let mut bgra = if has_alpha {
            rgba_vec_to_bgra(raw.clone())
        } else {
            rgb_to_bgra(&raw)
        };
        if bgra.len() != (w as usize) * (h as usize) * 4 {
            return Err(LumenError::Decode("WebP frame size mismatch".into()));
        }
        color_space = apply_icc_if_needed(icc_profile.as_deref(), &mut bgra, apply_icc);
        total_bytes = total_bytes.saturating_add(bgra.len());
        frames.push(DecodedFrame {
            width: w,
            height: h,
            format: PixelFormat::Bgra8,
            pixels: Arc::new(bgra),
            delay: Some(Duration::from_millis((duration_ms as u64).max(16))),
        });
        if total_bytes >= MAX_ANIMATION_BYTES {
            break;
        }
    }

    if frames.len() == 1 {
        frames[0].delay = None;
    }

    Ok(DecodedAnimation {
        width: w,
        height: h,
        has_alpha,
        color_space,
        frames,
    })
}

fn apng_delay(num: u16, den: u16) -> Duration {
    if num == 0 {
        return ZERO_GIF_DELAY;
    }
    let d = if den == 0 { 100.0 } else { den as f64 };
    let secs = num as f64 / d;
    Duration::from_secs_f64(secs).max(MIN_FRAME_DELAY)
}

#[inline]
fn alpha_over_rgba(dst: &mut [u8], src: &[u8]) {
    let sa = src[3] as u32;
    if sa == 0 {
        return;
    }
    if sa == 255 {
        dst.copy_from_slice(&src[0..4]);
        return;
    }
    let da = dst[3] as u32;
    let inv_sa = 255 - sa;
    let out_a = sa + (da * inv_sa + 127) / 255;
    if out_a == 0 {
        dst.copy_from_slice(&[0, 0, 0, 0]);
        return;
    }
    for c in 0..3 {
        let num = src[c] as u32 * sa + (dst[c] as u32 * da * inv_sa + 127) / 255;
        dst[c] = ((num + out_a / 2) / out_a).min(255) as u8;
    }
    dst[3] = out_a.min(255) as u8;
}

fn clear_rgba_rect(
    canvas: &mut [u8],
    cw: usize,
    ch: usize,
    left: usize,
    top: usize,
    fw: usize,
    fh: usize,
) {
    for row in 0..fh {
        let y = top + row;
        if y >= ch {
            break;
        }
        let start_x = left.min(cw);
        let end_x = (left + fw).min(cw);
        let s = (y * cw + start_x) * 4;
        let e = (y * cw + end_x) * 4;
        canvas[s..e].fill(0);
    }
}

/// Decodes a multi-page TIFF document into `DecodedFrame` pages with `delay = Duration::ZERO`
/// (signaling manual page stepping rather than auto-play). Returns `Ok(None)` for single-page TIFFs.
pub fn decode_multipage_tiff_bgra(
    bytes: &[u8],
    cancel: &CancellationToken,
) -> Result<Option<DecodedAnimation>, LumenError> {
    let mut decoder = tiff::decoder::Decoder::new(Cursor::new(bytes))
        .map_err(|e| LumenError::Decode(format!("TIFF init failed: {e}")))?;
    if !decoder.more_images() {
        return Ok(None);
    }

    let mut frames = Vec::new();
    let mut total_bytes = 0usize;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut has_alpha = false;

    loop {
        if cancel.is_cancelled() {
            return Err(LumenError::Cancelled);
        }
        let (pw, ph) = decoder
            .dimensions()
            .map_err(|e| LumenError::Decode(format!("TIFF page dims failed: {e}")))?;
        let colortype = decoder
            .colortype()
            .map_err(|e| LumenError::Decode(format!("TIFF color type failed: {e}")))?;
        let img_res = decoder
            .read_image()
            .map_err(|e| LumenError::Decode(format!("TIFF page decode failed: {e}")))?;

        let (bgra, page_alpha) = tiff_result_to_bgra(img_res, colortype, pw, ph)?;
        if frames.is_empty() {
            width = pw;
            height = ph;
        }
        if pw != width || ph != height {
            // Normalize mismatched page dimensions by resizing or stopping cleanly.
            break;
        }
        has_alpha |= page_alpha;
        total_bytes = total_bytes.saturating_add(bgra.len());
        if total_bytes > MAX_ANIMATION_BYTES {
            break;
        }
        frames.push(DecodedFrame {
            width: pw,
            height: ph,
            pixels: Arc::new(bgra),
            format: PixelFormat::Bgra8,
            delay: Some(Duration::ZERO),
        });

        if !decoder.more_images() {
            break;
        }
        if decoder.next_image().is_err() {
            break;
        }
    }

    if frames.len() <= 1 {
        return Ok(None);
    }

    Ok(Some(DecodedAnimation {
        width,
        height,
        has_alpha,
        color_space: ColorSpaceInfo::SRgb,
        frames,
    }))
}

fn tiff_result_to_bgra(
    res: tiff::decoder::DecodingResult,
    colortype: tiff::ColorType,
    w: u32,
    h: u32,
) -> Result<(Vec<u8>, bool), LumenError> {
    let expected_px = (w as usize) * (h as usize);
    let u8_data = match res {
        tiff::decoder::DecodingResult::U8(v) => v,
        tiff::decoder::DecodingResult::U16(v) => v.into_iter().map(|s| (s >> 8) as u8).collect(),
        _ => {
            return Err(LumenError::Decode(
                "unsupported TIFF sample format in multi-page document".into(),
            ));
        }
    };
    match colortype {
        tiff::ColorType::RGB(_) if u8_data.len() >= expected_px * 3 => {
            Ok((rgb_to_bgra(&u8_data[..expected_px * 3]), false))
        }
        tiff::ColorType::RGBA(_) if u8_data.len() >= expected_px * 4 => {
            Ok((rgba_vec_to_bgra(u8_data[..expected_px * 4].to_vec()), true))
        }
        tiff::ColorType::Gray(_) if u8_data.len() >= expected_px => {
            let mut out = vec![0u8; expected_px * 4];
            for (dst, &g) in out.as_chunks_mut::<4>().0.iter_mut().zip(&u8_data[..expected_px]) {
                *dst = [g, g, g, 255];
            }
            Ok((out, false))
        }
        tiff::ColorType::GrayA(_) if u8_data.len() >= expected_px * 2 => {
            let mut out = vec![0u8; expected_px * 4];
            for (dst, pair) in out
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(u8_data[..expected_px * 2].as_chunks::<2>().0)
            {
                *dst = [pair[0], pair[0], pair[0], pair[1]];
            }
            Ok((out, true))
        }
        other => Err(LumenError::Decode(format!(
            "unsupported multi-page TIFF color type: {other:?}"
        ))),
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_two_frame_gif_with_disposal_and_delay() {
        let mut buf = Vec::new();
        {
            let mut enc = gif::Encoder::new(&mut buf, 4, 4, &[255, 0, 0, 0, 0, 255]).unwrap();
            enc.set_repeat(gif::Repeat::Infinite).unwrap();

            let mut f1 = gif::Frame::from_indexed_pixels(4, 4, vec![0; 16], None);
            f1.delay = 8; // 80 ms
            f1.dispose = gif::DisposalMethod::Keep;
            enc.write_frame(&f1).unwrap();

            let mut f2 = gif::Frame::from_indexed_pixels(4, 4, vec![1; 16], None);
            f2.delay = 12; // 120 ms
            enc.write_frame(&f2).unwrap();
        }
        let anim = decode_gif_bgra(&buf, &lumen_core::GenerationTracker::never_cancelled()).unwrap();
        assert_eq!((anim.width, anim.height), (4, 4));
        assert_eq!(anim.frames.len(), 2);
        assert_eq!(anim.frames[0].delay, Some(Duration::from_millis(80)));
        assert_eq!(anim.frames[1].delay, Some(Duration::from_millis(120)));
        // Frame 0 is red in BGRA: [0, 0, 255, 255]
        assert_eq!(&anim.frames[0].pixels[0..4], &[0, 0, 255, 255]);
        // Frame 1 is blue in BGRA: [255, 0, 0, 255]
        assert_eq!(&anim.frames[1].pixels[0..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn decode_two_frame_apng_and_detect() {
        let mut buf = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut buf, 4, 4);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_animated(2, 0).unwrap();
            let mut w = enc.write_header().unwrap();
            w.set_frame_delay(1, 10).unwrap();
            w.set_blend_op(png::BlendOp::Source).unwrap();
            w.write_image_data(&[255, 0, 0, 255].repeat(16)).unwrap();

            w.set_frame_delay(2, 10).unwrap();
            w.set_blend_op(png::BlendOp::Over).unwrap();
            w.write_image_data(&[0, 255, 0, 128].repeat(16)).unwrap();
        }
        assert!(png_is_apng(&buf));
        let anim =
            decode_apng_bgra(&buf, false, &lumen_core::GenerationTracker::never_cancelled())
                .unwrap();
        assert_eq!(anim.frames.len(), 2);
        assert_eq!(anim.frames[0].delay, Some(Duration::from_millis(100)));
        assert_eq!(anim.frames[1].delay, Some(Duration::from_millis(200)));
        // Frame 0 pure red BGRA
        assert_eq!(&anim.frames[0].pixels[0..4], &[0, 0, 255, 255]);
        // Frame 1 green@50% over red => both R and G around 127..128
        assert!(anim.frames[1].pixels[1] > 110 && anim.frames[1].pixels[2] > 110);
    }

    #[test]
    fn multipage_tiff_decodes_pages_with_zero_delay() {
        let mut buf = Vec::new();
        {
            let mut enc = tiff::encoder::TiffEncoder::new(Cursor::new(&mut buf)).unwrap();
            enc.write_image::<tiff::encoder::colortype::RGB8>(
                2,
                2,
                &[255, 0, 0].repeat(4),
            )
            .unwrap();
            enc.write_image::<tiff::encoder::colortype::RGB8>(
                2,
                2,
                &[0, 0, 255].repeat(4),
            )
            .unwrap();
        }
        let res = decode_multipage_tiff_bgra(
            &buf,
            &lumen_core::GenerationTracker::never_cancelled(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res.frames.len(), 2);
        assert_eq!(res.frames[0].delay, Some(Duration::ZERO));
        assert_eq!(&res.frames[0].pixels[0..4], &[0, 0, 255, 255]); // red in BGRA
        assert_eq!(&res.frames[1].pixels[0..4], &[255, 0, 0, 255]); // blue in BGRA
    }
}
