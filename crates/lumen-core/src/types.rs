use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::traits::TileSource;

/// Stable cache identifier invalidated automatically when file metadata changes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ImageKey {
    pub path: PathBuf,
    pub modified: Option<SystemTime>,
    pub byte_len: u64,
}

impl ImageKey {
    pub fn from_path_and_meta(path: PathBuf, modified: Option<SystemTime>, byte_len: u64) -> Self {
        Self {
            path,
            modified,
            byte_len,
        }
    }

    pub fn from_path_only(path: PathBuf) -> Self {
        Self {
            path,
            modified: None,
            byte_len: 0,
        }
    }
}

/// Supported and planned image container formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageFormat {
    Jpeg,
    Png,
    WebP,
    Gif,
    Svg,
    Jxl,
    Avif,
    Heif,
    Raw,
    Tiff,
    Bmp,
    Ico,
    Qoi,
    Tga,
    Other,
}

impl ImageFormat {
    /// Classifies a format from a file extension (case-insensitive, with or without leading dot).
    pub fn from_extension(ext: &str) -> Self {
        let ext = ext.strip_prefix('.').unwrap_or(ext);
        match ext.to_ascii_lowercase().as_str() {
            "jpg" | "jpeg" | "jpe" | "jfif" => Self::Jpeg,
            "png" | "apng" => Self::Png,
            "webp" => Self::WebP,
            "gif" => Self::Gif,
            "svg" | "svgz" => Self::Svg,
            "jxl" => Self::Jxl,
            "avif" => Self::Avif,
            "heic" | "heif" | "hif" => Self::Heif,
            "cr2" | "cr3" | "nef" | "arw" | "dng" | "orf" | "raf" | "rw2" | "pef" | "srw" => {
                Self::Raw
            }
            "tif" | "tiff" => Self::Tiff,
            "bmp" | "dib" => Self::Bmp,
            "ico" | "cur" => Self::Ico,
            "qoi" => Self::Qoi,
            "tga" => Self::Tga,
            _ => Self::Other,
        }
    }

    /// Returns true if this extension is recognized as a decodable image format in the current build.
    pub fn is_supported_extension(ext: &str) -> bool {
        matches!(
            Self::from_extension(ext),
            Self::Jpeg
                | Self::Png
                | Self::WebP
                | Self::Gif
                | Self::Svg
                | Self::Jxl
                | Self::Avif
                | Self::Heif
                | Self::Raw
                | Self::Tiff
                | Self::Bmp
                | Self::Ico
                | Self::Qoi
                | Self::Tga
        )
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Jpeg => "JPEG",
            Self::Png => "PNG",
            Self::WebP => "WebP",
            Self::Gif => "GIF",
            Self::Svg => "SVG",
            Self::Jxl => "JPEG XL",
            Self::Avif => "AVIF",
            Self::Heif => "HEIF",
            Self::Raw => "RAW",
            Self::Tiff => "TIFF",
            Self::Bmp => "BMP",
            Self::Ico => "ICO",
            Self::Qoi => "QOI",
            Self::Tga => "TGA",
            Self::Other => "Image",
        }
    }
}

/// EXIF Orientation tag values (1..=8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum ExifOrientation {
    #[default]
    Normal = 1,
    FlipHorizontal = 2,
    Rotate180 = 3,
    FlipVertical = 4,
    Transpose = 5,
    Rotate90 = 6,
    Transverse = 7,
    Rotate270 = 8,
}

impl ExifOrientation {
    pub fn from_u16(value: u16) -> Self {
        match value {
            2 => Self::FlipHorizontal,
            3 => Self::Rotate180,
            4 => Self::FlipVertical,
            5 => Self::Transpose,
            6 => Self::Rotate90,
            7 => Self::Transverse,
            8 => Self::Rotate270,
            _ => Self::Normal,
        }
    }

    pub fn swaps_axes(self) -> bool {
        matches!(
            self,
            Self::Transpose | Self::Rotate90 | Self::Transverse | Self::Rotate270
        )
    }

    pub fn oriented_dimensions(self, width: u32, height: u32) -> (u32, u32) {
        if self.swaps_axes() {
            (height, width)
        } else {
            (width, height)
        }
    }
}

/// Quarter-turn rotation steps for non-destructive viewport viewing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum RotationQuarter {
    #[default]
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

impl RotationQuarter {
    pub fn cw(self) -> Self {
        match self {
            Self::Deg0 => Self::Deg90,
            Self::Deg90 => Self::Deg180,
            Self::Deg180 => Self::Deg270,
            Self::Deg270 => Self::Deg0,
        }
    }

    pub fn ccw(self) -> Self {
        match self {
            Self::Deg0 => Self::Deg270,
            Self::Deg90 => Self::Deg0,
            Self::Deg180 => Self::Deg90,
            Self::Deg270 => Self::Deg180,
        }
    }

    pub fn swaps_axes(self) -> bool {
        matches!(self, Self::Deg90 | Self::Deg270)
    }

    pub fn degrees(self) -> u16 {
        match self {
            Self::Deg0 => 0,
            Self::Deg90 => 90,
            Self::Deg180 => 180,
            Self::Deg270 => 270,
        }
    }
}

/// Non-destructive interactive transform applied on top of EXIF orientation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct TransformState {
    pub rotation: RotationQuarter,
    pub flip_h: bool,
    pub flip_v: bool,
}

impl TransformState {
    pub fn is_identity(self) -> bool {
        self.rotation == RotationQuarter::Deg0 && !self.flip_h && !self.flip_v
    }

    pub fn rotate_cw(&mut self) {
        self.rotation = self.rotation.cw();
    }

    pub fn rotate_ccw(&mut self) {
        self.rotation = self.rotation.ccw();
    }

    pub fn toggle_flip_h(&mut self) {
        self.flip_h = !self.flip_h;
    }

    pub fn toggle_flip_v(&mut self) {
        self.flip_v = !self.flip_v;
    }

    pub fn effective_size(self, width: u32, height: u32) -> (u32, u32) {
        if self.rotation.swaps_axes() {
            (height, width)
        } else {
            (width, height)
        }
    }
}

/// Pixel channel layout for rasterized frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// Native GPUI `RenderImage` layout (blue, green, red, alpha).
    Bgra8,
    /// Standard RGBA layout (red, green, blue, alpha).
    Rgba8,
}

/// A rasterized image frame ready for display or packing into `gpui::RenderImage`.
#[derive(Clone)]
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    /// Exactly `width * height * 4` bytes; `Arc<Vec<u8>>` enables zero-copy sharing and move-out.
    pub pixels: Arc<Vec<u8>>,
    /// Playback duration for animated images (GIF / APNG / WebP).
    pub delay: Option<Duration>,
}

impl std::fmt::Debug for DecodedFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecodedFrame")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("format", &self.format)
            .field("bytes", &self.pixels.len())
            .field("delay", &self.delay)
            .finish()
    }
}

impl DecodedFrame {
    pub fn byte_len(&self) -> usize {
        self.pixels.len()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ColorSpaceInfo {
    #[default]
    SRgb,
    DisplayP3,
    AdobeRgb,
    IccProfile {
        description: String,
    },
    Unknown,
}

impl ColorSpaceInfo {
    pub fn badge_label(&self) -> Option<String> {
        match self {
            Self::SRgb | Self::Unknown => None,
            Self::DisplayP3 => Some("Display P3".into()),
            Self::AdobeRgb => Some("Adobe RGB".into()),
            Self::IccProfile { description } => (!description.is_empty()).then(|| description.clone()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProbeInfo {
    pub format: ImageFormat,
    pub native_width: u32,
    pub native_height: u32,
    pub orientation: ExifOrientation,
    pub has_alpha: bool,
    pub is_animated: bool,
    pub color_space: ColorSpaceInfo,
    pub is_raw_preview_available: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RawDecodeMode {
    #[default]
    FastEmbeddedPreview,
    FullDemosaic,
}

#[derive(Debug, Clone)]
pub struct DecodeRequest {
    pub key: ImageKey,
    pub target_viewport_px: Option<(u32, u32)>,
    pub raw_mode: RawDecodeMode,
    pub apply_icc_to_srgb: bool,
    pub apply_exif_orientation: bool,
}

impl DecodeRequest {
    pub fn fast_viewport(key: ImageKey, target_viewport_px: (u32, u32)) -> Self {
        Self {
            key,
            target_viewport_px: Some(target_viewport_px),
            raw_mode: RawDecodeMode::FastEmbeddedPreview,
            apply_icc_to_srgb: true,
            apply_exif_orientation: true,
        }
    }
}

/// Coordinates identifying a fixed-size tile inside a Tier-2 tiled source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TileCoord {
    pub col: u32,
    pub row: u32,
    /// Zoom bucket scaled by 100 (100 = 1:1 native pixels, 200 = 200%, etc.).
    pub zoom_bucket_hundredths: u32,
}

/// Full decoded asset cached in `LruImageCache`.
pub struct DecodedAsset {
    pub key: ImageKey,
    pub info: ProbeInfo,
    pub source: Arc<dyn TileSource>,
    pub initial_frame: Option<DecodedFrame>,
}

impl std::fmt::Debug for DecodedAsset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecodedAsset")
            .field("key", &self.key)
            .field("info", &self.info)
            .field("estimated_bytes", &self.source.estimated_bytes())
            .field("has_initial_frame", &self.initial_frame.is_some())
            .finish()
    }
}

#[derive(Debug, Clone, Default)]
pub struct ExifMetadata {
    pub camera_make: Option<String>,
    pub camera_model: Option<String>,
    pub lens_model: Option<String>,
    pub focal_length: Option<String>,
    pub aperture: Option<String>,
    pub shutter_speed: Option<String>,
    pub iso: Option<String>,
    pub date_taken: Option<String>,
    pub width: u32,
    pub height: u32,
    pub file_size_bytes: u64,
    pub orientation: ExifOrientation,
    pub color_space: ColorSpaceInfo,
}

#[derive(Debug, Clone)]
pub struct HistogramData {
    pub red: [u32; 256],
    pub green: [u32; 256],
    pub blue: [u32; 256],
    pub luma: [u32; 256],
    pub max_count: u32,
}

impl Default for HistogramData {
    fn default() -> Self {
        Self {
            red: [0; 256],
            green: [0; 256],
            blue: [0; 256],
            luma: [0; 256],
            max_count: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Png,
    Jpeg,
    WebP,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CropRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub struct ExportRequest {
    pub output_path: PathBuf,
    pub format: ExportFormat,
    /// Quality in `1..=100` (used by JPEG and lossy WebP).
    pub quality: u8,
    pub crop: Option<CropRect>,
    pub transform: TransformState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderEntry {
    pub path: PathBuf,
    pub file_name: String,
    pub modified: Option<SystemTime>,
    pub byte_len: u64,
}

impl FolderEntry {
    pub fn image_key(&self) -> ImageKey {
        ImageKey {
            path: self.path.clone(),
            modified: self.modified,
            byte_len: self.byte_len,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortOrder {
    #[default]
    NaturalNameAsc,
    NaturalNameDesc,
    ModifiedDesc,
    ModifiedAsc,
    SizeDesc,
    SizeAsc,
}

#[derive(Debug, Clone)]
pub enum FolderEvent {
    Changed,
}

/// Receipt returned by XDG Trash deletion so Undo restore is atomic and instant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashReceipt {
    pub original_path: PathBuf,
    pub trashed_file_path: PathBuf,
    pub trashinfo_path: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThumbnailSize {
    Normal, // 128px max edge
    Large,  // 256px max edge
}

impl ThumbnailSize {
    pub fn max_edge_px(self) -> u32 {
        match self {
            Self::Normal => 128,
            Self::Large => 256,
        }
    }

    pub fn subdir_name(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Large => "large",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PortalColorScheme {
    #[default]
    NoPreference,
    PreferDark,
    PreferLight,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PortalAppearance {
    pub color_scheme: PortalColorScheme,
    pub accent_rgb: Option<(f32, f32, f32)>,
}

#[derive(Debug, Clone)]
pub enum ClipboardPayload {
    Text(String),
    PngBytes(Vec<u8>),
    FileUri(PathBuf),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrintOutcome {
    Sent,
    Cancelled,
}

/// A magnified square RGBA8 pixel patch centered on `(center_x, center_y)` for the Color Picker loupe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PixelSamplePatch {
    pub center_x: u32,
    pub center_y: u32,
    pub side: u32,
    pub pixels: Vec<[u8; 4]>,
    pub center_rgba: [u8; 4],
}

impl PixelSamplePatch {
    pub fn hex_rgb(&self) -> String {
        let [r, g, b, _] = self.center_rgba;
        format!("#{r:02X}{g:02X}{b:02X}")
    }

    pub fn css_rgb(&self) -> String {
        let [r, g, b, _] = self.center_rgba;
        format!("rgb({r}, {g}, {b})")
    }

    pub fn css_hsl(&self) -> String {
        let [r8, g8, b8, _] = self.center_rgba;
        let r = r8 as f32 / 255.0;
        let g = g8 as f32 / 255.0;
        let b = b8 as f32 / 255.0;
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let delta = max - min;
        let l = (max + min) * 0.5;
        let (h, s) = if delta < 1e-6 {
            (0.0, 0.0)
        } else {
            let s = delta / (1.0 - (2.0 * l - 1.0).abs()).max(1e-6);
            let h = if (max - r).abs() < 1e-6 {
                60.0 * (((g - b) / delta).rem_euclid(6.0))
            } else if (max - g).abs() < 1e-6 {
                60.0 * (((b - r) / delta) + 2.0)
            } else {
                60.0 * (((r - g) / delta) + 4.0)
            };
            (h, s)
        };
        format!(
            "hsl({}, {}%, {}%)",
            h.round() as i32,
            (s * 100.0).round() as i32,
            (l * 100.0).round() as i32
        )
    }
}

/// Visual layout for dual-image Compare Mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompareLayout {
    SideBySide,
    #[default]
    SplitSlider,
}

/// Aspect ratio presets for non-destructive quick cropping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CropAspect {
    #[default]
    Free,
    Square1x1,
    Ratio4x3,
    Ratio3x2,
    Ratio16x9,
}

impl CropAspect {
    pub const ALL: [CropAspect; 5] = [
        Self::Free,
        Self::Square1x1,
        Self::Ratio4x3,
        Self::Ratio3x2,
        Self::Ratio16x9,
    ];

    pub fn ratio(self) -> Option<(u32, u32)> {
        match self {
            Self::Free => None,
            Self::Square1x1 => Some((1, 1)),
            Self::Ratio4x3 => Some((4, 3)),
            Self::Ratio3x2 => Some((3, 2)),
            Self::Ratio16x9 => Some((16, 9)),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Free => "Free",
            Self::Square1x1 => "1:1",
            Self::Ratio4x3 => "4:3",
            Self::Ratio3x2 => "3:2",
            Self::Ratio16x9 => "16:9",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CacheStats {
    pub entries: usize,
    pub pinned_entries: usize,
    pub used_bytes: usize,
    pub budget_bytes: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixel_sample_formats_hex_rgb_hsl() {
        let patch = PixelSamplePatch {
            center_x: 0,
            center_y: 0,
            side: 1,
            pixels: vec![[255, 0, 128, 255]],
            center_rgba: [255, 0, 128, 255],
        };
        assert_eq!(patch.hex_rgb(), "#FF0080");
        assert_eq!(patch.css_rgb(), "rgb(255, 0, 128)");
        assert_eq!(patch.css_hsl(), "hsl(330, 100%, 50%)");

        let gray = PixelSamplePatch {
            center_x: 0,
            center_y: 0,
            side: 1,
            pixels: vec![[128, 128, 128, 255]],
            center_rgba: [128, 128, 128, 255],
        };
        assert_eq!(gray.css_hsl(), "hsl(0, 0%, 50%)");
    }
}
