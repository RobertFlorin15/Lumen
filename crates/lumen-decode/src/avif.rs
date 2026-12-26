use std::io::Cursor;
use std::mem::MaybeUninit;
use std::ptr::{self, NonNull};

use lumen_core::{CancellationToken, ColorSpaceInfo, LumenError};
use rav1d::include::dav1d::data::Dav1dData;
use rav1d::include::dav1d::dav1d::{Dav1dContext, Dav1dSettings};
use rav1d::include::dav1d::headers::{
    DAV1D_MC_BT470BG, DAV1D_MC_BT601, DAV1D_MC_BT709, DAV1D_MC_BT2020_CL, DAV1D_MC_BT2020_NCL,
    DAV1D_MC_FCC, DAV1D_MC_IDENTITY, DAV1D_MC_SMPTE_YCGCO, DAV1D_MC_SMPTE240,
    DAV1D_PIXEL_LAYOUT_I400, DAV1D_PIXEL_LAYOUT_I420, DAV1D_PIXEL_LAYOUT_I422,
    DAV1D_PIXEL_LAYOUT_I444, Dav1dSequenceHeader,
};
use rav1d::include::dav1d::picture::Dav1dPicture;
use rav1d::src::lib::{
    dav1d_close, dav1d_data_create, dav1d_data_unref, dav1d_default_settings, dav1d_get_picture,
    dav1d_open, dav1d_picture_unref, dav1d_send_data,
};
use yuv::{YuvPlanarImage, YuvRange, YuvStandardMatrix};

use crate::bgra::swap_rb_in_place;
use crate::cms::apply_icc_if_needed;

struct Rav1dSession {
    ctx: Option<Dav1dContext>,
    picture: Option<Dav1dPicture>,
}

impl Rav1dSession {
    fn new(threads: usize) -> Result<Self, LumenError> {
        unsafe {
            let mut settings = MaybeUninit::<Dav1dSettings>::uninit();
            dav1d_default_settings(NonNull::from(&mut settings).cast());
            let settings = settings.assume_init_mut();
            settings.n_threads = threads.clamp(1, 256) as _;
            settings.max_frame_delay = 1;
            settings.apply_grain = 1;

            let mut ctx = None;
            let res = dav1d_open(Some(NonNull::from(&mut ctx)), Some(NonNull::from(settings)));
            if res.0 != 0 {
                return Err(LumenError::Decode(format!(
                    "rav1d open failed (code {})",
                    res.0
                )));
            }
            Ok(Self { ctx, picture: None })
        }
    }

    fn decode_item(&mut self, av1_data: &[u8]) -> Result<&Dav1dPicture, LumenError> {
        let ctx = self
            .ctx
            .ok_or_else(|| LumenError::Decode("rav1d decoder closed".into()))?;
        let pic = unsafe { self.decode_av1_data(ctx, av1_data) }?;
        if let Some(old) = &mut self.picture {
            unsafe { dav1d_picture_unref(Some(NonNull::from(old))) };
        }
        Ok(self.picture.insert(pic))
    }

    unsafe fn decode_av1_data(
        &self,
        ctx: Dav1dContext,
        av1_data: &[u8],
    ) -> Result<Dav1dPicture, LumenError> {
        unsafe {
            let mut data = Dav1dData::default();
            let mut last_pic: Option<Dav1dPicture> = None;

            let send_res = (|| -> Result<(), LumenError> {
                let buf = dav1d_data_create(Some(NonNull::from(&mut data)), av1_data.len());
                let Some(buf) = NonNull::new(buf) else {
                    return Err(LumenError::Decode("rav1d OOM allocating input".into()));
                };
                ptr::copy_nonoverlapping(av1_data.as_ptr(), buf.as_ptr(), av1_data.len());

                loop {
                    let res = dav1d_send_data(Some(ctx), Some(NonNull::from(&mut data)));
                    if res.0 == 0 {
                        return Ok(());
                    }
                    let mut pending = Dav1dPicture::default();
                    let drain_res =
                        dav1d_get_picture(Some(ctx), Some(NonNull::from(&mut pending)));
                    if drain_res.0 != 0 {
                        dav1d_picture_unref(Some(NonNull::from(&mut pending)));
                        return Err(LumenError::Decode(format!(
                            "rav1d send_data failed (code {})",
                            res.0
                        )));
                    }
                    if let Some(mut prev) = last_pic.replace(pending) {
                        dav1d_picture_unref(Some(NonNull::from(&mut prev)));
                    }
                }
            })();

            dav1d_data_unref(Some(NonNull::from(&mut data)));
            send_res?;

            loop {
                let mut pic = Dav1dPicture::default();
                let res = dav1d_get_picture(Some(ctx), Some(NonNull::from(&mut pic)));
                if res.0 != 0 {
                    dav1d_picture_unref(Some(NonNull::from(&mut pic)));
                    if let Some(pic) = last_pic {
                        return Ok(pic);
                    }
                    return Err(LumenError::Decode(format!(
                        "rav1d get_picture failed (code {})",
                        res.0
                    )));
                }
                if let Some(mut prev) = last_pic.replace(pic) {
                    dav1d_picture_unref(Some(NonNull::from(&mut prev)));
                }
            }
        }
    }
}

impl Drop for Rav1dSession {
    fn drop(&mut self) {
        if let Some(pic) = &mut self.picture {
            unsafe { dav1d_picture_unref(Some(NonNull::from(pic))) };
        }
        unsafe { dav1d_close(Some(NonNull::from(&mut self.ctx))) };
    }
}

/// Decodes AVIF images to straight BGRA8 using pure-Rust `avif-parse` + `rav1d` (no `nasm`) + `yuv`.
pub fn decode_avif_bgra(
    bytes: &[u8],
    apply_icc: bool,
    cancel: &CancellationToken,
) -> Result<(u32, u32, Vec<u8>, bool, ColorSpaceInfo), LumenError> {
    if cancel.is_cancelled() {
        return Err(LumenError::Cancelled);
    }

    let icc_profile = extract_isobmff_icc_profile(bytes);
    let avif = avif_parse::read_avif(&mut Cursor::new(bytes))
        .map_err(|e| LumenError::Decode(format!("AVIF parse failed: {e}")))?;

    if cancel.is_cancelled() {
        return Err(LumenError::Cancelled);
    }

    let threads = std::thread::available_parallelism()
        .map(|n| n.get().min(16))
        .unwrap_or(4);
    let mut session = Rav1dSession::new(threads)?;
    let primary = session.decode_item(&avif.primary_item)?;

    let w = primary.p.w as u32;
    let h = primary.p.h as u32;
    if w == 0 || h == 0 {
        return Err(LumenError::Decode("AVIF has zero dimensions".into()));
    }

    let mut bgra = convert_dav1d_picture_to_bgra(primary)?;

    if cancel.is_cancelled() {
        return Err(LumenError::Cancelled);
    }

    let mut has_alpha = false;
    if let Some(alpha_item) = &avif.alpha_item {
        let alpha_pic = session.decode_item(alpha_item)?;
        apply_alpha_plane(alpha_pic, &mut bgra, w, h, avif.premultiplied_alpha)?;
        has_alpha = bgra.as_chunks::<4>().0.iter().any(|px| px[3] < 255);
    }

    let color_space = apply_icc_if_needed(icc_profile.as_deref(), &mut bgra, apply_icc);
    Ok((w, h, bgra, has_alpha, color_space))
}

fn picture_range(pic: &Dav1dPicture) -> YuvRange {
    let hdr: Option<&Dav1dSequenceHeader> = pic.seq_hdr.map(|p| unsafe { p.as_ref() });
    if hdr.is_some_and(|h| h.color_range != 0) {
        YuvRange::Full
    } else {
        YuvRange::Limited
    }
}

fn picture_matrix(pic: &Dav1dPicture) -> Option<u32> {
    let hdr: &Dav1dSequenceHeader = unsafe { pic.seq_hdr?.as_ref() };
    Some(hdr.mtrx)
}

fn yuv_standard_matrix(mtrx: Option<u32>) -> YuvStandardMatrix {
    match mtrx {
        Some(DAV1D_MC_BT709) => YuvStandardMatrix::Bt709,
        Some(DAV1D_MC_FCC) => YuvStandardMatrix::Fcc,
        Some(DAV1D_MC_BT470BG) | Some(DAV1D_MC_BT601) => YuvStandardMatrix::Bt601,
        Some(DAV1D_MC_SMPTE240) => YuvStandardMatrix::Smpte240,
        Some(DAV1D_MC_BT2020_NCL) | Some(DAV1D_MC_BT2020_CL) => YuvStandardMatrix::Bt2020,
        _ => YuvStandardMatrix::Bt601,
    }
}

fn plane_dims_and_stride(pic: &Dav1dPicture, plane_idx: usize) -> Result<(usize, usize, usize), LumenError> {
    let (ss_hor, ss_ver) = match (plane_idx != 0, pic.p.layout) {
        (false, _) | (true, DAV1D_PIXEL_LAYOUT_I444) => (0u8, 0u8),
        (true, DAV1D_PIXEL_LAYOUT_I420) => (1, 1),
        (true, DAV1D_PIXEL_LAYOUT_I422) => (1, 0),
        (true, _) => return Err(LumenError::Decode("AVIF unsupported pixel layout".into())),
    };
    let w = (pic.p.w as usize + usize::from(ss_hor)) >> ss_hor;
    let h = (pic.p.h as usize + usize::from(ss_ver)) >> ss_ver;
    let stride_bytes = pic.stride[usize::from(plane_idx != 0)];
    if stride_bytes <= 0 || w == 0 || h == 0 {
        return Err(LumenError::Decode("AVIF invalid plane geometry".into()));
    }
    Ok((w, h, stride_bytes as usize))
}

fn read_plane_u8(pic: &Dav1dPicture, plane_idx: usize) -> Result<(&[u8], u32), LumenError> {
    let (_, h, stride_bytes) = plane_dims_and_stride(pic, plane_idx)?;
    let ptr = pic.data[plane_idx]
        .ok_or_else(|| LumenError::Decode("AVIF missing plane data".into()))?;
    let slice = unsafe { std::slice::from_raw_parts(ptr.as_ptr().cast::<u8>(), stride_bytes * h) };
    Ok((slice, stride_bytes as u32))
}

fn read_plane_u16(pic: &Dav1dPicture, plane_idx: usize) -> Result<(Vec<u16>, u32), LumenError> {
    let (w, h, stride_bytes) = plane_dims_and_stride(pic, plane_idx)?;
    let ptr = pic.data[plane_idx]
        .ok_or_else(|| LumenError::Decode("AVIF missing plane data".into()))?;
    let raw = unsafe { std::slice::from_raw_parts(ptr.as_ptr().cast::<u8>(), stride_bytes * h) };
    let mut out = vec![0u16; w * h];
    for y in 0..h {
        let row = &raw[y * stride_bytes..y * stride_bytes + w * 2];
        for (x, pair) in row.as_chunks::<2>().0.iter().enumerate() {
            out[y * w + x] = u16::from_ne_bytes(*pair);
        }
    }
    Ok((out, w as u32))
}

#[inline]
fn luma8_to_u8(val: u8, range: YuvRange) -> u8 {
    match range {
        YuvRange::Full => val,
        YuvRange::Limited => (((val as i32 - 16).max(0) * 255 + 109) / 219).min(255) as u8,
    }
}

#[inline]
fn luma16_to_u8(val: u16, bpc: i32, range: YuvRange) -> u8 {
    let shift = (bpc - 8).max(0) as u32;
    match range {
        YuvRange::Full => (val >> shift).min(255) as u8,
        YuvRange::Limited => {
            let max_limited = (219i32 << shift).max(1);
            let min_limited = 16i32 << shift;
            (((val as i32 - min_limited).max(0) * 255 + max_limited / 2) / max_limited)
                .min(255) as u8
        }
    }
}

fn convert_dav1d_picture_to_bgra(pic: &Dav1dPicture) -> Result<Vec<u8>, LumenError> {
    let w = pic.p.w as u32;
    let h = pic.p.h as u32;
    let bpc = pic.p.bpc;
    let layout = pic.p.layout;
    let range = picture_range(pic);
    let mtrx = picture_matrix(pic);
    let std_matrix = yuv_standard_matrix(mtrx);
    let dst_stride = w * 4;
    let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];

    if bpc <= 8 {
        let (y_plane, y_stride) = read_plane_u8(pic, 0)?;
        if layout == DAV1D_PIXEL_LAYOUT_I400 {
            for row in 0..h as usize {
                let s = row * y_stride as usize;
                let d = row * dst_stride as usize;
                for x in 0..w as usize {
                    let g = luma8_to_u8(y_plane[s + x], range);
                    bgra[d + x * 4..d + x * 4 + 4].copy_from_slice(&[g, g, g, 255]);
                }
            }
            return Ok(bgra);
        }

        let (u_plane, u_stride) = read_plane_u8(pic, 1)?;
        let (v_plane, v_stride) = read_plane_u8(pic, 2)?;
        let planar = YuvPlanarImage {
            y_plane,
            y_stride,
            u_plane,
            u_stride,
            v_plane,
            v_stride,
            width: w,
            height: h,
        };

        let yuv_res = match (mtrx, layout) {
            (Some(DAV1D_MC_IDENTITY), DAV1D_PIXEL_LAYOUT_I444) => {
                let r = yuv::gbr_to_rgba(&planar, &mut bgra, dst_stride, range);
                if r.is_ok() {
                    swap_rb_in_place(&mut bgra);
                }
                r
            }
            (Some(DAV1D_MC_SMPTE_YCGCO), DAV1D_PIXEL_LAYOUT_I444) => {
                let r = yuv::ycgco444_to_rgba(&planar, &mut bgra, dst_stride, range);
                if r.is_ok() {
                    swap_rb_in_place(&mut bgra);
                }
                r
            }
            (Some(DAV1D_MC_SMPTE_YCGCO), DAV1D_PIXEL_LAYOUT_I422) => {
                let r = yuv::ycgco422_to_rgba(&planar, &mut bgra, dst_stride, range);
                if r.is_ok() {
                    swap_rb_in_place(&mut bgra);
                }
                r
            }
            (Some(DAV1D_MC_SMPTE_YCGCO), DAV1D_PIXEL_LAYOUT_I420) => {
                let r = yuv::ycgco420_to_rgba(&planar, &mut bgra, dst_stride, range);
                if r.is_ok() {
                    swap_rb_in_place(&mut bgra);
                }
                r
            }
            (_, DAV1D_PIXEL_LAYOUT_I420) => {
                yuv::yuv420_to_bgra(&planar, &mut bgra, dst_stride, range, std_matrix)
            }
            (_, DAV1D_PIXEL_LAYOUT_I422) => {
                yuv::yuv422_to_bgra(&planar, &mut bgra, dst_stride, range, std_matrix)
            }
            (_, DAV1D_PIXEL_LAYOUT_I444) => {
                yuv::yuv444_to_bgra(&planar, &mut bgra, dst_stride, range, std_matrix)
            }
            _ => return Err(LumenError::Decode("AVIF unsupported 8-bit layout".into())),
        };
        yuv_res.map_err(|e| LumenError::Decode(format!("AVIF YUV->BGRA failed: {e}")))?;
        return Ok(bgra);
    }

    // 10-bit / 12-bit path.
    let (y_plane, y_stride) = read_plane_u16(pic, 0)?;
    if layout == DAV1D_PIXEL_LAYOUT_I400 {
        for row in 0..h as usize {
            let s = row * y_stride as usize;
            let d = row * dst_stride as usize;
            for x in 0..w as usize {
                let g = luma16_to_u8(y_plane[s + x], bpc, range);
                bgra[d + x * 4..d + x * 4 + 4].copy_from_slice(&[g, g, g, 255]);
            }
        }
        return Ok(bgra);
    }

    let (u_plane, u_stride) = read_plane_u16(pic, 1)?;
    let (v_plane, v_stride) = read_plane_u16(pic, 2)?;
    let planar = YuvPlanarImage {
        y_plane: &y_plane,
        y_stride,
        u_plane: &u_plane,
        u_stride,
        v_plane: &v_plane,
        v_stride,
        width: w,
        height: h,
    };

    let yuv_res = match (bpc, layout) {
        (10, DAV1D_PIXEL_LAYOUT_I420) => {
            yuv::i010_to_bgra(&planar, &mut bgra, dst_stride, range, std_matrix)
        }
        (10, DAV1D_PIXEL_LAYOUT_I422) => {
            yuv::i210_to_bgra(&planar, &mut bgra, dst_stride, range, std_matrix)
        }
        (10, DAV1D_PIXEL_LAYOUT_I444) => {
            let r = yuv::i410_to_rgba(&planar, &mut bgra, dst_stride, range, std_matrix);
            if r.is_ok() {
                swap_rb_in_place(&mut bgra);
            }
            r
        }
        (12, DAV1D_PIXEL_LAYOUT_I420) => {
            yuv::i012_to_bgra(&planar, &mut bgra, dst_stride, range, std_matrix)
        }
        (12, DAV1D_PIXEL_LAYOUT_I422) => {
            yuv::i212_to_bgra(&planar, &mut bgra, dst_stride, range, std_matrix)
        }
        (12, DAV1D_PIXEL_LAYOUT_I444) => {
            let r = yuv::i412_to_rgba(&planar, &mut bgra, dst_stride, range, std_matrix);
            if r.is_ok() {
                swap_rb_in_place(&mut bgra);
            }
            r
        }
        _ => {
            return Err(LumenError::Decode(format!(
                "AVIF unsupported bit depth/layout: {bpc}-bit"
            )));
        }
    };
    yuv_res.map_err(|e| LumenError::Decode(format!("AVIF high-bit YUV->BGRA failed: {e}")))?;
    Ok(bgra)
}

fn apply_alpha_plane(
    alpha_pic: &Dav1dPicture,
    bgra: &mut [u8],
    w: u32,
    h: u32,
    premultiplied: bool,
) -> Result<(), LumenError> {
    let aw = (alpha_pic.p.w as u32).min(w) as usize;
    let ah = (alpha_pic.p.h as u32).min(h) as usize;
    let range = picture_range(alpha_pic);
    let bpc = alpha_pic.p.bpc;
    let row_stride = w as usize * 4;

    if bpc <= 8 {
        let (y_plane, y_stride) = read_plane_u8(alpha_pic, 0)?;
        for row in 0..ah {
            let s = row * y_stride as usize;
            let d = row * row_stride;
            for x in 0..aw {
                let a = luma8_to_u8(y_plane[s + x], range);
                let px = &mut bgra[d + x * 4..d + x * 4 + 4];
                px[3] = a;
                if premultiplied && a > 0 && a < 255 {
                    let a_u32 = a as u32;
                    px[0] = ((px[0] as u32 * 255 + a_u32 / 2) / a_u32).min(255) as u8;
                    px[1] = ((px[1] as u32 * 255 + a_u32 / 2) / a_u32).min(255) as u8;
                    px[2] = ((px[2] as u32 * 255 + a_u32 / 2) / a_u32).min(255) as u8;
                }
            }
        }
    } else {
        let (y_plane, y_stride) = read_plane_u16(alpha_pic, 0)?;
        for row in 0..ah {
            let s = row * y_stride as usize;
            let d = row * row_stride;
            for x in 0..aw {
                let a = luma16_to_u8(y_plane[s + x], bpc, range);
                let px = &mut bgra[d + x * 4..d + x * 4 + 4];
                px[3] = a;
                if premultiplied && a > 0 && a < 255 {
                    let a_u32 = a as u32;
                    px[0] = ((px[0] as u32 * 255 + a_u32 / 2) / a_u32).min(255) as u8;
                    px[1] = ((px[1] as u32 * 255 + a_u32 / 2) / a_u32).min(255) as u8;
                    px[2] = ((px[2] as u32 * 255 + a_u32 / 2) / a_u32).min(255) as u8;
                }
            }
        }
    }
    Ok(())
}

/// Minimal recursive ISOBMFF scanner for `colr` boxes of type `prof` or `rICC`.
fn extract_isobmff_icc_profile(bytes: &[u8]) -> Option<Vec<u8>> {
    scan_boxes(bytes, 0)
}

fn scan_boxes(data: &[u8], depth: u8) -> Option<Vec<u8>> {
    if depth > 6 {
        return None;
    }
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let size32 = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]])
            as u64;
        let kind = &data[pos + 4..pos + 8];
        let (header, box_size) = if size32 == 1 {
            if pos + 16 > data.len() {
                break;
            }
            let s64 = u64::from_be_bytes([
                data[pos + 8],
                data[pos + 9],
                data[pos + 10],
                data[pos + 11],
                data[pos + 12],
                data[pos + 13],
                data[pos + 14],
                data[pos + 15],
            ]);
            (16usize, s64)
        } else if size32 == 0 {
            (8usize, (data.len() - pos) as u64)
        } else {
            (8usize, size32)
        };

        if box_size < header as u64 {
            break;
        }
        let end = pos.saturating_add(box_size as usize).min(data.len());
        let payload = &data[pos + header..end];

        match kind {
            b"colr" if payload.len() > 4 => {
                let color_type = &payload[0..4];
                if color_type == b"prof" || color_type == b"rICC" {
                    return Some(payload[4..].to_vec());
                }
            }
            b"meta" if payload.len() > 4 => {
                if let Some(found) = scan_boxes(&payload[4..], depth + 1) {
                    return Some(found);
                }
            }
            b"iprp" | b"ipco" => {
                if let Some(found) = scan_boxes(payload, depth + 1) {
                    return Some(found);
                }
            }
            _ => {}
        }

        if end <= pos {
            break;
        }
        pos = end;
    }
    None
}
