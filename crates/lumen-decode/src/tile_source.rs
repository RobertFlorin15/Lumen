use std::sync::Arc;

use lumen_core::{
    DecodedFrame, LumenError, PixelFormat, TileCoord, TileSource, TransformState,
};

use crate::bgra::apply_transform_bgra;
use crate::resize::resize_u8x4;

/// In-memory BGRA8 raster source supporting SIMD Tier-1 viewport frames, Tier-2 tile slicing,
/// and exact RGBA pixel sampling for the Color Picker.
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
        512
    }

    fn render_viewport_frame(
        &self,
        target_w: u32,
        target_h: u32,
        transform: TransformState,
        high_quality: bool,
    ) -> Result<DecodedFrame, LumenError> {
        let tw = target_w.max(1);
        let th = target_h.max(1);

        // Downscale *before* rotating/flipping so interactive transforms run on viewport pixels
        // instead of full 24–100 MP source buffers.
        let (pre_w, pre_h) = if transform.rotation.swaps_axes() {
            (th.min(self.width), tw.min(self.height))
        } else {
            (tw.min(self.width), th.min(self.height))
        };

        let resized_or_src_owned;
        let base_slice: &[u8] = if pre_w == self.width && pre_h == self.height {
            &self.bgra
        } else {
            resized_or_src_owned =
                resize_u8x4(self.width, self.height, &self.bgra, pre_w, pre_h, high_quality)?;
            &resized_or_src_owned
        };

        if transform.is_identity() {
            let pixels = if pre_w == self.width && pre_h == self.height {
                Arc::clone(&self.bgra)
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

        let (out_w, out_h, transformed) =
            apply_transform_bgra(pre_w, pre_h, base_slice, transform);
        Ok(DecodedFrame {
            width: out_w,
            height: out_h,
            format: PixelFormat::Bgra8,
            pixels: Arc::from(transformed),
            delay: None,
        })
    }

    fn render_tile(&self, coord: TileCoord) -> Result<DecodedFrame, LumenError> {
        let ts = self.tile_size();
        let x0 = coord.col.saturating_mul(ts);
        let y0 = coord.row.saturating_mul(ts);
        if x0 >= self.width || y0 >= self.height {
            return Err(LumenError::Decode(format!(
                "tile ({}, {}) out of bounds for {}x{}",
                coord.col, coord.row, self.width, self.height
            )));
        }

        let tw = ts.min(self.width - x0);
        let th = ts.min(self.height - y0);
        let stride = self.width as usize * 4;
        let row_bytes = tw as usize * 4;
        let mut buf = vec![0u8; row_bytes * th as usize];

        for row in 0..th as usize {
            let src_start = (y0 as usize + row) * stride + x0 as usize * 4;
            let dst_start = row * row_bytes;
            buf[dst_start..dst_start + row_bytes]
                .copy_from_slice(&self.bgra[src_start..src_start + row_bytes]);
        }

        Ok(DecodedFrame {
            width: tw,
            height: th,
            format: PixelFormat::Bgra8,
            pixels: Arc::from(buf),
            delay: None,
        })
    }

    fn sample_region(&self, x: u32, y: u32, w: u32, h: u32) -> Option<Vec<[u8; 4]>> {
        if x >= self.width || y >= self.height || w == 0 || h == 0 {
            return None;
        }
        let x_end = (x + w).min(self.width);
        let y_end = (y + h).min(self.height);
        let mut out = Vec::with_capacity(((x_end - x) * (y_end - y)) as usize);
        let stride = self.width as usize * 4;
        for py in y..y_end {
            let row = py as usize * stride;
            for px in x..x_end {
                let i = row + px as usize * 4;
                // Convert stored BGRA8 back to RGBA8 for color inspection.
                out.push([
                    self.bgra[i + 2],
                    self.bgra[i + 1],
                    self.bgra[i],
                    self.bgra[i + 3],
                ]);
            }
        }
        Some(out)
    }

    fn estimated_bytes(&self) -> usize {
        self.bgra.len()
    }
}
