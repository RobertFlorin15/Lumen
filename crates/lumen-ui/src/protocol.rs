use std::path::PathBuf;

use lumen_core::{
    AnnotationItem, ColorSpaceInfo, CropRect, DecodedFrame, ExifMetadata, ExportFormat,
    ExternalAppEntry, FolderEntry, HistogramData, ImageFormat, ImageKey, LumenConfig,
    PhotoTriage, PixelSamplePatch, PortalAppearance, QrPayload, SaveOutcome, SimilarityMatch,
    SortOrder, ThumbnailSize, TileCoord, TransformState, TrashReceipt,
};

use crate::theme::ThemeKind;

/// Commands sent asynchronously from the pure GPUI frontend to the backend orchestrator.
#[derive(Debug, Clone)]
pub enum UiCommand {
    OpenPath(PathBuf),
    OpenPaths(Vec<PathBuf>),
    OpenFileDialog {
        initial_dir: Option<PathBuf>,
    },
    SaveImageAs {
        key: ImageKey,
        format: ExportFormat,
        quality: u8,
        crop: Option<CropRect>,
        transform: TransformState,
        annotations: Vec<AnnotationItem>,
        strip_metadata: bool,
    },
    SavePermanent {
        key: ImageKey,
        format: ImageFormat,
        quality: u8,
        crop: Option<CropRect>,
        transform: TransformState,
        annotations: Vec<AnnotationItem>,
        strip_metadata: bool,
    },
    ExportAnimationFrame {
        key: ImageKey,
        frame_index: usize,
        transform: TransformState,
    },
    OpenExternalUrl(String),
    SetPhotoTriage {
        path: PathBuf,
        triage: PhotoTriage,
    },
    LoadFolderTriage(Vec<PathBuf>),
    TrashBatch(Vec<PathBuf>),
    CopyFilesToClipboard(Vec<PathBuf>),
    SetAsWallpaper {
        path: PathBuf,
    },
    SetSortOrder(SortOrder),
    RequestOpenWithApps {
        path: PathBuf,
        format: ImageFormat,
    },
    LaunchOpenWithApp {
        name: String,
        exec: String,
        path: PathBuf,
    },
    ConfigChanged(LumenConfig),
    Navigate {
        index: usize,
        nav_gen: u64,
        viewport_px: (u32, u32),
        transform: TransformState,
    },
    LoadCompareB {
        key: ImageKey,
        compare_gen: u64,
        viewport_px: (u32, u32),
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
    RequestInspectorData {
        key: ImageKey,
        nav_gen: u64,
    },
    SamplePixels {
        key: ImageKey,
        nav_gen: u64,
        sample_gen: u64,
        center_x: u32,
        center_y: u32,
        side: u32,
        transform: TransformState,
    },
    ExportCrop {
        key: ImageKey,
        format: ExportFormat,
        quality: u8,
        crop: Option<CropRect>,
        transform: TransformState,
        annotations: Vec<AnnotationItem>,
        strip_metadata: bool,
    },
    CopyImageToClipboard {
        key: ImageKey,
        transform: TransformState,
        annotations: Vec<AnnotationItem>,
    },
    PrintImage {
        key: ImageKey,
        transform: TransformState,
    },
    CopyFileToClipboard {
        path: PathBuf,
    },
    RevealInFileManager {
        path: PathBuf,
    },
    TrashCurrent {
        path: PathBuf,
    },
    UndoTrash {
        receipt: TrashReceipt,
    },
    FirstFramePresented,
    RunOcr {
        key: ImageKey,
        transform: TransformState,
    },
    DetectQr {
        key: ImageKey,
        nav_gen: u64,
        transform: TransformState,
    },
    FindSimilar {
        key: ImageKey,
        nav_gen: u64,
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
    CompareFrameReady {
        key: ImageKey,
        compare_gen: u64,
        frame: DecodedFrame,
        native_size: (u32, u32),
        format: ImageFormat,
        has_alpha: bool,
        is_vector: bool,
        color_space: ColorSpaceInfo,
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
    InspectorReady {
        key: ImageKey,
        nav_gen: u64,
        exif: Box<ExifMetadata>,
        histogram: Box<HistogramData>,
    },
    PixelSampleReady {
        key: ImageKey,
        nav_gen: u64,
        sample_gen: u64,
        patch: PixelSamplePatch,
    },
    ExportCompleted {
        output_path: PathBuf,
    },
    SaveCompleted(SaveOutcome),
    FolderTriageLoaded(Vec<(PathBuf, PhotoTriage)>),
    BatchTrashed {
        count: usize,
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
    PortalAppearanceChanged(PortalAppearance),
    OpenWithAppsReady {
        path: PathBuf,
        apps: Vec<ExternalAppEntry>,
    },
    SortOrderApplied(SortOrder),
    QrDetected {
        key: ImageKey,
        nav_gen: u64,
        payloads: Vec<QrPayload>,
    },
    OcrCompleted {
        key: ImageKey,
        text: String,
    },
    SimilarFound {
        key: ImageKey,
        nav_gen: u64,
        matches: Vec<SimilarityMatch>,
    },
    ExternalOpenRequested {
        paths: Vec<PathBuf>,
        start_compare: bool,
    },
    ToastInfo(String),
    ToastError(String),
}
