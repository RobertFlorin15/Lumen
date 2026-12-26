use std::path::PathBuf;

use lumen_core::{
    ColorSpaceInfo, DecodedFrame, FolderEntry, ImageFormat, ImageKey, ThumbnailSize, TileCoord,
    TransformState, TrashReceipt,
};

use crate::theme::ThemeKind;

/// Commands sent asynchronously from the pure GPUI frontend to the backend orchestrator.
#[derive(Debug, Clone)]
pub enum UiCommand {
    Navigate {
        index: usize,
        nav_gen: u64,
        viewport_px: (u32, u32),
        transform: TransformState,
    },
    RequestViewportFrame {
        key: ImageKey,
        nav_gen: u64,
        viewport_px: (u32, u32),
        transform: TransformState,
        high_quality: bool,
    },
    RequestTiles {
        key: ImageKey,
        nav_gen: u64,
        tile_gen: u64,
        transform: TransformState,
        coords: Vec<TileCoord>,
    },
    DevelopRawFull {
        key: ImageKey,
        nav_gen: u64,
        viewport_px: (u32, u32),
        transform: TransformState,
    },
    RequestThumbnails {
        entries: Vec<FolderEntry>,
        size: ThumbnailSize,
    },
    TrashCurrent {
        path: PathBuf,
    },
    UndoTrash {
        receipt: TrashReceipt,
    },
    ThemeChanged(ThemeKind),
}

/// Events pushed asynchronously from backend worker pools to the GPUI frontend.
#[derive(Debug, Clone)]
pub enum BackendEvent {
    FolderLoaded {
        entries: Vec<FolderEntry>,
        active_index: Option<usize>,
    },
    FolderUpdated {
        entries: Vec<FolderEntry>,
        active_index: Option<usize>,
    },
    FrameReady {
        key: ImageKey,
        nav_gen: u64,
        frame: DecodedFrame,
        native_size: (u32, u32),
        format: ImageFormat,
        has_alpha: bool,
        transform: TransformState,
        is_vector: bool,
        is_raw_preview: bool,
        color_space: ColorSpaceInfo,
        animation_frames: Option<Vec<DecodedFrame>>,
    },
    TileReady {
        key: ImageKey,
        nav_gen: u64,
        tile_gen: u64,
        transform: TransformState,
        coord: TileCoord,
        frame: DecodedFrame,
    },
    NeighborWarmed {
        key: ImageKey,
        frame: DecodedFrame,
        native_size: (u32, u32),
        format: ImageFormat,
        has_alpha: bool,
        transform: TransformState,
        is_vector: bool,
        is_raw_preview: bool,
        color_space: ColorSpaceInfo,
    },
    ThumbnailReady {
        key: ImageKey,
        frame: DecodedFrame,
    },
    DecodeFailed {
        key: ImageKey,
        nav_gen: u64,
        message: String,
    },
    Trashed {
        receipt: TrashReceipt,
        filename: String,
    },
    Restored {
        path: PathBuf,
    },
    ToastError(String),
}
