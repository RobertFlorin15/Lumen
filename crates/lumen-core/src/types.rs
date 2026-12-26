use std::path::{Path, PathBuf};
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
    Hdr,
    Exr,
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
            "hdr" | "pic" => Self::Hdr,
            "exr" => Self::Exr,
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
                | Self::Hdr
                | Self::Exr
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
            Self::Hdr => "HDR",
            Self::Exr => "EXR",
            Self::Other => "Image",
        }
    }

    /// Returns the primary MIME type(s) associated with this image format.
    pub fn mime_types(self) -> &'static [&'static str] {
        match self {
            Self::Jpeg => &["image/jpeg"],
            Self::Png => &["image/png", "image/apng"],
            Self::WebP => &["image/webp"],
            Self::Gif => &["image/gif"],
            Self::Svg => &["image/svg+xml", "image/svg+xml-compressed"],
            Self::Jxl => &["image/jxl"],
            Self::Avif => &["image/avif"],
            Self::Heif => &["image/heic", "image/heif"],
            Self::Raw => &[
                "image/x-canon-cr2",
                "image/x-canon-cr3",
                "image/x-nikon-nef",
                "image/x-sony-arw",
                "image/x-adobe-dng",
                "image/x-olympus-orf",
                "image/x-fuji-raf",
                "image/x-panasonic-rw2",
                "image/x-pentax-pef",
                "image/x-samsung-srw",
            ],
            Self::Tiff => &["image/tiff"],
            Self::Bmp => &["image/bmp", "image/x-ms-bmp"],
            Self::Ico => &["image/vnd.microsoft.icon", "image/x-icon"],
            Self::Qoi => &["image/qoi"],
            Self::Tga => &["image/x-tga"],
            Self::Hdr => &["image/vnd.radiance"],
            Self::Exr => &["image/x-exr"],
            Self::Other => &["image/*"],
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

    /// Applies an EXIF orientation to a 2×2 reference grid `[TL, TR, BL, BR]`.
    fn apply_grid(self, g: [u8; 4]) -> [u8; 4] {
        match self {
            Self::Normal => [g[0], g[1], g[2], g[3]],
            Self::FlipHorizontal => [g[1], g[0], g[3], g[2]],
            Self::Rotate180 => [g[3], g[2], g[1], g[0]],
            Self::FlipVertical => [g[2], g[3], g[0], g[1]],
            Self::Transpose => [g[0], g[2], g[1], g[3]],
            Self::Rotate90 => [g[2], g[0], g[3], g[1]],
            Self::Transverse => [g[3], g[1], g[2], g[0]],
            Self::Rotate270 => [g[1], g[3], g[0], g[2]],
        }
    }

    /// Composes `self` (applied first) with an interactive `TransformState` (applied second)
    /// in the D4 dihedral group, returning the equivalent single EXIF Orientation tag (`1..=8`).
    pub fn compose(self, transform: TransformState) -> Self {
        let mut g = self.apply_grid([0, 1, 2, 3]);
        g = match transform.rotation {
            RotationQuarter::Deg0 => g,
            RotationQuarter::Deg90 => Self::Rotate90.apply_grid(g),
            RotationQuarter::Deg180 => Self::Rotate180.apply_grid(g),
            RotationQuarter::Deg270 => Self::Rotate270.apply_grid(g),
        };
        if transform.flip_h {
            g = Self::FlipHorizontal.apply_grid(g);
        }
        if transform.flip_v {
            g = Self::FlipVertical.apply_grid(g);
        }
        for candidate in [
            Self::Normal,
            Self::FlipHorizontal,
            Self::Rotate180,
            Self::FlipVertical,
            Self::Transpose,
            Self::Rotate90,
            Self::Transverse,
            Self::Rotate270,
        ] {
            if candidate.apply_grid([0, 1, 2, 3]) == g {
                return candidate;
            }
        }
        Self::Normal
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
    pub exposure_bias: Option<String>,
    pub metering_mode: Option<String>,
    pub flash: Option<String>,
    pub white_balance: Option<String>,
    pub software: Option<String>,
    pub copyright: Option<String>,
    pub gps_lat_lon: Option<(f64, f64)>,
    pub all_tags: Vec<(String, String)>,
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

impl ExportFormat {
    /// Infers export format from a destination file path's extension.
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?;
        match ext.to_ascii_lowercase().as_str() {
            "png" => Some(Self::Png),
            "jpg" | "jpeg" | "jpe" => Some(Self::Jpeg),
            "webp" => Some(Self::WebP),
            _ => None,
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::WebP => "webp",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CropRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Vector / blur / text annotation tools for Screenshot Markup mode (`A`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnnotationTool {
    Arrow,
    Rect,
    Line,
    Highlight,
    Blur,
    Text,
}

impl AnnotationTool {
    pub const ALL: [AnnotationTool; 6] = [
        Self::Arrow,
        Self::Rect,
        Self::Line,
        Self::Highlight,
        Self::Blur,
        Self::Text,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Arrow => "Arrow",
            Self::Rect => "Rect",
            Self::Line => "Line",
            Self::Highlight => "Highlight",
            Self::Blur => "Blur",
            Self::Text => "Text",
        }
    }
}

/// Accent palette used by Screenshot Markup annotations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AnnotationColor {
    #[default]
    Red,
    Amber,
    Green,
    Blue,
    White,
    Black,
}

impl AnnotationColor {
    pub const ALL: [AnnotationColor; 6] = [
        Self::Red,
        Self::Amber,
        Self::Green,
        Self::Blue,
        Self::White,
        Self::Black,
    ];

    pub fn rgba(self) -> [u8; 4] {
        match self {
            Self::Red => [0xEF, 0x44, 0x44, 0xFF],
            Self::Amber => [0xF5, 0x9E, 0x0B, 0xFF],
            Self::Green => [0x22, 0xC5, 0x5E, 0xFF],
            Self::Blue => [0x3B, 0x82, 0xF6, 0xFF],
            Self::White => [0xF8, 0xFA, 0xFC, 0xFF],
            Self::Black => [0x0F, 0x17, 0x2A, 0xFF],
        }
    }

    pub fn hex_u32(self) -> u32 {
        let [r, g, b, a] = self.rgba();
        ((r as u32) << 24) | ((g as u32) << 16) | ((b as u32) << 8) | (a as u32)
    }
}

/// A single non-destructive markup item stored in post-transform image pixel coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct AnnotationItem {
    pub tool: AnnotationTool,
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub color: AnnotationColor,
    pub stroke_px: f32,
    pub text: String,
}

/// Culling flag stored persistently in `user.xdg.tags`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CullFlag {
    #[default]
    Unflagged,
    Picked,
    Rejected,
}

/// Per-image culling state (flag + 0..=5 star rating).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PhotoTriage {
    pub flag: CullFlag,
    pub rating: u8,
}

impl PhotoTriage {
    pub fn with_rating(mut self, rating: u8) -> Self {
        self.rating = rating.min(5);
        self
    }

    pub fn is_empty(self) -> bool {
        self.flag == CullFlag::Unflagged && self.rating == 0
    }

    pub fn stars_label(self) -> String {
        if self.rating == 0 {
            return String::new();
        }
        "★".repeat(self.rating.min(5) as usize)
    }
}

/// Grid Overview filter mode for rapid culling workflows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GridFilter {
    #[default]
    All,
    Picked,
    Rejected,
    Rated,
}

impl GridFilter {
    pub fn next(self) -> Self {
        match self {
            Self::All => Self::Picked,
            Self::Picked => Self::Rejected,
            Self::Rejected => Self::Rated,
            Self::Rated => Self::All,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Picked => "Picked",
            Self::Rejected => "Rejected",
            Self::Rated => "Rated",
        }
    }

    pub fn matches(self, triage: PhotoTriage) -> bool {
        match self {
            Self::All => true,
            Self::Picked => triage.flag == CullFlag::Picked,
            Self::Rejected => triage.flag == CullFlag::Rejected,
            Self::Rated => triage.rating > 0,
        }
    }
}

/// Result returned by permanent save (`Ctrl+S`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveOutcome {
    LosslessExifPatched(PathBuf),
    SavedCopy(PathBuf),
}

#[derive(Debug, Clone)]
pub struct ExportRequest {
    pub output_path: PathBuf,
    pub format: ExportFormat,
    /// Quality in `1..=100` (used by JPEG and lossy WebP).
    pub quality: u8,
    pub crop: Option<CropRect>,
    pub transform: TransformState,
    pub annotations: Vec<AnnotationItem>,
    pub strip_metadata: bool,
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

impl SortOrder {
    pub const ALL: [SortOrder; 6] = [
        Self::NaturalNameAsc,
        Self::NaturalNameDesc,
        Self::ModifiedDesc,
        Self::ModifiedAsc,
        Self::SizeDesc,
        Self::SizeAsc,
    ];

    pub fn next(self) -> Self {
        match self {
            Self::NaturalNameAsc => Self::NaturalNameDesc,
            Self::NaturalNameDesc => Self::ModifiedDesc,
            Self::ModifiedDesc => Self::ModifiedAsc,
            Self::ModifiedAsc => Self::SizeDesc,
            Self::SizeDesc => Self::SizeAsc,
            Self::SizeAsc => Self::NaturalNameAsc,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::NaturalNameAsc => "Name A→Z",
            Self::NaturalNameDesc => "Name Z→A",
            Self::ModifiedDesc => "Newest",
            Self::ModifiedAsc => "Oldest",
            Self::SizeDesc => "Largest",
            Self::SizeAsc => "Smallest",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::NaturalNameAsc => "name-asc",
            Self::NaturalNameDesc => "name-desc",
            Self::ModifiedDesc => "modified-desc",
            Self::ModifiedAsc => "modified-asc",
            Self::SizeDesc => "size-desc",
            Self::SizeAsc => "size-asc",
        }
    }

    pub fn from_slug(slug: &str) -> Option<Self> {
        match slug.trim().to_ascii_lowercase().as_str() {
            "name-asc" | "name_asc" | "natural-name-asc" => Some(Self::NaturalNameAsc),
            "name-desc" | "name_desc" | "natural-name-desc" => Some(Self::NaturalNameDesc),
            "modified-desc" | "modified_desc" | "newest" => Some(Self::ModifiedDesc),
            "modified-asc" | "modified_asc" | "oldest" => Some(Self::ModifiedAsc),
            "size-desc" | "size_desc" | "largest" => Some(Self::SizeDesc),
            "size-asc" | "size_asc" | "smallest" => Some(Self::SizeAsc),
            _ => None,
        }
    }
}

/// Transparency backdrop style rendered behind images with an alpha channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CheckerboardStyle {
    #[default]
    Default,
    Subtle,
    HighContrast,
    Solid,
}

impl CheckerboardStyle {
    pub const ALL: [CheckerboardStyle; 4] = [
        Self::Default,
        Self::Subtle,
        Self::HighContrast,
        Self::Solid,
    ];

    pub fn next(self) -> Self {
        match self {
            Self::Default => Self::Subtle,
            Self::Subtle => Self::HighContrast,
            Self::HighContrast => Self::Solid,
            Self::Solid => Self::Default,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "Checkerboard",
            Self::Subtle => "Subtle",
            Self::HighContrast => "High Contrast",
            Self::Solid => "Solid",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Subtle => "subtle",
            Self::HighContrast => "high-contrast",
            Self::Solid => "solid",
        }
    }

    pub fn from_slug(slug: &str) -> Option<Self> {
        match slug.trim().to_ascii_lowercase().as_str() {
            "default" | "checkerboard" => Some(Self::Default),
            "subtle" => Some(Self::Subtle),
            "high-contrast" | "high_contrast" | "contrast" => Some(Self::HighContrast),
            "solid" | "none" => Some(Self::Solid),
            _ => None,
        }
    }
}

/// Persistent user configuration loaded from `~/.config/lumen/config.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LumenConfig {
    pub theme_mode: String,
    pub sort_order: SortOrder,
    pub show_filmstrip: bool,
    pub slideshow_interval_secs: u32,
    pub checkerboard_style: CheckerboardStyle,
    pub ram_budget_mib: usize,
    pub gpu_budget_mib: usize,
    pub single_instance: bool,
    pub auto_detect_qr: bool,
}

impl Default for LumenConfig {
    fn default() -> Self {
        Self {
            theme_mode: "auto".to_string(),
            sort_order: SortOrder::NaturalNameAsc,
            show_filmstrip: false,
            slideshow_interval_secs: 4,
            checkerboard_style: CheckerboardStyle::Default,
            ram_budget_mib: 384,
            gpu_budget_mib: 128,
            single_instance: false,
            auto_detect_qr: true,
        }
    }
}

/// Decoded payload extracted from an on-image QR code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrPayload {
    pub content: String,
    pub is_url: bool,
}

impl QrPayload {
    pub fn new(content: String) -> Self {
        let trimmed = content.trim().to_string();
        let lower = trimmed.to_ascii_lowercase();
        let is_url = lower.starts_with("https://") || lower.starts_with("http://");
        Self {
            content: trimmed,
            is_url,
        }
    }
}

/// A visually similar photo in the current folder ranked by perceptual dHash Hamming distance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimilarityMatch {
    pub path: PathBuf,
    pub distance: u32,
}

impl LumenConfig {
    /// Clamps numeric fields into safe operational ranges.
    pub fn clamp(&mut self) {
        self.slideshow_interval_secs = self.slideshow_interval_secs.clamp(1, 60);
        self.ram_budget_mib = self.ram_budget_mib.clamp(64, 4096);
        self.gpu_budget_mib = self.gpu_budget_mib.clamp(32, 1024);
    }
}

/// Outcome returned by the Freedesktop Wallpaper Portal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WallpaperOutcome {
    Set,
    Cancelled,
}

/// Installed desktop application capable of opening an image format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalAppEntry {
    pub desktop_id: String,
    pub name: String,
    pub generic_name: Option<String>,
    pub exec: String,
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
    FileUris(Vec<PathBuf>),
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

    #[test]
    fn sort_order_and_checkerboard_roundtrip_slugs_and_cycle() {
        let mut s = SortOrder::NaturalNameAsc;
        for _ in 0..SortOrder::ALL.len() {
            assert_eq!(SortOrder::from_slug(s.slug()), Some(s));
            assert!(!s.label().is_empty());
            s = s.next();
        }
        assert_eq!(s, SortOrder::NaturalNameAsc);

        let mut c = CheckerboardStyle::Default;
        for _ in 0..CheckerboardStyle::ALL.len() {
            assert_eq!(CheckerboardStyle::from_slug(c.slug()), Some(c));
            assert!(!c.label().is_empty());
            c = c.next();
        }
        assert_eq!(c, CheckerboardStyle::Default);
    }

    #[test]
    fn export_format_infers_from_path_and_mime_types_present() {
        assert_eq!(ExportFormat::from_path(Path::new("/tmp/a.png")), Some(ExportFormat::Png));
        assert_eq!(ExportFormat::from_path(Path::new("/tmp/a.JPEG")), Some(ExportFormat::Jpeg));
        assert_eq!(ExportFormat::from_path(Path::new("/tmp/a.webp")), Some(ExportFormat::WebP));
        assert_eq!(ExportFormat::from_path(Path::new("/tmp/a.heic")), None);
        assert!(ImageFormat::Heif.mime_types().contains(&"image/heic"));
        assert!(ImageFormat::Jpeg.mime_types().contains(&"image/jpeg"));

        let mut cfg = LumenConfig {
            slideshow_interval_secs: 0,
            ram_budget_mib: 16,
            gpu_budget_mib: 8192,
            ..LumenConfig::default()
        };
        cfg.clamp();
        assert_eq!(cfg.slideshow_interval_secs, 1);
        assert_eq!(cfg.ram_budget_mib, 64);
        assert_eq!(cfg.gpu_budget_mib, 1024);
    }

    #[test]
    fn exif_orientation_compose_covers_all_64_d4_pairs() {
        let all = [
            ExifOrientation::Normal,
            ExifOrientation::FlipHorizontal,
            ExifOrientation::Rotate180,
            ExifOrientation::FlipVertical,
            ExifOrientation::Transpose,
            ExifOrientation::Rotate90,
            ExifOrientation::Transverse,
            ExifOrientation::Rotate270,
        ];
        let rots = [
            RotationQuarter::Deg0,
            RotationQuarter::Deg90,
            RotationQuarter::Deg180,
            RotationQuarter::Deg270,
        ];
        for orig in all {
            for rot in rots {
                for fh in [false, true] {
                    for fv in [false, true] {
                        let t = TransformState {
                            rotation: rot,
                            flip_h: fh,
                            flip_v: fv,
                        };
                        let composed = orig.compose(t);
                        let mut expected = orig.apply_grid([0, 1, 2, 3]);
                        expected = match rot {
                            RotationQuarter::Deg0 => expected,
                            RotationQuarter::Deg90 => ExifOrientation::Rotate90.apply_grid(expected),
                            RotationQuarter::Deg180 => ExifOrientation::Rotate180.apply_grid(expected),
                            RotationQuarter::Deg270 => ExifOrientation::Rotate270.apply_grid(expected),
                        };
                        if fh {
                            expected = ExifOrientation::FlipHorizontal.apply_grid(expected);
                        }
                        if fv {
                            expected = ExifOrientation::FlipVertical.apply_grid(expected);
                        }
                        assert_eq!(composed.apply_grid([0, 1, 2, 3]), expected);
                    }
                }
            }
        }
    }

    #[test]
    fn hdr_exr_formats_and_grid_filter_work() {
        assert_eq!(ImageFormat::from_extension("hdr"), ImageFormat::Hdr);
        assert_eq!(ImageFormat::from_extension(".EXR"), ImageFormat::Exr);
        assert!(ImageFormat::is_supported_extension("hdr"));
        assert!(ImageFormat::is_supported_extension("exr"));
        assert!(ImageFormat::Hdr.mime_types().contains(&"image/vnd.radiance"));
        assert!(ImageFormat::Exr.mime_types().contains(&"image/x-exr"));

        let picked = PhotoTriage {
            flag: CullFlag::Picked,
            rating: 4,
        };
        let rejected = PhotoTriage {
            flag: CullFlag::Rejected,
            rating: 0,
        };
        assert!(GridFilter::All.matches(rejected));
        assert!(GridFilter::Picked.matches(picked));
        assert!(!GridFilter::Picked.matches(rejected));
        assert!(GridFilter::Rejected.matches(rejected));
        assert!(GridFilter::Rated.matches(picked));
        assert!(!GridFilter::Rated.matches(rejected));
        assert_eq!(picked.stars_label(), "★★★★");
    }

    #[test]
    fn qr_payload_classifies_http_urls_and_config_defaults_v04() {
        let url = QrPayload::new("  https://example.com/path?a=1  ".into());
        assert_eq!(url.content, "https://example.com/path?a=1");
        assert!(url.is_url);

        let http_upper = QrPayload::new("HTTP://localhost:8080".into());
        assert!(http_upper.is_url);

        let plain = QrPayload::new("WIFI:T:WPA;S:Home;P:secret;;".into());
        assert!(!plain.is_url);

        let js = QrPayload::new("javascript:alert(1)".into());
        assert!(!js.is_url);

        let cfg = LumenConfig::default();
        assert!(!cfg.single_instance);
        assert!(cfg.auto_detect_qr);
    }
}
