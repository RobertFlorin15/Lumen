use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::cancel::CancellationToken;
use crate::error::LumenError;
use crate::types::{
    CacheStats, ClipboardPayload, DecodeRequest, DecodedAsset, DecodedFrame, ExifMetadata,
    ExportRequest, ExternalAppEntry, FolderEntry, FolderEvent, HistogramData, ImageFormat,
    ImageKey, PhotoTriage, PortalAppearance, PrintOutcome, ProbeInfo, SortOrder, ThumbnailSize,
    TileCoord, TransformState, TrashReceipt, WallpaperOutcome,
};

/// Source of viewport-scaled Tier-1 frames, fixed 512×512 Tier-2 tiles, and exact pixel samples.
pub trait TileSource: Send + Sync {
    fn native_size(&self) -> (u32, u32);

    fn tile_size(&self) -> u32 {
        512
    }

    /// Returns true if this source is vector-backed and can re-rasterize crisply at any zoom.
    fn is_vector(&self) -> bool {
        false
    }

    /// Produces a Tier-1 viewport-scaled BGRA8 frame with interactive transform applied.
    fn render_viewport_frame(
        &self,
        target_w: u32,
        target_h: u32,
        transform: TransformState,
        high_quality: bool,
    ) -> Result<DecodedFrame, LumenError>;

    /// Produces a single Tier-2 tile (clamped at image boundaries) in BGRA8.
    fn render_tile(&self, coord: TileCoord) -> Result<DecodedFrame, LumenError>;

    /// Produces a single Tier-2 tile in post-transform display space without rotating the full image.
    fn render_tile_transformed(
        &self,
        coord: TileCoord,
        _transform: TransformState,
    ) -> Result<DecodedFrame, LumenError> {
        self.render_tile(coord)
    }

    /// Reads exact RGBA8 pixel values in `[x..x+w, y..y+h]` for the Color Picker loupe.
    fn sample_region(&self, x: u32, y: u32, w: u32, h: u32) -> Option<Vec<[u8; 4]>>;

    /// Reads exact RGBA8 pixel values in post-transform display space; out-of-bounds pixels are `[0, 0, 0, 0]`.
    fn sample_region_transformed(
        &self,
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        _transform: TransformState,
    ) -> Option<Vec<[u8; 4]>> {
        if w == 0 || h == 0 {
            return None;
        }
        let mut out = vec![[0u8; 4]; (w as usize).saturating_mul(h as usize)];
        let (nw, nh) = self.native_size();
        for dy in 0..h as i32 {
            let sy = y + dy;
            if sy < 0 || sy >= nh as i32 {
                continue;
            }
            for dx in 0..w as i32 {
                let sx = x + dx;
                if sx < 0 || sx >= nw as i32 {
                    continue;
                }
                if let Some(px) = self.sample_region(sx as u32, sy as u32, 1, 1)
                    && let Some(first) = px.first()
                {
                    out[(dy as usize) * (w as usize) + (dx as usize)] = *first;
                }
            }
        }
        Some(out)
    }

    /// Estimated RAM footprint in bytes used for bounded LRU eviction.
    fn estimated_bytes(&self) -> usize;

    /// Optional animation frame list for GIF/APNG/animated WebP.
    fn animation_frames(&self) -> Option<&[DecodedFrame]> {
        None
    }
}

/// Pure image decoding, metadata extraction, histogram computation, and crop export interface.
pub trait ImageDecoder: Send + Sync {
    fn supports_extension(&self, ext: &str) -> bool;
    fn probe(&self, path: &Path) -> Result<ProbeInfo, LumenError>;
    fn decode(
        &self,
        req: &DecodeRequest,
        cancel: &CancellationToken,
    ) -> Result<DecodedAsset, LumenError>;
    fn extract_exif(&self, path: &Path) -> Result<ExifMetadata, LumenError>;
    fn compute_histogram(&self, source: &dyn TileSource) -> HistogramData;
    fn export_crop(&self, source: &dyn TileSource, req: &ExportRequest) -> Result<(), LumenError>;
}

/// Bounded-RAM LRU decoded asset cache.
pub trait ImageCache: Send + Sync {
    fn get(&self, key: &ImageKey) -> Option<Arc<DecodedAsset>>;
    fn insert(&self, key: ImageKey, asset: Arc<DecodedAsset>);
    fn pin(&self, key: &ImageKey);
    fn unpin(&self, key: &ImageKey);
    fn invalidate(&self, key: &ImageKey);
    fn stats(&self) -> CacheStats;
}

/// RAII handle keeping a directory watcher or portal subscription alive until dropped.
pub struct WatchHandle {
    _guard: Box<dyn Send + Sync>,
}

impl WatchHandle {
    pub fn new(guard: impl Send + Sync + 'static) -> Self {
        Self {
            _guard: Box::new(guard),
        }
    }
}

/// Directory enumeration, natural sorting, and live filesystem watching.
pub trait FolderSource: Send + Sync {
    fn list_directory(&self, dir: &Path, sort: SortOrder) -> Result<Vec<FolderEntry>, LumenError>;
    fn watch_directory(
        &self,
        dir: &Path,
        on_event: Box<dyn Fn(FolderEvent) + Send + Sync>,
    ) -> Result<WatchHandle, LumenError>;
}

/// Native Linux / Ubuntu / GNOME desktop integration boundary.
pub trait DesktopInterop: Send + Sync {
    fn move_to_trash(&self, path: &Path) -> Result<TrashReceipt, LumenError>;
    fn restore_from_trash(&self, receipt: &TrashReceipt) -> Result<PathBuf, LumenError>;

    fn read_cached_thumbnail(&self, key: &ImageKey, size: ThumbnailSize) -> Option<DecodedFrame>;
    fn write_cached_thumbnail(
        &self,
        key: &ImageKey,
        size: ThumbnailSize,
        frame: &DecodedFrame,
    ) -> Result<(), LumenError>;

    fn read_portal_appearance(&self) -> PortalAppearance;
    fn subscribe_portal_appearance(
        &self,
        on_change: Box<dyn Fn(PortalAppearance) + Send + Sync>,
    ) -> Result<WatchHandle, LumenError>;

    fn copy_to_clipboard(&self, payload: ClipboardPayload) -> Result<(), LumenError>;
    fn reveal_in_file_manager(&self, path: &Path) -> Result<(), LumenError>;
    fn print_image_jpeg(
        &self,
        title: &str,
        jpeg_bytes: &[u8],
        width: u32,
        height: u32,
    ) -> Result<PrintOutcome, LumenError>;

    fn open_file_dialog(
        &self,
        title: &str,
        initial_dir: Option<&Path>,
    ) -> Result<Vec<PathBuf>, LumenError>;

    fn save_file_dialog(
        &self,
        title: &str,
        suggested_name: &str,
        initial_dir: Option<&Path>,
    ) -> Result<Option<PathBuf>, LumenError>;

    fn set_wallpaper(&self, path: &Path) -> Result<WallpaperOutcome, LumenError>;

    fn list_open_with_apps(&self, format: ImageFormat) -> Vec<ExternalAppEntry>;

    fn launch_with_app(&self, exec_line: &str, path: &Path) -> Result<(), LumenError>;

    fn open_external_url(&self, url: &str) -> Result<(), LumenError>;

    fn read_photo_triage(&self, path: &Path) -> PhotoTriage;

    fn write_photo_triage(&self, path: &Path, triage: PhotoTriage) -> Result<(), LumenError>;

    fn run_local_ocr(&self, png_bytes: &[u8]) -> Result<String, LumenError>;
}
