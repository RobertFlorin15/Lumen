use std::sync::Arc;

use lumen_core::{
    DecodedFrame, LumenError, PixelFormat, RotationQuarter, TIER2_TILE_SIZE, TileCoord, TileSource,
    TransformState,
};

use crate::bgra::apply_transform_bgra;
use crate::resize::resize_u8x4;

/// Maximum total byte size of a scaled animation sequence pushed to the GPU atlas.
const MAX_ANIM_ATLAS_BYTES: usize = 48 * 1024 * 1024;

/// In-memory BGRA8 raster source supporting SIMD Tier-1 viewport frames, transform-aware
/// Tier-2 tile slicing, and exact RGBA pixel sampling for the Color Picker.
pub struct RasterTileSource {
    pub width: u32,
    pub height: u32,
    pub bgra: Arc<[u8]>,
}

impl RasterTileSource {
    pub fn new(width: u32, height: u32, bgra: Vec<u8>) -> Self {
        Self {
            width,
            height,
            bgra: Arc::from(bgra),
        }
    }
}

impl TileSource for RasterTileSource {
    fn native_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn tile_size(&self) -> u32 {
        TIER2_TILE_SIZE
    }

    fn render_viewport_frame(
        &self,
        target_w: u32,
        target_h: u32,
        transform: TransformState,
        high_quality: bool,
    ) -> Result<DecodedFrame, LumenError> {
        render_bgra_viewport_frame(
            self.width,
            self.height,
            &self.bgra,
            target_w,
            target_h,
            transform,
            high_quality,
        )
    }

    fn render_tile(&self, coord: TileCoord) -> Result<DecodedFrame, LumenError> {
        self.render_tile_transformed(coord, TransformState::default())
    }

    fn render_tile_transformed(
        &self,
        coord: TileCoord,
        transform: TransformState,
    ) -> Result<DecodedFrame, LumenError> {
        slice_bgra_tile_transformed(
            self.width,
            self.height,
            &self.bgra,
            self.tile_size(),
            coord,
            transform,
        )
    }

    fn sample_region(&self, x: u32, y: u32, w: u32, h: u32) -> Option<Vec<[u8; 4]>> {
        sample_bgra_region(self.width, self.height, &self.bgra, x, y, w, h)
    }

    fn sample_region_transformed(
        &self,
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        transform: TransformState,
    ) -> Option<Vec<[u8; 4]>> {
        sample_bgra_region_transformed(self.width, self.height, &self.bgra, x, y, w, h, transform)
    }

    fn estimated_bytes(&self) -> usize {
        self.bgra.len()
    }
}

/// Multi-frame BGRA8 raster source for animated GIF, APNG, and animated WebP.
pub struct AnimatedTileSource {
    pub width: u32,
    pub height: u32,
    pub frames: Vec<DecodedFrame>,
    total_bytes: usize,
}

impl AnimatedTileSource {
    pub fn new(width: u32, height: u32, frames: Vec<DecodedFrame>) -> Self {
        let total_bytes = frames.iter().map(DecodedFrame::byte_len).sum();
        Self {
            width,
            height,
            frames,
            total_bytes,
        }
    }
}

impl TileSource for AnimatedTileSource {
    fn native_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn tile_size(&self) -> u32 {
        TIER2_TILE_SIZE
    }

    fn render_viewport_frame(
        &self,
        target_w: u32,
        target_h: u32,
        transform: TransformState,
        high_quality: bool,
    ) -> Result<DecodedFrame, LumenError> {
        let first = self
            .frames
            .first()
            .ok_or_else(|| LumenError::Decode("animated source has no frames".into()))?;
        render_bgra_viewport_frame(
            self.width,
            self.height,
            &first.pixels,
            target_w,
            target_h,
            transform,
            high_quality,
        )
    }

    fn render_tile(&self, coord: TileCoord) -> Result<DecodedFrame, LumenError> {
        self.render_tile_transformed(coord, TransformState::default())
    }

    fn render_tile_transformed(
        &self,
        coord: TileCoord,
        transform: TransformState,
    ) -> Result<DecodedFrame, LumenError> {
        let first = self
            .frames
            .first()
            .ok_or_else(|| LumenError::Decode("animated source has no frames".into()))?;
        slice_bgra_tile_transformed(
            self.width,
            self.height,
            &first.pixels,
            self.tile_size(),
            coord,
            transform,
        )
    }

    fn sample_region(&self, x: u32, y: u32, w: u32, h: u32) -> Option<Vec<[u8; 4]>> {
        let first = self.frames.first()?;
        sample_bgra_region(self.width, self.height, &first.pixels, x, y, w, h)
    }

    fn sample_region_transformed(
        &self,
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        transform: TransformState,
    ) -> Option<Vec<[u8; 4]>> {
        let first = self.frames.first()?;
        sample_bgra_region_transformed(self.width, self.height, &first.pixels, x, y, w, h, transform)
    }

    fn estimated_bytes(&self) -> usize {
        self.total_bytes
    }

    fn animation_frames(&self) -> Option<&[DecodedFrame]> {
        Some(&self.frames)
    }
}

/// Scales and transforms an animation sequence off-thread while keeping total atlas bytes bounded.
pub fn render_scaled_animation_frames(
    frames: &[DecodedFrame],
    target_w: u32,
    target_h: u32,
    transform: TransformState,
    high_quality: bool,
) -> Result<Vec<DecodedFrame>, LumenError> {
    if frames.is_empty() {
        return Ok(Vec::new());
    }
    let src_w = frames[0].width.max(1);
    let src_h = frames[0].height.max(1);
    let (eff_src_w, eff_src_h) = transform.effective_size(src_w, src_h);

    let fit_scale = (target_w.max(1) as f32 / eff_src_w as f32)
        .min(target_h.max(1) as f32 / eff_src_h as f32)
        .min(1.0);
    let mut out_w = (eff_src_w as f32 * fit_scale).round().max(1.0) as u32;
    let mut out_h = (eff_src_h as f32 * fit_scale).round().max(1.0) as u32;

    // Enforce bounded GPU atlas footprint for long high-res animations.
    let per_frame_budget = (MAX_ANIM_ATLAS_BYTES / frames.len().max(1)).max(64 * 1024);
    let cur_bytes = (out_w as usize).saturating_mul(out_h as usize).saturating_mul(4);
    if cur_bytes > per_frame_budget {
        let shrink = (per_frame_budget as f32 / cur_bytes as f32).sqrt();
        out_w = (out_w as f32 * shrink).floor().max(1.0) as u32;
        out_h = (out_h as f32 * shrink).floor().max(1.0) as u32;
    }

    let mut out = Vec::with_capacity(frames.len());
    for frame in frames {
        let mut rendered = render_bgra_viewport_frame(
            frame.width,
            frame.height,
            &frame.pixels,
            out_w,
            out_h,
            transform,
            high_quality,
        )?;
        rendered.delay = frame.delay;
        out.push(rendered);
    }
    Ok(out)
}

fn render_bgra_viewport_frame(
    src_w: u32,
    src_h: u32,
    bgra: &Arc<[u8]>,
    target_w: u32,
    target_h: u32,
    transform: TransformState,
    high_quality: bool,
) -> Result<DecodedFrame, LumenError> {
    let tw = target_w.max(1);
    let th = target_h.max(1);

    let (pre_w, pre_h) = if transform.rotation.swaps_axes() {
        (th.min(src_w), tw.min(src_h))
    } else {
        (tw.min(src_w), th.min(src_h))
    };

    let resized_or_src_owned;
    let base_slice: &[u8] = if pre_w == src_w && pre_h == src_h {
        bgra
    } else {
        resized_or_src_owned = resize_u8x4(src_w, src_h, bgra, pre_w, pre_h, high_quality)?;
        &resized_or_src_owned
    };

    if transform.is_identity() {
        let pixels = if pre_w == src_w && pre_h == src_h {
            Arc::clone(bgra)
        } else {
            Arc::from(base_slice)
        };
        return Ok(DecodedFrame {
            width: pre_w,
            height: pre_h,
            format: PixelFormat::Bgra8,
            pixels,
            delay: None,
        });
    }

    let (out_w, out_h, transformed) = apply_transform_bgra(pre_w, pre_h, base_slice, transform);
    Ok(DecodedFrame {
        width: out_w,
        height: out_h,
        format: PixelFormat::Bgra8,
        pixels: Arc::from(transformed),
        delay: None,
    })
}

/// Slices a single Tier-2 tile directly in post-transform display space using the inverse
/// of `(flip_h, flip_v, rotation)` so rotating a 100 MP image never clones the full buffer.
pub(crate) fn slice_bgra_tile_transformed(
    src_w: u32,
    src_h: u32,
    bgra: &[u8],
    tile_size: u32,
    coord: TileCoord,
    transform: TransformState,
) -> Result<DecodedFrame, LumenError> {
    let (eff_w, eff_h) = transform.effective_size(src_w, src_h);
    let x0 = coord.col.saturating_mul(tile_size);
    let y0 = coord.row.saturating_mul(tile_size);
    if x0 >= eff_w || y0 >= eff_h {
        return Err(LumenError::Decode(format!(
            "tile ({}, {}) out of bounds for {}x{}",
            coord.col, coord.row, eff_w, eff_h
        )));
    }

    let tw = tile_size.min(eff_w - x0);
    let th = tile_size.min(eff_h - y0);
    let src_stride = src_w as usize * 4;
    let row_bytes = tw as usize * 4;
    let mut buf = vec![0u8; row_bytes * th as usize];

    if transform.is_identity() {
        for row in 0..th as usize {
            let src_start = (y0 as usize + row) * src_stride + x0 as usize * 4;
            let dst_start = row * row_bytes;
            buf[dst_start..dst_start + row_bytes]
                .copy_from_slice(&bgra[src_start..src_start + row_bytes]);
        }
        return Ok(DecodedFrame {
            width: tw,
            height: th,
            format: PixelFormat::Bgra8,
            pixels: Arc::from(buf),
            delay: None,
        });
    }

    let sw = src_w as usize;
    let sh = src_h as usize;
    let ew = eff_w as usize;
    let eh = eff_h as usize;

    for dy in 0..th as usize {
        let mut py = y0 as usize + dy;
        if transform.flip_v {
            py = eh - 1 - py;
        }
        let dst_row = dy * row_bytes;
        for dx in 0..tw as usize {
            let mut px = x0 as usize + dx;
            if transform.flip_h {
                px = ew - 1 - px;
            }
            let (sx, sy) = match transform.rotation {
                RotationQuarter::Deg0 => (px, py),
                RotationQuarter::Deg90 => (py, sh - 1 - px),
                RotationQuarter::Deg180 => (sw - 1 - px, sh - 1 - py),
                RotationQuarter::Deg270 => (sw - 1 - py, px),
            };
            let si = sy * src_stride + sx * 4;
            let di = dst_row + dx * 4;
            buf[di..di + 4].copy_from_slice(&bgra[si..si + 4]);
        }
    }

    Ok(DecodedFrame {
        width: tw,
        height: th,
        format: PixelFormat::Bgra8,
        pixels: Arc::from(buf),
        delay: None,
    })
}

fn sample_bgra_region(
    width: u32,
    height: u32,
    bgra: &[u8],
    x: u32,
    y: u32,
    w: u32,
    h: u32,
) -> Option<Vec<[u8; 4]>> {
    if x >= width || y >= height || w == 0 || h == 0 {
        return None;
    }
    let x_end = (x + w).min(width);
    let y_end = (y + h).min(height);
    let mut out = Vec::with_capacity(((x_end - x) * (y_end - y)) as usize);
    let stride = width as usize * 4;
    for py in y..y_end {
        let row = py as usize * stride;
        for px in x..x_end {
            let i = row + px as usize * 4;
            out.push([bgra[i + 2], bgra[i + 1], bgra[i], bgra[i + 3]]);
        }
    }
    Some(out)
}

#[allow(clippy::too_many_arguments)]
fn sample_bgra_region_transformed(
    src_w: u32,
    src_h: u32,
    bgra: &[u8],
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    transform: TransformState,
) -> Option<Vec<[u8; 4]>> {
    if w == 0 || h == 0 || src_w == 0 || src_h == 0 {
        return None;
    }
    let (eff_w, eff_h) = transform.effective_size(src_w, src_h);
    let sw = src_w as usize;
    let sh = src_h as usize;
    let ew = eff_w as usize;
    let eh = eff_h as usize;
    let src_stride = sw * 4;
    let mut out = vec![[0u8; 4]; (w as usize).saturating_mul(h as usize)];

    for dy in 0..h as i32 {
        let py_raw = y + dy;
        if py_raw < 0 || py_raw >= eh as i32 {
            continue;
        }
        let mut py = py_raw as usize;
        if transform.flip_v {
            py = eh - 1 - py;
        }
        for dx in 0..w as i32 {
            let px_raw = x + dx;
            if px_raw < 0 || px_raw >= ew as i32 {
                continue;
            }
            let mut px = px_raw as usize;
            if transform.flip_h {
                px = ew - 1 - px;
            }
            let (sx, sy) = match transform.rotation {
                RotationQuarter::Deg0 => (px, py),
                RotationQuarter::Deg90 => (py, sh - 1 - px),
                RotationQuarter::Deg180 => (sw - 1 - px, sh - 1 - py),
                RotationQuarter::Deg270 => (sw - 1 - py, px),
            };
            let si = sy * src_stride + sx * 4;
            let di = (dy as usize) * (w as usize) + (dx as usize);
            out[di] = [bgra[si + 2], bgra[si + 1], bgra[si], bgra[si + 3]];
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transformed_tile_matches_full_transform() {
        let w = 7u32;
        let h = 5u32;
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                bgra.extend_from_slice(&[(x * 31) as u8, (y * 47) as u8, ((x + y) * 19) as u8, 255]);
            }
        }
        let src = RasterTileSource::new(w, h, bgra.clone());

        let transforms = [
            TransformState {
                rotation: RotationQuarter::Deg90,
                flip_h: false,
                flip_v: false,
            },
            TransformState {
                rotation: RotationQuarter::Deg180,
                flip_h: true,
                flip_v: false,
            },
            TransformState {
                rotation: RotationQuarter::Deg270,
                flip_h: false,
                flip_v: true,
            },
            TransformState {
                rotation: RotationQuarter::Deg0,
                flip_h: true,
                flip_v: true,
            },
        ];

        for t in transforms {
            let (ew, eh, expected) = apply_transform_bgra(w, h, &bgra, t);
            let tile = slice_bgra_tile_transformed(
                w,
                h,
                &bgra,
                4,
                TileCoord {
                    col: 0,
                    row: 0,
                    zoom_bucket_hundredths: 100,
                },
                t,
            )
            .unwrap();
            assert_eq!(tile.width, 4.min(ew));
            assert_eq!(tile.height, 4.min(eh));
            for dy in 0..tile.height as usize {
                for dx in 0..tile.width as usize {
                    let ti = (dy * tile.width as usize + dx) * 4;
                    let ei = (dy * ew as usize + dx) * 4;
                    assert_eq!(&tile.pixels[ti..ti + 4], &expected[ei..ei + 4], "mismatch for {t:?} at ({dx},{dy})");
                }
            }
            let _ = src.native_size();
        }
    }

    #[test]
    fn sample_transformed_handles_edges_and_rotation() {
        let w = 3u32;
        let h = 2u32;
        let mut bgra = Vec::new();
        for y in 0..h {
            for x in 0..w {
                bgra.extend_from_slice(&[y as u8 * 100, x as u8 * 50, 200, 255]);
            }
        }
        let t = TransformState {
            rotation: RotationQuarter::Deg90,
            flip_h: true,
            flip_v: false,
        };
        let (ew, eh, expected) = apply_transform_bgra(w, h, &bgra, t);
        let patch = sample_bgra_region_transformed(w, h, &bgra, -1, 0, 3, 3, t).unwrap();
        // Top-left (-1, 0) is out of bounds -> transparent.
        assert_eq!(patch[0], [0, 0, 0, 0]);
        // (0, 0) in display space sits at index 1 in our patch.
        let ei = 0;
        assert_eq!(
            patch[1],
            [expected[ei + 2], expected[ei + 1], expected[ei], expected[ei + 3]]
        );
        // Bottom-right (1, 2) inside 2x3 image is index 2*3 + 2 = 8.
        let ei2 = ((eh - 1) * ew + (ew - 1)) as usize * 4;
        assert_eq!(
            patch[8],
            [expected[ei2 + 2], expected[ei2 + 1], expected[ei2], expected[ei2 + 3]]
        );
    }
}
