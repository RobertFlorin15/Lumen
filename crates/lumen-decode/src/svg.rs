use std::sync::{Arc, OnceLock};

use lumen_core::{
    DecodedFrame, LumenError, PixelFormat, RotationQuarter, TIER2_TILE_SIZE, TileCoord, TileSource,
    TransformState,
};
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::{FontdbResolver, Options, Resolvers, Tree};

static FONT_RESOLVER: OnceLock<FontdbResolver> = OnceLock::new();

fn system_font_resolver() -> &'static FontdbResolver {
    FONT_RESOLVER.get_or_init(FontdbResolver::system)
}

/// Vector SVG/SVGZ tile source retaining `Arc<usvg::Tree>` for razor-sharp re-rasterization
/// at any zoom bucket.
pub struct SvgTileSource {
    tree: Arc<Tree>,
    base_width: u32,
    base_height: u32,
    source_bytes_len: usize,
}

fn svg_needs_system_fonts(bytes: &[u8]) -> bool {
    if bytes.len() >= 2 && bytes[0] == 0x1F && bytes[1] == 0x8B {
        return true;
    }
    contains_ascii_ignore_case(bytes, b"<text") || contains_ascii_ignore_case(bytes, b"<tspan")
}

fn contains_ascii_ignore_case(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

impl SvgTileSource {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, LumenError> {
        let opt = Options::default();
        let resolvers = if svg_needs_system_fonts(bytes) {
            Resolvers {
                font: system_font_resolver(),
                ..Resolvers::default()
            }
        } else {
            Resolvers::default()
        };
        let tree = Tree::from_data(bytes, &opt, &resolvers)
            .map_err(|e| LumenError::Decode(format!("SVG parse failed: {e}")))?;
        let size = tree.size();
        let base_width = size.width().ceil().max(1.0) as u32;
        let base_height = size.height().ceil().max(1.0) as u32;
        Ok(Self {
            tree: Arc::new(tree),
            base_width,
            base_height,
            source_bytes_len: bytes.len(),
        })
    }

    pub fn base_size(&self) -> (u32, u32) {
        (self.base_width, self.base_height)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_region(
        &self,
        pix_w: u32,
        pix_h: u32,
        scale_x: f32,
        scale_y: f32,
        transform: TransformState,
        offset_x: f32,
        offset_y: f32,
    ) -> Result<DecodedFrame, LumenError> {
        let pw = pix_w.max(1);
        let ph = pix_h.max(1);
        let mut pixmap = Pixmap::new(pw, ph)
            .ok_or_else(|| LumenError::Decode(format!("SVG pixmap alloc failed for {pw}x{ph}")))?;

        let scaled_w = self.tree.size().width() * scale_x;
        let scaled_h = self.tree.size().height() * scale_y;

        // Build base scale -> rotation -> flip -> tile translation transform.
        let mut xf = Transform::from_scale(scale_x, scale_y);
        let (rw, rh) = match transform.rotation {
            RotationQuarter::Deg0 => (scaled_w, scaled_h),
            RotationQuarter::Deg90 => {
                xf = xf.post_rotate(90.0).post_translate(scaled_h, 0.0);
                (scaled_h, scaled_w)
            }
            RotationQuarter::Deg180 => {
                xf = xf.post_rotate(180.0).post_translate(scaled_w, scaled_h);
                (scaled_w, scaled_h)
            }
            RotationQuarter::Deg270 => {
                xf = xf.post_rotate(270.0).post_translate(0.0, scaled_w);
                (scaled_h, scaled_w)
            }
        };
        if transform.flip_h {
            xf = xf.post_scale(-1.0, 1.0).post_translate(rw, 0.0);
        }
        if transform.flip_v {
            xf = xf.post_scale(1.0, -1.0).post_translate(0.0, rh);
        }
        if offset_x != 0.0 || offset_y != 0.0 {
            xf = xf.post_translate(-offset_x, -offset_y);
        }

        resvg::render(&self.tree, xf, &mut pixmap.as_mut());
        let bgra = premul_rgba_to_straight_bgra(pixmap.data());
        Ok(DecodedFrame {
            width: pw,
            height: ph,
            format: PixelFormat::Bgra8,
            pixels: Arc::new(bgra),
            delay: None,
        })
    }
}

/// Converts `tiny_skia` premultiplied RGBA8 pixels into straight BGRA8 for GPUI `RenderImage`.
pub fn premul_rgba_to_straight_bgra(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len());
    for px in src.as_chunks::<4>().0 {
        let a = px[3];
        if a == 0 {
            out.extend_from_slice(&[0, 0, 0, 0]);
        } else if a == 255 {
            out.extend_from_slice(&[px[2], px[1], px[0], 255]);
        } else {
            let a_u32 = a as u32;
            let unpremul = |c: u8| -> u8 { (((c as u32 * 255) + (a_u32 / 2)) / a_u32).min(255) as u8 };
            out.extend_from_slice(&[unpremul(px[2]), unpremul(px[1]), unpremul(px[0]), a]);
        }
    }
    out
}

impl TileSource for SvgTileSource {
    fn native_size(&self) -> (u32, u32) {
        (self.base_width, self.base_height)
    }

    fn tile_size(&self) -> u32 {
        TIER2_TILE_SIZE
    }

    fn is_vector(&self) -> bool {
        true
    }

    fn render_viewport_frame(
        &self,
        target_w: u32,
        target_h: u32,
        transform: TransformState,
        _high_quality: bool,
    ) -> Result<DecodedFrame, LumenError> {
        let (eff_w, eff_h) = transform.effective_size(self.base_width, self.base_height);
        let tw = target_w.max(1) as f32;
        let th = target_h.max(1) as f32;
        let scale = (tw / eff_w.max(1) as f32).min(th / eff_h.max(1) as f32);
        let pix_w = (eff_w as f32 * scale).round().max(1.0) as u32;
        let pix_h = (eff_h as f32 * scale).round().max(1.0) as u32;
        let sx = (if transform.rotation.swaps_axes() {
            pix_h as f32 / self.tree.size().width().max(1.0)
        } else {
            pix_w as f32 / self.tree.size().width().max(1.0)
        })
        .max(1e-4);
        let sy = (if transform.rotation.swaps_axes() {
            pix_w as f32 / self.tree.size().height().max(1.0)
        } else {
            pix_h as f32 / self.tree.size().height().max(1.0)
        })
        .max(1e-4);
        self.render_region(pix_w, pix_h, sx, sy, transform, 0.0, 0.0)
    }

    fn render_tile(&self, coord: TileCoord) -> Result<DecodedFrame, LumenError> {
        self.render_tile_transformed(coord, TransformState::default())
    }

    fn render_tile_transformed(
        &self,
        coord: TileCoord,
        transform: TransformState,
    ) -> Result<DecodedFrame, LumenError> {
        let bucket = (coord.zoom_bucket_hundredths as f32 / 100.0).max(0.1);
        let (eff_w, eff_h) = transform.effective_size(self.base_width, self.base_height);
        let virt_w = (eff_w as f32 * bucket).ceil().max(1.0) as u32;
        let virt_h = (eff_h as f32 * bucket).ceil().max(1.0) as u32;

        let ts = self.tile_size();
        let x0 = coord.col.saturating_mul(ts);
        let y0 = coord.row.saturating_mul(ts);
        if x0 >= virt_w || y0 >= virt_h {
            return Err(LumenError::Decode(format!(
                "SVG tile ({}, {}) out of bounds for {virt_w}x{virt_h}",
                coord.col, coord.row
            )));
        }

        let tw = ts.min(virt_w - x0);
        let th = ts.min(virt_h - y0);
        let sx = (self.base_width as f32 * bucket) / self.tree.size().width().max(1.0);
        let sy = (self.base_height as f32 * bucket) / self.tree.size().height().max(1.0);
        self.render_region(tw, th, sx, sy, transform, x0 as f32, y0 as f32)
    }

    fn sample_region(&self, x: u32, y: u32, w: u32, h: u32) -> Option<Vec<[u8; 4]>> {
        if x >= self.base_width || y >= self.base_height || w == 0 || h == 0 {
            return None;
        }
        let rw = w.min(self.base_width - x);
        let rh = h.min(self.base_height - y);
        let frame = self
            .render_region(
                rw,
                rh,
                self.base_width as f32 / self.tree.size().width().max(1.0),
                self.base_height as f32 / self.tree.size().height().max(1.0),
                TransformState::default(),
                x as f32,
                y as f32,
            )
            .ok()?;
        Some(
            frame
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| [p[2], p[1], p[0], p[3]])
                .collect(),
        )
    }

    fn sample_region_transformed(
        &self,
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        transform: TransformState,
    ) -> Option<Vec<[u8; 4]>> {
        if w == 0 || h == 0 {
            return None;
        }
        let sx = self.base_width as f32 / self.tree.size().width().max(1.0);
        let sy = self.base_height as f32 / self.tree.size().height().max(1.0);
        let frame = self
            .render_region(w, h, sx, sy, transform, x as f32, y as f32)
            .ok()?;
        let (eff_w, eff_h) = transform.effective_size(self.base_width, self.base_height);
        let mut out = vec![[0u8; 4]; (w as usize).saturating_mul(h as usize)];
        let chunks = frame.pixels.as_chunks::<4>().0;
        for dy in 0..h as i32 {
            let py = y + dy;
            if py < 0 || py >= eff_h as i32 {
                continue;
            }
            for dx in 0..w as i32 {
                let px = x + dx;
                if px < 0 || px >= eff_w as i32 {
                    continue;
                }
                let idx = (dy as usize) * (w as usize) + (dx as usize);
                if let Some(p) = chunks.get(idx) {
                    out[idx] = [p[2], p[1], p[0], p[3]];
                }
            }
        }
        Some(out)
    }

    fn estimated_bytes(&self) -> usize {
        self.source_bytes_len.max(64 * 1024)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn premul_unpremultiplies_and_swaps_rb() {
        // Premultiplied red at ~50% alpha: R=128, G=0, B=0, A=128 -> straight BGRA [0, 0, 255, 128]
        let out = premul_rgba_to_straight_bgra(&[128, 0, 0, 128, 0, 0, 0, 0, 10, 20, 30, 255]);
        assert_eq!(&out[0..4], &[0, 0, 255, 128]);
        assert_eq!(&out[4..8], &[0, 0, 0, 0]);
        assert_eq!(&out[8..12], &[30, 20, 10, 255]);
    }

    #[test]
    fn svg_renders_viewport_and_2x_vector_tile() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50">
            <rect x="0" y="0" width="100" height="50" fill="#ff0000"/>
            <rect x="50" y="0" width="50" height="50" fill="#0000ff"/>
        </svg>"##;
        let src = SvgTileSource::from_bytes(svg).unwrap();
        assert!(src.is_vector());
        assert_eq!(src.native_size(), (100, 50));

        let vp = src
            .render_viewport_frame(200, 100, TransformState::default(), true)
            .unwrap();
        assert_eq!((vp.width, vp.height), (200, 100));
        // Left pixel is red in BGRA: [0, 0, 255, 255]
        assert_eq!(&vp.pixels[0..4], &[0, 0, 255, 255]);

        let tile = src
            .render_tile_transformed(
                TileCoord {
                    col: 0,
                    row: 0,
                    zoom_bucket_hundredths: 200,
                },
                TransformState::default(),
            )
            .unwrap();
        assert_eq!((tile.width, tile.height), (200, 100));
        let right_idx = (50 * 200 + 180) * 4;
        assert_eq!(&tile.pixels[right_idx..right_idx + 4], &[255, 0, 0, 255]);
    }

    #[test]
    fn svg_skips_system_font_scan_without_text_and_supports_text_svg() {
        let no_text = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
            <rect width="16" height="16" fill="#00ff00"/>
        </svg>"##;
        assert!(!svg_needs_system_fonts(no_text));
        let src = SvgTileSource::from_bytes(no_text).unwrap();
        let vp = src
            .render_viewport_frame(16, 16, TransformState::default(), true)
            .unwrap();
        assert_eq!(&vp.pixels[0..4], &[0, 255, 0, 255]);

        let with_text = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="32">
            <text x="4" y="20" font-size="14" fill="#ffffff">Hi</text>
        </svg>"##;
        assert!(svg_needs_system_fonts(with_text));
        let text_src = SvgTileSource::from_bytes(with_text).unwrap();
        let text_vp = text_src
            .render_viewport_frame(64, 32, TransformState::default(), true)
            .unwrap();
        assert_eq!((text_vp.width, text_vp.height), (64, 32));
    }
}
