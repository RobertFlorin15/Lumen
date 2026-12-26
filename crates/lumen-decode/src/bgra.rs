use lumen_core::{ExifOrientation, RotationQuarter, TransformState};

/// Swaps R and B channels in-place for an RGBA8/BGRA8 buffer.
#[inline]
pub fn swap_rb_in_place(buf: &mut [u8]) {
    for px in buf.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
}

/// Converts packed RGB8 to BGRA8 (opaque alpha = 255).
pub fn rgb_to_bgra(rgb: &[u8]) -> Vec<u8> {
    let chunks = rgb.as_chunks::<3>().0;
    let mut out = vec![0u8; chunks.len() * 4];
    for (dst, src) in out.as_chunks_mut::<4>().0.iter_mut().zip(chunks) {
        *dst = [src[2], src[1], src[0], 255];
    }
    out
}

/// Converts Luma8 (grayscale) to BGRA8 (opaque alpha = 255).
pub fn luma_to_bgra(luma: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; luma.len() * 4];
    for (dst, &g) in out.as_chunks_mut::<4>().0.iter_mut().zip(luma) {
        *dst = [g, g, g, 255];
    }
    out
}

/// Converts LumaA8 (grayscale + alpha) to BGRA8.
pub fn lumaa_to_bgra(lumaa: &[u8]) -> Vec<u8> {
    let chunks = lumaa.as_chunks::<2>().0;
    let mut out = vec![0u8; chunks.len() * 4];
    for (dst, src) in out.as_chunks_mut::<4>().0.iter_mut().zip(chunks) {
        let g = src[0];
        let a = src[1];
        *dst = [g, g, g, a];
    }
    out
}

/// Converts RGBA8 to BGRA8 by returning a newly allocated buffer (or swapping in place).
pub fn rgba_vec_to_bgra(mut rgba: Vec<u8>) -> Vec<u8> {
    swap_rb_in_place(&mut rgba);
    rgba
}

/// Applies an EXIF orientation (1..=8) to a tightly packed 4-byte-per-pixel buffer.
pub fn apply_exif_orientation_bgra(
    width: u32,
    height: u32,
    src: Vec<u8>,
    orientation: ExifOrientation,
) -> (u32, u32, Vec<u8>) {
    if orientation == ExifOrientation::Normal || width == 0 || height == 0 {
        return (width, height, src);
    }

    let w = width as usize;
    let h = height as usize;
    let (dst_w, dst_h) = orientation.oriented_dimensions(width, height);
    let dw = dst_w as usize;
    let mut dst = vec![0u8; dw * (dst_h as usize) * 4];

    for y in 0..h {
        let src_row = y * w * 4;
        for x in 0..w {
            let (nx, ny) = match orientation {
                ExifOrientation::Normal => (x, y),
                ExifOrientation::FlipHorizontal => (w - 1 - x, y),
                ExifOrientation::Rotate180 => (w - 1 - x, h - 1 - y),
                ExifOrientation::FlipVertical => (x, h - 1 - y),
                ExifOrientation::Transpose => (y, x),
                ExifOrientation::Rotate90 => (h - 1 - y, x),
                ExifOrientation::Transverse => (h - 1 - y, w - 1 - x),
                ExifOrientation::Rotate270 => (y, w - 1 - x),
            };
            let si = src_row + x * 4;
            let di = (ny * dw + nx) * 4;
            dst[di..di + 4].copy_from_slice(&src[si..si + 4]);
        }
    }

    (dst_w, dst_h, dst)
}

/// Applies a non-destructive interactive rotation + flip to a 4-byte-per-pixel buffer.
pub fn apply_transform_bgra(
    width: u32,
    height: u32,
    src: &[u8],
    transform: TransformState,
) -> (u32, u32, Vec<u8>) {
    if transform.is_identity() || width == 0 || height == 0 {
        return (width, height, src.to_vec());
    }

    let w = width as usize;
    let h = height as usize;
    let (dst_w, dst_h) = transform.effective_size(width, height);
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let mut dst = vec![0u8; dw * dh * 4];

    for y in 0..h {
        let src_row = y * w * 4;
        for x in 0..w {
            // Rotate first, then apply horizontal/vertical flips in display space.
            let (mut rx, mut ry) = match transform.rotation {
                RotationQuarter::Deg0 => (x, y),
                RotationQuarter::Deg90 => (h - 1 - y, x),
                RotationQuarter::Deg180 => (w - 1 - x, h - 1 - y),
                RotationQuarter::Deg270 => (y, w - 1 - x),
            };
            if transform.flip_h {
                rx = dw - 1 - rx;
            }
            if transform.flip_v {
                ry = dh - 1 - ry;
            }
            let si = src_row + x * 4;
            let di = (ry * dw + rx) * 4;
            dst[di..di + 4].copy_from_slice(&src[si..si + 4]);
        }
    }

    (dst_w, dst_h, dst)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(r: u8, g: u8, b: u8, a: u8) -> [u8; 4] {
        [b, g, r, a]
    }

    fn grid_2x2() -> Vec<u8> {
        // [R, G]
        // [B, W]
        [
            px(255, 0, 0, 255),
            px(0, 255, 0, 255),
            px(0, 0, 255, 255),
            px(255, 255, 255, 255),
        ]
        .concat()
    }

    #[test]
    fn exif_orientations_transform_2x2_and_rect_correctly() {
        let cases = [
            (
                ExifOrientation::Normal,
                [
                    px(255, 0, 0, 255),
                    px(0, 255, 0, 255),
                    px(0, 0, 255, 255),
                    px(255, 255, 255, 255),
                ],
            ),
            (
                ExifOrientation::FlipHorizontal,
                [
                    px(0, 255, 0, 255),
                    px(255, 0, 0, 255),
                    px(255, 255, 255, 255),
                    px(0, 0, 255, 255),
                ],
            ),
            (
                ExifOrientation::Rotate180,
                [
                    px(255, 255, 255, 255),
                    px(0, 0, 255, 255),
                    px(0, 255, 0, 255),
                    px(255, 0, 0, 255),
                ],
            ),
            (
                ExifOrientation::FlipVertical,
                [
                    px(0, 0, 255, 255),
                    px(255, 255, 255, 255),
                    px(255, 0, 0, 255),
                    px(0, 255, 0, 255),
                ],
            ),
            (
                ExifOrientation::Transpose,
                [
                    px(255, 0, 0, 255),
                    px(0, 0, 255, 255),
                    px(0, 255, 0, 255),
                    px(255, 255, 255, 255),
                ],
            ),
            (
                ExifOrientation::Rotate90,
                [
                    px(0, 0, 255, 255),
                    px(255, 0, 0, 255),
                    px(255, 255, 255, 255),
                    px(0, 255, 0, 255),
                ],
            ),
            (
                ExifOrientation::Transverse,
                [
                    px(255, 255, 255, 255),
                    px(0, 255, 0, 255),
                    px(0, 0, 255, 255),
                    px(255, 0, 0, 255),
                ],
            ),
            (
                ExifOrientation::Rotate270,
                [
                    px(0, 255, 0, 255),
                    px(255, 255, 255, 255),
                    px(255, 0, 0, 255),
                    px(0, 0, 255, 255),
                ],
            ),
        ];

        for (orient, expected) in cases {
            let (w, h, out) = apply_exif_orientation_bgra(2, 2, grid_2x2(), orient);
            assert_eq!((w, h), (2, 2));
            assert_eq!(out, expected.concat(), "mismatch for {orient:?}");
        }

        // Rectangular 3x2 rotated 90° should become 2x3
        let rect = vec![0u8; 3 * 2 * 4];
        let (w, h, out) = apply_exif_orientation_bgra(3, 2, rect, ExifOrientation::Rotate90);
        assert_eq!((w, h), (2, 3));
        assert_eq!(out.len(), 2 * 3 * 4);
    }

    #[test]
    fn interactive_transform_rotate_and_flip() {
        let mut t = TransformState::default();
        t.rotate_cw();
        let (w, h, out) = apply_transform_bgra(2, 2, &grid_2x2(), t);
        assert_eq!((w, h), (2, 2));
        // Rot90: [B, R; W, G]
        assert_eq!(
            out,
            [
                px(0, 0, 255, 255),
                px(255, 0, 0, 255),
                px(255, 255, 255, 255),
                px(0, 255, 0, 255)
            ]
            .concat()
        );

        t.toggle_flip_h();
        let (_, _, flipped) = apply_transform_bgra(2, 2, &grid_2x2(), t);
        assert_eq!(
            flipped,
            [
                px(255, 0, 0, 255),
                px(0, 0, 255, 255),
                px(0, 255, 0, 255),
                px(255, 255, 255, 255)
            ]
            .concat()
        );
    }
}
