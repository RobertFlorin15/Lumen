use gpui::{Bounds, Pixels, Window, fill, point, px, rgba, size};
use lumen_core::HistogramData;

use crate::theme::LumenTheme;

pub const INSPECTOR_WIDTH_PX: f32 = 300.0;

/// Formats a byte count into a concise human-readable string (e.g. `4.2 MB`).
pub fn format_file_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Normalizes a histogram bin count to `0.0..=1.0` under linear or logarithmic scaling.
pub fn normalize_hist_bin(count: u32, max_count: u32, log_scale: bool) -> f32 {
    if count == 0 || max_count == 0 {
        return 0.0;
    }
    if log_scale {
        let num = (1.0 + count as f32).ln();
        let den = (1.0 + max_count as f32).ln();
        if den <= 0.0 {
            0.0
        } else {
            (num / den).clamp(0.0, 1.0)
        }
    } else {
        (count as f32 / max_count as f32).clamp(0.0, 1.0)
    }
}

/// Renders a live 256-bin RGB + Luminance histogram directly with GPU quads (zero bitmap alloc).
pub fn paint_histogram(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    hist: &HistogramData,
    log_scale: bool,
    theme: &LumenTheme,
) {
    let x0 = bounds.origin.x.as_f32();
    let y0 = bounds.origin.y.as_f32();
    let w = bounds.size.width.as_f32();
    let h = bounds.size.height.as_f32();
    if w <= 2.0 || h <= 2.0 {
        return;
    }

    window.paint_quad(fill(bounds, theme.canvas_bg));

    // Subtle quarter-grid vertical guides.
    let guide_color = if theme.kind.is_dark() {
        rgba(0xFFFFFF12)
    } else {
        rgba(0x00000012)
    };
    for frac in [0.25_f32, 0.5, 0.75] {
        let gx = x0 + w * frac;
        window.paint_quad(fill(
            Bounds::new(point(px(gx), px(y0)), size(px(1.0), px(h))),
            guide_color,
        ));
    }

    let max_c = hist.max_count;
    if max_c == 0 {
        return;
    }

    let bin_w = (w / 256.0).max(1.0);
    let r_col = rgba(0xEF444466);
    let g_col = rgba(0x22C55E66);
    let b_col = rgba(0x3B82F666);
    let l_col = if theme.kind.is_dark() {
        rgba(0xF8FAFC88)
    } else {
        rgba(0x0F172A66)
    };

    for i in 0..256 {
        let bx = x0 + (i as f32 / 256.0) * w;
        for (val, col) in [
            (hist.red[i], r_col),
            (hist.green[i], g_col),
            (hist.blue[i], b_col),
        ] {
            let norm = normalize_hist_bin(val, max_c, log_scale);
            if norm > 0.005 {
                let bh = norm * h;
                window.paint_quad(fill(
                    Bounds::new(point(px(bx), px(y0 + h - bh)), size(px(bin_w), px(bh))),
                    col,
                ));
            }
        }
        let ln = normalize_hist_bin(hist.luma[i], max_c, log_scale);
        if ln > 0.005 {
            let lh = ln * h;
            // Draw crisp 1.5px crest + faint body for luminance so RGB remains visible.
            window.paint_quad(fill(
                Bounds::new(point(px(bx), px(y0 + h - lh)), size(px(bin_w), px(1.5))),
                l_col,
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_file_sizes_cleanly() {
        assert_eq!(format_file_size(512), "512 B");
        assert_eq!(format_file_size(2048), "2.0 KB");
        assert_eq!(format_file_size(5 * 1024 * 1024), "5.00 MB");
    }

    #[test]
    fn histogram_normalization_handles_linear_and_log() {
        assert_eq!(normalize_hist_bin(0, 100, false), 0.0);
        assert!((normalize_hist_bin(50, 100, false) - 0.5).abs() < 1e-4);
        assert!((normalize_hist_bin(100, 100, true) - 1.0).abs() < 1e-4);
        assert!(normalize_hist_bin(10, 100, true) > normalize_hist_bin(10, 100, false));
    }
}
