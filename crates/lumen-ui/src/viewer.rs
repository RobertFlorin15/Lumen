use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use flume::Sender;
use gpui::{
    App, Bounds, BoxShadow, ClipboardItem, Context, Corners, CursorStyle, Decorations,
    ExternalPaths, FocusHandle, Focusable, HitboxBehavior, Hsla, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement,
    PinchEvent, Pixels, Point, Render, RenderImage, ResizeEdge, Rgba, ScrollDelta, ScrollEvent,
    Size, StatefulInteractiveElement, Styled, Svg, TouchPhase, Window, canvas, div, point,
    prelude::FluentBuilder, px, size, svg, transparent_black,
};
use lumen_core::{
    AnnotationColor, AnnotationItem, AnnotationTool, ColorSpaceInfo, CompareLayout, CropAspect,
    CullFlag, ExifMetadata, ExportFormat, FolderEntry, GridFilter, HistogramData, ImageFormat,
    ImageKey, LumenConfig, PIXEL_GRID_MIN_ZOOM, PhotoTriage, PixelSamplePatch, QrPayload,
    SaveOutcome, SortOrder, TIER2_TILE_SIZE, ThumbnailSize, TileCoord, TransformState,
    TrashReceipt, ViewportCamera,
};

use crate::annotate::{AnnotateDrag, AnnotateState};
use crate::atlas::{
    AtlasEntry, AtlasSlotKey, GpuAtlasRegistry, ThumbAtlasEntry, TileAtlasEntry, TileSlotKey,
    into_frames_render_image, into_render_image,
};
use crate::crop::{CropDrag, CropState};
use crate::filmstrip::FilmstripState;
use crate::grid::GridViewState;
use crate::icons;
use crate::inspector::{INSPECTOR_WIDTH_PX, format_file_size, paint_histogram};
use crate::palette::{
    ModalKind, PALETTE_COMMANDS, PaletteCommand, SHORTCUT_GROUPS, filter_commands, filter_entries,
};
use crate::protocol::{BackendEvent, UiCommand};
use crate::theme::{LumenTheme, ThemeKind};
use crate::viewport::{
    BlurPatch, CompareDraw, PaintTile, build_blur_patch, paint_active_image, paint_annotations,
    paint_compare_side_by_side, paint_compare_split_slider, paint_crop_overlay, paint_loupe_grid,
};

type BlurCacheKey = (usize, usize, i32, i32, i32, i32, i32);

const HUD_AUTO_HIDE_AFTER: Duration = Duration::from_millis(2600);
const TOAST_AUTO_HIDE_AFTER: Duration = Duration::from_secs(5);
const RAW_AUTO_DEVELOP_DELAY: Duration = Duration::from_millis(400);
const CSD_SHADOW_INSET_PX: f32 = 10.0;
const CSD_CORNER_RADIUS_PX: f32 = 12.0;
const LOUPE_PATCH_SIDE: u32 = 11;
const TOP_BAR_HEIGHT: f32 = 36.0;
const BOTTOM_BAR_HEIGHT: f32 = 40.0;
/// Gap between the photo's edges and the tools floating over it.
const FLOAT_GAP: f32 = 10.0;
/// Below this width the bottom bar drops the counter and the `−` / `+` buttons.
const BAR_WIDE_WIDTH: f32 = 600.0;
/// Below this width the bottom bar's tools move into the `⋯` menu.
const BAR_TOOLS_WIDTH: f32 = 400.0;

#[derive(Clone, Copy)]
enum MenuItem {
    Command(&'static str, &'static str, PaletteCommand),
    AllCommands,
    Separator,
}

/// Listed at the top of the `⋯` menu only while the bar is too narrow to show them.
const MORE_MENU_TOOLS: &[MenuItem] = &[
    MenuItem::Command("Crop", "Ctrl+E", PaletteCommand::ToggleCrop),
    MenuItem::Command("Markup", "A", PaletteCommand::ToggleAnnotate),
    MenuItem::Command("Compare", "C", PaletteCommand::ToggleCompare),
    MenuItem::Command("Info", "I", PaletteCommand::ToggleInspector),
    MenuItem::Separator,
];

const MORE_MENU: &[MenuItem] = &[
    MenuItem::Command("Pick color", "P", PaletteCommand::TogglePicker),
    MenuItem::Separator,
    MenuItem::Command("Rotate right", "R", PaletteCommand::RotateCw),
    MenuItem::Command("Rotate left", "Shift+R", PaletteCommand::RotateCcw),
    MenuItem::Command("Flip horizontal", "H", PaletteCommand::FlipH),
    MenuItem::Separator,
    MenuItem::Command("Filmstrip", "B", PaletteCommand::ToggleFilmstrip),
    MenuItem::Command("All photos", "Ctrl+G", PaletteCommand::ToggleGrid),
    MenuItem::Command("Pixel grid (400%+)", "G", PaletteCommand::TogglePixelGrid),
    MenuItem::Separator,
    MenuItem::Command("Copy image", "Ctrl+C", PaletteCommand::CopyImage),
    MenuItem::Command("Print…", "Ctrl+P", PaletteCommand::Print),
    MenuItem::Command("Next theme", "T", PaletteCommand::CycleTheme),
    MenuItem::AllCommands,
    MenuItem::Separator,
    MenuItem::Command("Move to trash", "Del", PaletteCommand::MoveToTrash),
];

fn line_icon(path: &'static str, color: Rgba) -> Svg {
    svg().path(path).size(px(16.0)).flex_none().text_color(color)
}

pub type FirstFrameCallback = Box<dyn FnOnce(&mut Window, &mut App) + 'static>;

#[derive(Clone)]
struct ToastState {
    message: String,
    undo_receipt: Option<TrashReceipt>,
    is_error: bool,
    shown_at: Instant,
}

#[derive(Clone)]
struct ActiveDisplay {
    native_size: (u32, u32),
    format: ImageFormat,
    has_alpha: bool,
    is_vector: bool,
    is_raw_preview: bool,
    color_space: ColorSpaceInfo,
    transform: TransformState,
    atlas_entry: AtlasEntry,
}

#[derive(Clone)]
struct CompareState {
    layout: CompareLayout,
    split_fraction: f32,
    dragging_split: bool,
    compare_gen: u64,
    key_a: ImageKey,
    display_a: ActiveDisplay,
    index_b: Option<usize>,
    key_b: Option<ImageKey>,
    display_b: Option<ActiveDisplay>,
}

/// Pure GPUI `0.3` image viewer with frameless CSD, 4 themes, 120 Hz zoom/pan,
/// Tier-2 tiling, pixel grid, animation playback, RAW upgrade, virtualized filmstrip,
/// Compare Mode (`C`), EXIF + live GPU histogram (`I`), 11×11 Color Picker (`P`),
/// non-destructive Quick Crop (`Ctrl+E`), clipboard bridging, and external drag-and-drop.
pub struct LumenViewer {
    focus_handle: FocusHandle,
    cmd_tx: Sender<UiCommand>,
    theme_kind: ThemeKind,
    cli_theme_locked: bool,
    portal_accent: Option<(f32, f32, f32)>,
    entries: Vec<FolderEntry>,
    active_index: Option<usize>,
    active_key: Option<ImageKey>,
    nav_gen: u64,
    tile_gen: u64,
    active_tile_bucket: Option<u32>,
    in_flight_tiles: HashSet<TileCoord>,
    camera: ViewportCamera,
    atlas: GpuAtlasRegistry,
    active_display: Option<ActiveDisplay>,
    decode_error: Option<String>,
    last_viewport_logical: (f32, f32),
    last_window_content_logical: (f32, f32),
    last_scale_factor: f32,
    last_requested_tier1: (u32, u32),
    dragging_pan: bool,
    last_drag_pos: Point<Pixels>,
    pinch_last_scale: f32,
    touchpad_swipe_accum_x: f32,
    touchpad_swipe_last_at: Option<Instant>,
    touchpad_swipe_cooldown_until: Option<Instant>,
    show_pixel_grid: bool,
    anim_frame_index: usize,
    anim_playing: bool,
    anim_gen: u64,
    raw_develop_requested_gen: u64,
    raw_upgrade_timer_gen: u64,
    filmstrip: FilmstripState,
    requested_thumbs: HashSet<ImageKey>,
    compare: Option<CompareState>,
    compare_gen_counter: u64,
    inspector_visible: bool,
    inspector_log_scale: bool,
    inspector_data: Option<(ImageKey, ExifMetadata, HistogramData)>,
    inspector_requested_key: Option<ImageKey>,
    picker_active: bool,
    picker_cursor_local: (f32, f32),
    picker_last_pixel: Option<(u32, u32)>,
    picker_sample_gen: u64,
    picker_patch: Option<PixelSamplePatch>,
    crop: CropState,
    hud_visible: bool,
    hud_hovered: bool,
    hud_deadline_gen: u64,
    more_menu_open: bool,
    toast: Option<ToastState>,
    toast_gen: u64,
    first_frame_reported: bool,
    on_first_frame: Option<FirstFrameCallback>,
    config: LumenConfig,
    grid: GridViewState,
    modal: Option<ModalKind>,
    slideshow_active: bool,
    slideshow_gen: u64,
    auto_compare_pending: bool,
    annotate: AnnotateState,
    strip_metadata: bool,
    triage: HashMap<PathBuf, PhotoTriage>,
    grid_filter: GridFilter,
    inspector_show_all_tags: bool,
    anim_speed: f32,
    detected_qr: Option<(ImageKey, Vec<QrPayload>)>,
    qr_dismissed_key: Option<ImageKey>,
    blur_patch_cache: HashMap<BlurCacheKey, BlurPatch>,
    blur_pending_drops: Vec<Arc<RenderImage>>,
}

impl LumenViewer {
    pub fn new(
        cmd_tx: Sender<UiCommand>,
        initial_theme: ThemeKind,
        initial_config: LumenConfig,
        initial_compare: bool,
        on_first_frame: Option<FirstFrameCallback>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut filmstrip = FilmstripState::new();
        filmstrip.visible = initial_config.show_filmstrip;
        let gpu_budget = initial_config.gpu_budget_mib.clamp(32, 1024) * 1024 * 1024;
        Self {
            focus_handle: cx.focus_handle(),
            cmd_tx,
            theme_kind: initial_theme,
            cli_theme_locked: false,
            portal_accent: None,
            entries: Vec::new(),
            active_index: None,
            active_key: None,
            nav_gen: 1,
            tile_gen: 1,
            active_tile_bucket: None,
            in_flight_tiles: HashSet::new(),
            camera: ViewportCamera::default(),
            atlas: GpuAtlasRegistry::new(gpu_budget),
            active_display: None,
            decode_error: None,
            last_viewport_logical: (1280.0, 800.0),
            last_window_content_logical: (1280.0, 800.0),
            last_scale_factor: 1.0,
            last_requested_tier1: (0, 0),
            dragging_pan: false,
            last_drag_pos: point(px(0.0), px(0.0)),
            pinch_last_scale: 1.0,
            touchpad_swipe_accum_x: 0.0,
            touchpad_swipe_last_at: None,
            touchpad_swipe_cooldown_until: None,
            show_pixel_grid: true,
            anim_frame_index: 0,
            anim_playing: true,
            anim_gen: 0,
            raw_develop_requested_gen: 0,
            raw_upgrade_timer_gen: 0,
            filmstrip,
            requested_thumbs: HashSet::new(),
            compare: None,
            compare_gen_counter: 0,
            inspector_visible: false,
            inspector_log_scale: false,
            inspector_data: None,
            inspector_requested_key: None,
            picker_active: false,
            picker_cursor_local: (0.0, 0.0),
            picker_last_pixel: None,
            picker_sample_gen: 0,
            picker_patch: None,
            crop: CropState::default(),
            hud_visible: true,
            hud_hovered: false,
            hud_deadline_gen: 0,
            more_menu_open: false,
            toast: None,
            toast_gen: 0,
            first_frame_reported: false,
            on_first_frame,
            config: initial_config,
            grid: GridViewState::new(),
            modal: None,
            slideshow_active: false,
            slideshow_gen: 0,
            auto_compare_pending: initial_compare,
            annotate: AnnotateState::new(),
            strip_metadata: true,
            triage: HashMap::new(),
            grid_filter: GridFilter::All,
            inspector_show_all_tags: false,
            anim_speed: 1.0,
            detected_qr: None,
            qr_dismissed_key: None,
            blur_patch_cache: HashMap::new(),
            blur_pending_drops: Vec::new(),
        }
    }

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
    }

    pub fn set_cli_theme_locked(&mut self, locked: bool) {
        self.cli_theme_locked = locked;
    }

    pub fn handle_backend_event(
        &mut self,
        event: BackendEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            BackendEvent::FolderLoaded {
                entries,
                active_index,
            }
            | BackendEvent::FolderUpdated {
                entries,
                active_index,
            } => {
                self.entries = entries;
                self.active_index = active_index;
                if !self.entries.is_empty() {
                    let paths: Vec<PathBuf> = self.entries.iter().map(|e| e.path.clone()).collect();
                    let _ = self.cmd_tx.send(UiCommand::LoadFolderTriage(paths));
                }
                if let Some(idx) = active_index
                    && let Some(entry) = self.entries.get(idx)
                {
                    let new_key = entry.image_key();
                    if self.active_key.as_ref() != Some(&new_key) {
                        self.active_key = Some(new_key);
                    }
                    if self.filmstrip.visible {
                        self.filmstrip.ensure_index_visible(
                            idx,
                            self.entries.len(),
                            self.last_viewport_logical.0,
                        );
                    }
                }
                if self.filmstrip.visible {
                    self.request_visible_thumbnails();
                }
                if self.grid.visible {
                    if let Some(idx) = active_index {
                        self.grid.ensure_index_visible(
                            idx,
                            self.entries.len(),
                            self.last_window_content_logical.0,
                            self.last_window_content_logical.1,
                        );
                    }
                    self.request_grid_thumbnails();
                }
                if self.auto_compare_pending
                    && self.active_display.is_some()
                    && self.entries.len() >= 2
                {
                    self.auto_compare_pending = false;
                    self.toggle_compare_mode(cx);
                }
                cx.notify();
            }
            BackendEvent::FrameReady {
                key,
                nav_gen,
                frame,
                native_size,
                format,
                has_alpha,
                transform,
                is_vector,
                is_raw_preview,
                color_space,
                animation_frames,
            } => {
                if nav_gen < self.nav_gen {
                    return;
                }
                self.nav_gen = self.nav_gen.max(nav_gen);

                let frame_width = frame.width;
                let frame_height = frame.height;
                let frame_bytes = frame.byte_len();

                let (render_image, anim_delays, total_bytes) = if let Some(seq) = animation_frames
                    && seq.len() > 1
                {
                    let seq_bytes: usize = seq.iter().map(|f| f.byte_len()).sum();
                    let Some((ri, delays)) = into_frames_render_image(seq) else {
                        return;
                    };
                    (ri, delays, seq_bytes)
                } else {
                    let Some(ri) = into_render_image(frame) else {
                        return;
                    };
                    (ri, Vec::new(), frame_bytes)
                };

                let slot = AtlasSlotKey {
                    key: key.clone(),
                    transform,
                };
                let entry = AtlasEntry {
                    image: render_image,
                    frame_width,
                    frame_height,
                    native_size,
                    format,
                    has_alpha,
                    is_vector,
                    is_raw_preview,
                    color_space: color_space.clone(),
                    anim_delays: anim_delays.clone(),
                    byte_len: total_bytes,
                    last_used: 0,
                };
                self.atlas.insert(slot, entry.clone(), true);
                self.active_key = Some(key.clone());
                self.decode_error = None;
                self.active_display = Some(ActiveDisplay {
                    native_size,
                    format,
                    has_alpha,
                    is_vector,
                    is_raw_preview,
                    color_space,
                    transform,
                    atlas_entry: entry,
                });
                self.last_requested_tier1 = (frame_width, frame_height);

                self.anim_frame_index = 0;
                if anim_delays.len() > 1 {
                    self.anim_playing = true;
                    self.start_animation_loop(anim_delays, cx);
                } else {
                    self.anim_gen += 1;
                }

                if is_raw_preview {
                    self.schedule_raw_auto_develop(nav_gen, cx);
                }

                if self.inspector_visible {
                    self.ensure_inspector_requested();
                }

                if self.config.auto_detect_qr && self.first_frame_reported {
                    self.request_qr_detection(&key, nav_gen, transform);
                }

                self.sync_tier2_tiles();
                self.update_window_title(window);
                cx.notify();
            }
            BackendEvent::CompareFrameReady {
                key,
                compare_gen,
                frame,
                native_size,
                format,
                has_alpha,
                is_vector,
                color_space,
            } => {
                let Some(cmp) = self.compare.as_mut() else {
                    return;
                };
                if cmp.compare_gen != compare_gen {
                    return;
                }
                let frame_width = frame.width;
                let frame_height = frame.height;
                let byte_len = frame.byte_len();
                let Some(render_image) = into_render_image(frame) else {
                    return;
                };
                let slot = AtlasSlotKey {
                    key: key.clone(),
                    transform: TransformState::default(),
                };
                let entry = AtlasEntry {
                    image: render_image,
                    frame_width,
                    frame_height,
                    native_size,
                    format,
                    has_alpha,
                    is_vector,
                    is_raw_preview: false,
                    color_space: color_space.clone(),
                    anim_delays: Vec::new(),
                    byte_len,
                    last_used: 0,
                };
                self.atlas.insert(slot.clone(), entry.clone(), false);
                self.atlas.pin_compare(Some(slot));
                cmp.key_b = Some(key);
                cmp.display_b = Some(ActiveDisplay {
                    native_size,
                    format,
                    has_alpha,
                    is_vector,
                    is_raw_preview: false,
                    color_space,
                    transform: TransformState::default(),
                    atlas_entry: entry,
                });
                cx.notify();
            }
            BackendEvent::TileReady {
                key,
                nav_gen,
                tile_gen,
                transform,
                coord,
                frame,
            } => {
                if nav_gen != self.nav_gen
                    || tile_gen != self.tile_gen
                    || self.active_key.as_ref() != Some(&key)
                    || transform != self.camera.transform
                {
                    return;
                }
                self.in_flight_tiles.remove(&coord);
                let width = frame.width;
                let height = frame.height;
                let byte_len = frame.byte_len();
                let Some(render_image) = into_render_image(frame) else {
                    return;
                };
                let slot = TileSlotKey {
                    key,
                    transform,
                    coord,
                };
                self.atlas.insert_tile(
                    slot,
                    TileAtlasEntry {
                        image: render_image,
                        width,
                        height,
                        byte_len,
                        last_used: 0,
                    },
                );
                cx.notify();
            }
            BackendEvent::NeighborWarmed {
                key,
                frame,
                native_size,
                format,
                has_alpha,
                transform,
                is_vector,
                is_raw_preview,
                color_space,
            } => {
                let frame_width = frame.width;
                let frame_height = frame.height;
                let byte_len = frame.byte_len();
                let Some(render_image) = into_render_image(frame) else {
                    return;
                };
                let slot = AtlasSlotKey { key, transform };
                let entry = AtlasEntry {
                    image: render_image,
                    frame_width,
                    frame_height,
                    native_size,
                    format,
                    has_alpha,
                    is_vector,
                    is_raw_preview,
                    color_space,
                    anim_delays: Vec::new(),
                    byte_len,
                    last_used: 0,
                };
                self.atlas.insert(slot, entry, false);
            }
            BackendEvent::ThumbnailReady { key, frame } => {
                self.requested_thumbs.remove(&key);
                let width = frame.width;
                let height = frame.height;
                let byte_len = frame.byte_len();
                let Some(image) = into_render_image(frame) else {
                    return;
                };
                self.atlas.insert_thumbnail(
                    key,
                    ThumbAtlasEntry {
                        image,
                        width,
                        height,
                        byte_len,
                        last_used: 0,
                    },
                );
                if self.filmstrip.visible {
                    cx.notify();
                }
            }
            BackendEvent::InspectorReady {
                key,
                nav_gen,
                exif,
                histogram,
            } => {
                if nav_gen < self.nav_gen || self.active_key.as_ref() != Some(&key) {
                    return;
                }
                self.inspector_data = Some((key, *exif, *histogram));
                cx.notify();
            }
            BackendEvent::PixelSampleReady {
                key,
                nav_gen,
                sample_gen,
                patch,
            } => {
                if !self.picker_active
                    || nav_gen != self.nav_gen
                    || sample_gen != self.picker_sample_gen
                    || self.active_key.as_ref() != Some(&key)
                {
                    return;
                }
                self.picker_patch = Some(patch);
                cx.notify();
            }
            BackendEvent::ExportCompleted { output_path } => {
                self.crop.cancel();
                let name = output_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| output_path.display().to_string());
                self.show_toast(format!("Exported \"{name}\""), None, false, window, cx);
            }
            BackendEvent::DecodeFailed {
                key,
                nav_gen,
                message,
            } => {
                if nav_gen < self.nav_gen {
                    return;
                }
                self.active_key = Some(key);
                self.active_display = None;
                self.decode_error = Some(message);
                self.anim_gen += 1;
                self.atlas.clear_tiles();
                self.in_flight_tiles.clear();
                if !self.first_frame_reported {
                    self.first_frame_reported = true;
                    let _ = self.cmd_tx.send(UiCommand::FirstFramePresented);
                }
                cx.notify();
            }
            BackendEvent::Trashed { receipt, filename } => {
                self.atlas.remove_path(&receipt.original_path);
                self.requested_thumbs
                    .retain(|k| k.path != receipt.original_path);
                self.show_toast(
                    format!("Moved \"{filename}\" to Trash"),
                    Some(receipt),
                    false,
                    window,
                    cx,
                );
            }
            BackendEvent::Restored { path } => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                self.show_toast(format!("Restored \"{name}\""), None, false, window, cx);
            }
            BackendEvent::PortalAppearanceChanged(appearance) => {
                self.portal_accent = appearance.accent_rgb;
                if !self.cli_theme_locked {
                    self.theme_kind = self
                        .theme_kind
                        .matching_portal_scheme(appearance.color_scheme);
                }
                cx.notify();
            }
            BackendEvent::OpenWithAppsReady { path, apps } => {
                if let Some(ModalKind::OpenWith {
                    path: modal_path,
                    apps: modal_apps,
                    selected,
                    loading,
                }) = self.modal.as_mut()
                    && *modal_path == path
                {
                    *modal_apps = apps;
                    *selected = 0;
                    *loading = false;
                    cx.notify();
                }
            }
            BackendEvent::SortOrderApplied(order) => {
                self.config.sort_order = order;
                self.request_visible_thumbnails();
                self.request_grid_thumbnails();
                cx.notify();
            }
            BackendEvent::SaveCompleted(outcome) => match outcome {
                SaveOutcome::LosslessExifPatched(p) => {
                    let name = p
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| p.display().to_string());
                    self.camera.transform = TransformState::default();
                    self.show_toast(
                        format!("Saved lossless rotation to \"{name}\""),
                        None,
                        false,
                        window,
                        cx,
                    );
                }
                SaveOutcome::SavedCopy(p) => {
                    let name = p
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| p.display().to_string());
                    self.show_toast(format!("Saved \"{name}\""), None, false, window, cx);
                }
            },
            BackendEvent::FolderTriageLoaded(list) => {
                for (p, st) in list {
                    if st.is_empty() {
                        self.triage.remove(&p);
                    } else {
                        self.triage.insert(p, st);
                    }
                }
                cx.notify();
            }
            BackendEvent::BatchTrashed { count } => {
                self.show_toast(
                    format!("Moved {count} rejected photo(s) to Trash"),
                    None,
                    false,
                    window,
                    cx,
                );
            }
            BackendEvent::QrDetected {
                key,
                nav_gen,
                payloads,
            } => {
                if nav_gen != self.nav_gen || self.active_key.as_ref() != Some(&key) {
                    return;
                }
                if payloads.is_empty() || self.qr_dismissed_key.as_ref() == Some(&key) {
                    self.detected_qr = None;
                } else {
                    self.detected_qr = Some((key, payloads));
                }
                cx.notify();
            }
            BackendEvent::OcrCompleted { key, text } => {
                if self.active_key.as_ref() != Some(&key) {
                    return;
                }
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    self.show_toast("No text detected in image".into(), None, false, window, cx);
                } else {
                    let chars = trimmed.chars().count();
                    self.copy_text_native(
                        trimmed.to_string(),
                        &format!("Copied {chars} chars of OCR text"),
                        window,
                        cx,
                    );
                }
            }
            BackendEvent::SimilarFound {
                key,
                nav_gen,
                matches,
            } => {
                if nav_gen != self.nav_gen || self.active_key.as_ref() != Some(&key) {
                    return;
                }
                if let Some(best) = matches.first() {
                    let idx_b = self
                        .entries
                        .iter()
                        .position(|e| e.path == best.path);
                    let key_b = idx_b
                        .and_then(|i| self.entries.get(i))
                        .map(FolderEntry::image_key)
                        .unwrap_or_else(|| ImageKey::from_path_only(best.path.clone()));
                    if self.compare.is_none() {
                        self.toggle_compare_mode(cx);
                    }
                    if self.compare.is_some() {
                        self.load_compare_b_key(key_b, idx_b, cx);
                    }
                    self.show_toast(
                        format!(
                            "Found {} similar photo(s) (closest distance {})",
                            matches.len(),
                            best.distance
                        ),
                        None,
                        false,
                        window,
                        cx,
                    );
                } else {
                    self.show_toast(
                        "No similar burst shots found in this folder".into(),
                        None,
                        false,
                        window,
                        cx,
                    );
                }
            }
            BackendEvent::ExternalOpenRequested {
                paths,
                start_compare,
            } => {
                if paths.is_empty() {
                    return;
                }
                self.grid.visible = false;
                self.modal = None;
                if start_compare && paths.len() >= 2 {
                    self.auto_compare_pending = true;
                }
                if paths.len() > 1 {
                    let _ = self.cmd_tx.send(UiCommand::OpenPaths(paths));
                } else {
                    let _ = self.cmd_tx.send(UiCommand::OpenPath(paths[0].clone()));
                }
                window.activate_window();
                window.focus(&self.focus_handle, cx);
                cx.notify();
            }
            BackendEvent::ToastInfo(msg) => {
                self.show_toast(msg, None, false, window, cx);
            }
            BackendEvent::ToastError(msg) => {
                self.show_toast(msg, None, true, window, cx);
            }
        }
        if self.auto_compare_pending
            && self.active_display.is_some()
            && self.entries.len() >= 2
        {
            self.auto_compare_pending = false;
            self.toggle_compare_mode(cx);
        }
    }

    fn start_animation_loop(&mut self, delays: Vec<Duration>, cx: &mut Context<Self>) {
        self.anim_gen += 1;
        let expected_gen = self.anim_gen;
        let speed = self.anim_speed.clamp(0.25, 4.0);
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let mut idx = 0usize;
            loop {
                let raw = delays
                    .get(idx)
                    .copied()
                    .unwrap_or(Duration::from_millis(100));
                if raw.is_zero() {
                    // Multi-page document (e.g. TIFF): stay paused on current page.
                    let _ = this.update(cx, |this, cx| {
                        this.anim_playing = false;
                        cx.notify();
                    });
                    break;
                }
                let scaled = (raw.as_secs_f32() / speed).max(0.016);
                let wait = Duration::from_secs_f32(scaled);
                executor.timer(wait).await;
                let keep_going = this.update(cx, |this, cx| {
                    if this.anim_gen != expected_gen || !this.anim_playing {
                        return false;
                    }
                    idx = (idx + 1) % delays.len().max(1);
                    this.anim_frame_index = idx;
                    cx.notify();
                    true
                });
                match keep_going {
                    Ok(true) => {}
                    _ => break,
                }
            }
        })
        .detach();
    }

    fn schedule_raw_auto_develop(&mut self, nav_gen: u64, cx: &mut Context<Self>) {
        self.raw_upgrade_timer_gen += 1;
        let timer_gen = self.raw_upgrade_timer_gen;
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            executor.timer(RAW_AUTO_DEVELOP_DELAY).await;
            let _ = this.update(cx, |this, _cx| {
                if this.raw_upgrade_timer_gen == timer_gen
                    && this.nav_gen == nav_gen
                    && this.active_display.as_ref().is_some_and(|d| d.is_raw_preview)
                {
                    this.trigger_raw_full_develop();
                }
            });
        })
        .detach();
    }

    fn trigger_raw_full_develop(&mut self) {
        if self.raw_develop_requested_gen == self.nav_gen {
            return;
        }
        let Some(key) = self.active_key.clone() else {
            return;
        };
        let Some(d) = &self.active_display else {
            return;
        };
        if !d.is_raw_preview {
            return;
        }
        self.raw_develop_requested_gen = self.nav_gen;
        let _ = self.cmd_tx.send(UiCommand::DevelopRawFull {
            key,
            nav_gen: self.nav_gen,
            viewport_px: self.current_viewport_device_px(),
            transform: self.camera.transform,
        });
    }

    fn update_window_title(&self, window: &mut Window) {
        let title = if let Some(name) = self.current_file_name() {
            format!("{name} — Lumen")
        } else {
            "Lumen".to_string()
        };
        window.set_window_title(&title);
    }

    fn current_file_name(&self) -> Option<&str> {
        self.active_index
            .and_then(|i| self.entries.get(i))
            .map(|e| e.file_name.as_str())
            .or_else(|| {
                self.active_key
                    .as_ref()
                    .and_then(|k| k.path.file_name())
                    .and_then(|n| n.to_str())
            })
    }

    fn current_viewport_device_px(&self) -> (u32, u32) {
        let s = self.last_scale_factor.max(0.5);
        (
            (self.last_viewport_logical.0 * s).ceil().max(64.0) as u32,
            (self.last_viewport_logical.1 * s).ceil().max(64.0) as u32,
        )
    }

    fn navigate_to(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.entries.is_empty() {
            return;
        }
        let target = index.min(self.entries.len() - 1);

        // In Compare Mode, navigation updates Image B while keeping Image A locked!
        if self.compare.is_some() {
            self.load_compare_b_index(target, cx);
            return;
        }

        if self.active_index == Some(target) && self.active_display.is_some() {
            return;
        }

        self.nav_gen += 1;
        self.tile_gen += 1;
        self.anim_gen += 1;
        self.raw_upgrade_timer_gen += 1;
        self.active_tile_bucket = None;
        self.in_flight_tiles.clear();
        self.atlas.clear_tiles();
        self.crop.cancel();
        self.annotate.reset_for_new_image();
        self.drain_blur_cache();
        self.picker_last_pixel = None;
        self.picker_patch = None;
        self.inspector_requested_key = None;
        self.detected_qr = None;
        self.qr_dismissed_key = None;
        let nav_gen = self.nav_gen;
        self.active_index = Some(target);
        let entry = &self.entries[target];
        let key = entry.image_key();
        self.active_key = Some(key.clone());
        self.decode_error = None;
        self.anim_frame_index = 0;
        self.camera.reset_for_new_image();

        if self.filmstrip.visible {
            self.filmstrip.ensure_index_visible(
                target,
                self.entries.len(),
                self.last_viewport_logical.0,
            );
            self.request_visible_thumbnails();
        }

        if let Some(warmed) = self
            .atlas
            .get_for_key_and_transform(&key, self.camera.transform)
        {
            self.atlas.pin(Some(AtlasSlotKey {
                key: key.clone(),
                transform: self.camera.transform,
            }));
            self.active_display = Some(ActiveDisplay {
                native_size: warmed.native_size,
                format: warmed.format,
                has_alpha: warmed.has_alpha,
                is_vector: warmed.is_vector,
                is_raw_preview: warmed.is_raw_preview,
                color_space: warmed.color_space.clone(),
                transform: self.camera.transform,
                atlas_entry: warmed,
            });
        }

        let _ = self.cmd_tx.send(UiCommand::Navigate {
            index: target,
            nav_gen,
            viewport_px: self.current_viewport_device_px(),
            transform: self.camera.transform,
        });
        if self.inspector_visible {
            self.ensure_inspector_requested();
        }
        self.update_window_title(window);
        cx.notify();
    }

    fn navigate_delta(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.entries.is_empty() {
            return;
        }
        let base_idx = self
            .compare
            .as_ref()
            .and_then(|c| c.index_b)
            .or(self.active_index)
            .unwrap_or(0) as isize;
        let next = (base_idx + delta).clamp(0, self.entries.len() as isize - 1) as usize;
        self.navigate_to(next, window, cx);
    }

    fn toggle_compare_mode(&mut self, cx: &mut Context<Self>) {
        if self.compare.is_some() {
            self.compare = None;
            self.atlas.pin_compare(None);
            cx.notify();
            return;
        }
        let (Some(key_a), Some(display_a)) = (self.active_key.clone(), self.active_display.clone())
        else {
            return;
        };
        self.crop.cancel();
        self.picker_active = false;
        self.picker_patch = None;

        let initial_b_idx = if self.entries.len() <= 1 {
            self.active_index
        } else if let Some(i) = self.active_index {
            if i + 1 < self.entries.len() {
                Some(i + 1)
            } else {
                Some(i - 1)
            }
        } else {
            None
        };

        self.compare_gen_counter += 1;
        let cgen = self.compare_gen_counter;
        self.compare = Some(CompareState {
            layout: CompareLayout::SplitSlider,
            split_fraction: 0.5,
            dragging_split: false,
            compare_gen: cgen,
            key_a,
            display_a,
            index_b: initial_b_idx,
            key_b: None,
            display_b: None,
        });
        if let Some(idx_b) = initial_b_idx {
            self.load_compare_b_index(idx_b, cx);
        }
        cx.notify();
    }

    fn load_compare_b_index(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.entries.get(index) else {
            return;
        };
        let key_b = entry.image_key();
        self.load_compare_b_key(key_b, Some(index), cx);
    }

    fn load_compare_b_key(&mut self, key_b: ImageKey, index_b: Option<usize>, cx: &mut Context<Self>) {
        self.compare_gen_counter += 1;
        let cgen = self.compare_gen_counter;
        if let Some(cmp) = self.compare.as_mut() {
            cmp.compare_gen = cgen;
            cmp.index_b = index_b;
            cmp.key_b = Some(key_b.clone());
        }
        let _ = self.cmd_tx.send(UiCommand::LoadCompareB {
            key: key_b,
            compare_gen: cgen,
            viewport_px: self.current_viewport_device_px(),
        });
        cx.notify();
    }

    fn swap_compare_images(&mut self, cx: &mut Context<Self>) {
        let Some(cmp) = self.compare.as_mut() else {
            return;
        };
        let Some(disp_b) = cmp.display_b.take() else {
            return;
        };
        let Some(key_b) = cmp.key_b.take() else {
            return;
        };
        let old_a_key = std::mem::replace(&mut cmp.key_a, key_b.clone());
        let old_a_disp = std::mem::replace(&mut cmp.display_a, disp_b.clone());
        cmp.key_b = Some(old_a_key.clone());
        cmp.display_b = Some(old_a_disp);

        self.atlas.pin(Some(AtlasSlotKey {
            key: key_b.clone(),
            transform: disp_b.transform,
        }));
        self.atlas.pin_compare(Some(AtlasSlotKey {
            key: old_a_key,
            transform: TransformState::default(),
        }));
        self.active_key = Some(key_b);
        self.active_display = Some(disp_b);
        cx.notify();
    }

    fn toggle_inspector(&mut self, cx: &mut Context<Self>) {
        self.inspector_visible = !self.inspector_visible;
        if self.inspector_visible {
            self.ensure_inspector_requested();
        }
        cx.notify();
    }

    fn ensure_inspector_requested(&mut self) {
        let Some(key) = self.active_key.clone() else {
            return;
        };
        if self.inspector_data.as_ref().is_some_and(|(k, _, _)| k == &key) {
            return;
        }
        if self.inspector_requested_key.as_ref() == Some(&key) {
            return;
        }
        self.inspector_requested_key = Some(key.clone());
        let _ = self.cmd_tx.send(UiCommand::RequestInspectorData {
            key,
            nav_gen: self.nav_gen,
        });
    }

    fn toggle_picker(&mut self, cx: &mut Context<Self>) {
        self.picker_active = !self.picker_active;
        if self.picker_active {
            self.crop.cancel();
            if self.compare.is_some() {
                self.compare = None;
                self.atlas.pin_compare(None);
            }
            self.picker_last_pixel = None;
            self.picker_patch = None;
        } else {
            self.picker_patch = None;
            self.picker_last_pixel = None;
        }
        cx.notify();
    }

    fn maybe_sample_color_at(&mut self, local_cursor: (f32, f32)) {
        if !self.picker_active {
            return;
        }
        self.picker_cursor_local = local_cursor;
        let (Some(key), Some(d)) = (self.active_key.clone(), self.active_display.as_ref()) else {
            return;
        };
        let Some((px_x, px_y)) = self.camera.cursor_to_image_pixel(
            local_cursor,
            self.last_viewport_logical,
            self.last_scale_factor,
            d.native_size,
        ) else {
            self.picker_last_pixel = None;
            self.picker_patch = None;
            return;
        };
        if self.picker_last_pixel == Some((px_x, px_y)) {
            return;
        }
        self.picker_last_pixel = Some((px_x, px_y));
        self.picker_sample_gen += 1;
        let _ = self.cmd_tx.send(UiCommand::SamplePixels {
            key,
            nav_gen: self.nav_gen,
            sample_gen: self.picker_sample_gen,
            center_x: px_x,
            center_y: px_y,
            side: LOUPE_PATCH_SIDE,
            transform: self.camera.transform,
        });
    }

    fn toggle_crop_mode(&mut self, cx: &mut Context<Self>) {
        if self.crop.active {
            self.crop.cancel();
            cx.notify();
            return;
        }
        let Some(d) = &self.active_display else {
            return;
        };
        self.picker_active = false;
        self.picker_patch = None;
        if self.compare.is_some() {
            self.compare = None;
            self.atlas.pin_compare(None);
        }
        let (ew, eh) = self.camera.effective_image_size(d.native_size);
        self.crop.begin(ew, eh);
        cx.notify();
    }

    fn trigger_export_crop(&mut self) {
        let Some(key) = self.active_key.clone() else {
            return;
        };
        let _ = self.cmd_tx.send(UiCommand::ExportCrop {
            key,
            format: self.crop.format,
            quality: self.crop.quality,
            crop: Some(self.crop.rect),
            transform: self.camera.transform,
            annotations: self.annotate.items.clone(),
            strip_metadata: self.strip_metadata,
        });
    }

    fn drain_blur_cache(&mut self) {
        for (_, patch) in self.blur_patch_cache.drain() {
            self.blur_pending_drops.push(patch.image);
        }
    }

    fn build_or_get_blur_patches(
        &mut self,
        items: &[AnnotationItem],
        draft: Option<&AnnotationItem>,
        frame_index: usize,
        effective_size: Option<(u32, u32)>,
    ) -> (Vec<Option<BlurPatch>>, Option<BlurPatch>) {
        let (Some(d), Some(eff)) = (self.active_display.as_ref(), effective_size) else {
            return (vec![None; items.len()], None);
        };
        let safe_frame = frame_index.min(d.atlas_entry.image.frame_count().saturating_sub(1));
        let img_ptr = Arc::as_ptr(&d.atlas_entry.image) as usize;
        let fw = d.atlas_entry.frame_width;
        let fh = d.atlas_entry.frame_height;
        let frame_bytes = d.atlas_entry.image.as_bytes(safe_frame);

        let key_for = |it: &AnnotationItem| -> BlurCacheKey {
            let min_x = it.x0.min(it.x1);
            let min_y = it.y0.min(it.y1);
            let max_x = it.x0.max(it.x1);
            let max_y = it.y0.max(it.y1);
            (
                img_ptr,
                safe_frame,
                (min_x * 10.0).round() as i32,
                (min_y * 10.0).round() as i32,
                (max_x * 10.0).round() as i32,
                (max_y * 10.0).round() as i32,
                (it.stroke_px * 10.0).round() as i32,
            )
        };

        let mut used_keys: HashSet<BlurCacheKey> = HashSet::new();
        let mut resolve_one = |it: &AnnotationItem| -> Option<BlurPatch> {
            if it.tool != AnnotationTool::Blur {
                return None;
            }
            let k = key_for(it);
            used_keys.insert(k);
            if let Some(existing) = self.blur_patch_cache.get(&k) {
                return Some(existing.clone());
            }
            let bytes = frame_bytes?;
            let patch = build_blur_patch(bytes, fw, fh, eff, it)?;
            self.blur_patch_cache.insert(k, patch.clone());
            Some(patch)
        };

        let patches: Vec<Option<BlurPatch>> = items.iter().map(&mut resolve_one).collect();
        let draft_patch = draft.and_then(resolve_one);

        let stale: Vec<BlurCacheKey> = self
            .blur_patch_cache
            .keys()
            .filter(|k| !used_keys.contains(*k))
            .copied()
            .collect();
        for k in stale {
            if let Some(removed) = self.blur_patch_cache.remove(&k) {
                self.blur_pending_drops.push(removed.image);
            }
        }

        (patches, draft_patch)
    }

    fn toggle_annotate(&mut self, cx: &mut Context<Self>) {
        self.annotate.active = !self.annotate.active;
        if self.annotate.active {
            self.stop_slideshow();
            self.crop.cancel();
            self.picker_active = false;
            self.picker_patch = None;
            if self.compare.is_some() {
                self.compare = None;
                self.atlas.pin_compare(None);
            }
        } else {
            self.annotate.draft = None;
            self.annotate.drag = None;
            self.annotate.selected = None;
            self.annotate.editing_text = None;
            self.annotate.select_mode = false;
        }
        cx.notify();
    }

    fn trigger_save_permanent(&mut self) {
        let (Some(key), Some(d)) = (self.active_key.clone(), self.active_display.as_ref()) else {
            return;
        };
        let _ = self.cmd_tx.send(UiCommand::SavePermanent {
            key,
            format: d.format,
            quality: self.crop.quality,
            crop: self.crop.active.then_some(self.crop.rect),
            transform: self.camera.transform,
            annotations: self.annotate.items.clone(),
            strip_metadata: self.strip_metadata,
        });
    }

    fn trigger_export_frame(&self) {
        let Some(key) = self.active_key.clone() else {
            return;
        };
        let _ = self.cmd_tx.send(UiCommand::ExportAnimationFrame {
            key,
            frame_index: self.anim_frame_index,
            transform: self.camera.transform,
        });
    }

    fn current_triage(&self) -> PhotoTriage {
        self.active_key
            .as_ref()
            .and_then(|k| self.triage.get(&k.path).copied())
            .unwrap_or_default()
    }

    fn set_triage_flag(&mut self, flag: CullFlag, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.active_key.as_ref() else {
            return;
        };
        let path = key.path.clone();
        let mut st = self.triage.get(&path).copied().unwrap_or_default();
        st.flag = if st.flag == flag {
            CullFlag::Unflagged
        } else {
            flag
        };
        if st.is_empty() {
            self.triage.remove(&path);
        } else {
            self.triage.insert(path.clone(), st);
        }
        let _ = self.cmd_tx.send(UiCommand::SetPhotoTriage { path, triage: st });
        let msg = match st.flag {
            CullFlag::Picked => "Flagged as Picked",
            CullFlag::Rejected => "Flagged as Rejected",
            CullFlag::Unflagged => "Flag cleared",
        };
        self.show_toast(msg.into(), None, false, window, cx);
    }

    fn set_triage_rating(&mut self, rating: u8, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.active_key.as_ref() else {
            return;
        };
        let path = key.path.clone();
        let mut st = self.triage.get(&path).copied().unwrap_or_default();
        st.rating = rating.min(5);
        if st.is_empty() {
            self.triage.remove(&path);
        } else {
            self.triage.insert(path.clone(), st);
        }
        let _ = self.cmd_tx.send(UiCommand::SetPhotoTriage { path, triage: st });
        let msg = if st.rating == 0 {
            "Rating cleared".to_string()
        } else {
            format!("Rated {}", st.stars_label())
        };
        self.show_toast(msg, None, false, window, cx);
    }

    fn trash_rejected_batch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rejected: Vec<PathBuf> = self
            .entries
            .iter()
            .filter(|e| {
                self.triage
                    .get(&e.path)
                    .is_some_and(|t| t.flag == CullFlag::Rejected)
            })
            .map(|e| e.path.clone())
            .collect();
        if rejected.is_empty() {
            self.show_toast("No rejected photos to trash".into(), None, false, window, cx);
            return;
        }
        let _ = self.cmd_tx.send(UiCommand::TrashBatch(rejected));
    }

    fn copy_picked_batch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked: Vec<PathBuf> = self
            .entries
            .iter()
            .filter(|e| {
                self.triage
                    .get(&e.path)
                    .is_some_and(|t| t.flag == CullFlag::Picked)
            })
            .map(|e| e.path.clone())
            .collect();
        if picked.is_empty() {
            self.show_toast("No picked photos to copy".into(), None, false, window, cx);
            return;
        }
        let _ = self.cmd_tx.send(UiCommand::CopyFilesToClipboard(picked));
    }

    fn copy_text_native(
        &mut self,
        text: String,
        label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.show_toast(label.to_string(), None, false, window, cx);
    }

    fn request_transformed_frame(&mut self, high_quality: bool) {
        let Some(key) = self.active_key.clone() else {
            return;
        };
        let Some(display) = &self.active_display else {
            return;
        };
        let desired = self.camera.desired_tier1_device_size(
            self.last_viewport_logical,
            self.last_scale_factor,
            display.native_size,
        );
        self.last_requested_tier1 = desired;
        self.tile_gen += 1;
        self.in_flight_tiles.clear();
        self.atlas.clear_tiles();
        let _ = self.cmd_tx.send(UiCommand::RequestViewportFrame {
            key,
            nav_gen: self.nav_gen,
            viewport_px: desired,
            transform: self.camera.transform,
            high_quality,
        });
    }

    fn maybe_request_higher_res_tier1(&mut self) {
        if self.compare.is_some() {
            return;
        }
        let Some((native_size, is_raw_preview, cur_w, cur_h, disp_transform)) =
            self.active_display.as_ref().map(|d| {
                (
                    d.native_size,
                    d.is_raw_preview,
                    d.atlas_entry.frame_width,
                    d.atlas_entry.frame_height,
                    d.transform,
                )
            })
        else {
            return;
        };
        let resolved_zoom = self.camera.resolved_zoom(
            self.last_viewport_logical,
            self.last_scale_factor,
            native_size,
        );
        if is_raw_preview && resolved_zoom > 1.01 {
            self.trigger_raw_full_develop();
        }
        let desired = self.camera.desired_tier1_device_size(
            self.last_viewport_logical,
            self.last_scale_factor,
            native_size,
        );
        let needs_upgrade = (desired.0 > cur_w.saturating_mul(115) / 100
            || desired.1 > cur_h.saturating_mul(115) / 100)
            && desired != self.last_requested_tier1;
        let transform_mismatch = disp_transform != self.camera.transform;
        if needs_upgrade || transform_mismatch {
            self.request_transformed_frame(true);
        }
        self.sync_tier2_tiles();
    }

    fn sync_tier2_tiles(&mut self) {
        if self.compare.is_some() {
            return;
        }
        let (Some(key), Some(d)) = (self.active_key.clone(), self.active_display.as_ref()) else {
            self.atlas.clear_tiles();
            self.in_flight_tiles.clear();
            self.active_tile_bucket = None;
            return;
        };
        let vp = self.last_viewport_logical;
        let scale = self.last_scale_factor;
        let resolved_zoom = self.camera.resolved_zoom(vp, scale, d.native_size);

        if !ViewportCamera::needs_tier2_tiling(d.native_size, d.is_vector, resolved_zoom) {
            if self.active_tile_bucket.is_some() {
                self.tile_gen += 1;
                self.active_tile_bucket = None;
                self.in_flight_tiles.clear();
                self.atlas.clear_tiles();
            }
            return;
        }

        let bucket = if d.is_vector {
            ViewportCamera::vector_zoom_bucket_hundredths(resolved_zoom)
        } else {
            100
        };

        if self.active_tile_bucket != Some(bucket) {
            self.tile_gen += 1;
            self.active_tile_bucket = Some(bucket);
            self.in_flight_tiles.clear();
        }
        self.atlas
            .retain_tiles_for(&key, self.camera.transform, bucket);

        let coords =
            self.camera
                .visible_tile_coords(vp, scale, d.native_size, TIER2_TILE_SIZE, bucket, 1);

        let mut visible_slots = HashSet::with_capacity(coords.len());
        let mut missing = Vec::new();
        for coord in coords {
            let slot = TileSlotKey {
                key: key.clone(),
                transform: self.camera.transform,
                coord,
            };
            visible_slots.insert(slot.clone());
            if !self.atlas.has_tile(&slot) && !self.in_flight_tiles.contains(&coord) {
                self.in_flight_tiles.insert(coord);
                missing.push(coord);
            }
        }
        self.atlas.set_visible_tiles(visible_slots);

        if !missing.is_empty() {
            let _ = self.cmd_tx.send(UiCommand::RequestTiles {
                key,
                nav_gen: self.nav_gen,
                tile_gen: self.tile_gen,
                transform: self.camera.transform,
                coords: missing,
            });
        }
    }

    fn toggle_filmstrip(&mut self, cx: &mut Context<Self>) {
        self.filmstrip.visible = !self.filmstrip.visible;
        self.config.show_filmstrip = self.filmstrip.visible;
        let _ = self.cmd_tx.send(UiCommand::ConfigChanged(self.config.clone()));
        if self.filmstrip.visible {
            if let Some(idx) = self.active_index {
                self.filmstrip.ensure_index_visible(
                    idx,
                    self.entries.len(),
                    self.last_viewport_logical.0,
                );
            }
            self.request_visible_thumbnails();
        }
        cx.notify();
    }

    fn toggle_grid_view(&mut self, cx: &mut Context<Self>) {
        self.grid.visible = !self.grid.visible;
        if self.grid.visible {
            self.stop_slideshow();
            self.crop.cancel();
            self.picker_active = false;
            self.picker_patch = None;
            if let Some(idx) = self.active_index {
                self.grid.ensure_index_visible(
                    idx,
                    self.entries.len(),
                    self.last_window_content_logical.0,
                    self.last_window_content_logical.1,
                );
            }
            self.request_grid_thumbnails();
        }
        cx.notify();
    }

    fn request_grid_thumbnails(&mut self) {
        if !self.grid.visible || self.entries.is_empty() {
            return;
        }
        let range = self.grid.request_range(
            self.entries.len(),
            self.last_window_content_logical.0,
            self.last_window_content_logical.1,
        );
        let mut batch = Vec::new();
        for idx in range {
            if let Some(entry) = self.entries.get(idx) {
                let key = entry.image_key();
                if !self.atlas.has_thumbnail(&key) && !self.requested_thumbs.contains(&key) {
                    self.requested_thumbs.insert(key);
                    batch.push(entry.clone());
                }
            }
        }
        if !batch.is_empty() {
            let _ = self.cmd_tx.send(UiCommand::RequestThumbnails {
                entries: batch,
                size: ThumbnailSize::Large,
            });
        }
    }

    fn stop_slideshow(&mut self) {
        if self.slideshow_active {
            self.slideshow_active = false;
            self.slideshow_gen += 1;
        }
    }

    fn toggle_slideshow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.slideshow_active {
            self.stop_slideshow();
            cx.notify();
            return;
        }
        if self.entries.len() < 2 {
            self.show_toast("Slideshow needs at least 2 images".into(), None, false, window, cx);
            return;
        }
        self.grid.visible = false;
        self.crop.cancel();
        self.picker_active = false;
        self.picker_patch = None;
        if self.compare.is_some() {
            self.compare = None;
            self.atlas.pin_compare(None);
        }
        self.slideshow_active = true;
        self.slideshow_gen += 1;
        let expected_gen = self.slideshow_gen;
        let interval = Duration::from_secs(self.config.slideshow_interval_secs.clamp(1, 60) as u64);
        cx.notify();

        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            loop {
                executor.timer(interval).await;
                let keep_going = this
                    .update(cx, |this, cx| {
                        if !this.slideshow_active || this.slideshow_gen != expected_gen {
                            return false;
                        }
                        if this.modal.is_some() || this.grid.visible || this.entries.len() < 2 {
                            return true;
                        }
                        let cur = this.active_index.unwrap_or(0);
                        let next = (cur + 1) % this.entries.len();
                        this.active_index = Some(next);
                        this.nav_gen += 1;
                        this.crop.cancel();
                        this.picker_patch = None;
                        this.picker_last_pixel = None;
                        if let Some(entry) = this.entries.get(next) {
                            let _ = this.cmd_tx.send(UiCommand::Navigate {
                                index: next,
                                nav_gen: this.nav_gen,
                                viewport_px: this.current_viewport_device_px(),
                                transform: TransformState::default(),
                            });
                            let _ = entry;
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    fn trigger_open_file_dialog(&self) {
        let initial_dir = self
            .active_key
            .as_ref()
            .and_then(|k| k.path.parent().map(|p| p.to_path_buf()));
        let _ = self.cmd_tx.send(UiCommand::OpenFileDialog { initial_dir });
    }

    fn trigger_save_as(&self) {
        let Some(key) = self.active_key.clone() else {
            return;
        };
        let _ = self.cmd_tx.send(UiCommand::SaveImageAs {
            key,
            format: self.crop.format,
            quality: self.crop.quality,
            crop: self.crop.active.then_some(self.crop.rect),
            transform: self.camera.transform,
            annotations: self.annotate.items.clone(),
            strip_metadata: self.strip_metadata,
        });
    }

    fn trigger_set_wallpaper(&self) {
        let Some(key) = self.active_key.as_ref() else {
            return;
        };
        let _ = self.cmd_tx.send(UiCommand::SetAsWallpaper {
            path: key.path.clone(),
        });
    }

    fn set_sort_order(&mut self, order: SortOrder, cx: &mut Context<Self>) {
        self.config.sort_order = order;
        let _ = self.cmd_tx.send(UiCommand::SetSortOrder(order));
        let _ = self.cmd_tx.send(UiCommand::ConfigChanged(self.config.clone()));
        cx.notify();
    }

    fn cycle_sort_order(&mut self, cx: &mut Context<Self>) {
        let next = self.config.sort_order.next();
        self.set_sort_order(next, cx);
    }

    fn cycle_checkerboard(&mut self, cx: &mut Context<Self>) {
        self.config.checkerboard_style = self.config.checkerboard_style.next();
        let _ = self.cmd_tx.send(UiCommand::ConfigChanged(self.config.clone()));
        cx.notify();
    }

    fn open_command_palette(&mut self, cx: &mut Context<Self>) {
        self.modal = Some(ModalKind::CommandPalette {
            query: String::new(),
            selected: 0,
        });
        cx.notify();
    }

    fn open_quick_jump(&mut self, cx: &mut Context<Self>) {
        self.modal = Some(ModalKind::QuickJump {
            query: String::new(),
            selected: 0,
        });
        cx.notify();
    }

    fn open_with_modal(&mut self, cx: &mut Context<Self>) {
        let (Some(key), Some(d)) = (self.active_key.as_ref(), self.active_display.as_ref()) else {
            return;
        };
        let path = key.path.clone();
        let format = d.format;
        self.modal = Some(ModalKind::OpenWith {
            path: path.clone(),
            apps: Vec::new(),
            selected: 0,
            loading: true,
        });
        let _ = self.cmd_tx.send(UiCommand::RequestOpenWithApps { path, format });
        cx.notify();
    }

    fn open_shortcuts_help(&mut self, cx: &mut Context<Self>) {
        self.modal = Some(ModalKind::ShortcutsHelp);
        cx.notify();
    }

    fn execute_palette_command(
        &mut self,
        cmd: PaletteCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.modal = None;
        match cmd {
            PaletteCommand::OpenFile => self.trigger_open_file_dialog(),
            PaletteCommand::SaveAs => self.trigger_save_as(),
            PaletteCommand::SetAsWallpaper => self.trigger_set_wallpaper(),
            PaletteCommand::OpenWith => self.open_with_modal(cx),
            PaletteCommand::ToggleGrid => self.toggle_grid_view(cx),
            PaletteCommand::ToggleFilmstrip => self.toggle_filmstrip(cx),
            PaletteCommand::ToggleCompare => self.toggle_compare_mode(cx),
            PaletteCommand::ToggleInspector => self.toggle_inspector(cx),
            PaletteCommand::TogglePicker => self.toggle_picker(cx),
            PaletteCommand::ToggleCrop => self.toggle_crop_mode(cx),
            PaletteCommand::ToggleAnnotate => self.toggle_annotate(cx),
            PaletteCommand::SavePermanent => self.trigger_save_permanent(),
            PaletteCommand::ExportFrame => self.trigger_export_frame(),
            PaletteCommand::FlagPick => self.set_triage_flag(CullFlag::Picked, window, cx),
            PaletteCommand::FlagReject => self.set_triage_flag(CullFlag::Rejected, window, cx),
            PaletteCommand::FlagClear => self.set_triage_flag(CullFlag::Unflagged, window, cx),
            PaletteCommand::TrashRejected => self.trash_rejected_batch(window, cx),
            PaletteCommand::CopyPicked => self.copy_picked_batch(window, cx),
            PaletteCommand::ToggleSlideshow => self.toggle_slideshow(window, cx),
            PaletteCommand::Print => self.trigger_print(),
            PaletteCommand::CycleSortOrder => self.cycle_sort_order(cx),
            PaletteCommand::SetSort(order) => self.set_sort_order(order, cx),
            PaletteCommand::RotateCw => {
                self.camera.transform.rotate_cw();
                self.camera.pan_logical = (0.0, 0.0);
                self.crop.cancel();
                self.request_transformed_frame(true);
            }
            PaletteCommand::RotateCcw => {
                self.camera.transform.rotate_ccw();
                self.camera.pan_logical = (0.0, 0.0);
                self.crop.cancel();
                self.request_transformed_frame(true);
            }
            PaletteCommand::FlipH => {
                self.camera.transform.toggle_flip_h();
                self.request_transformed_frame(true);
            }
            PaletteCommand::FlipV => {
                self.camera.transform.toggle_flip_v();
                self.request_transformed_frame(true);
            }
            PaletteCommand::CycleTheme => self.cycle_theme(cx),
            PaletteCommand::CycleCheckerboard => self.cycle_checkerboard(cx),
            PaletteCommand::TogglePixelGrid => {
                self.show_pixel_grid = !self.show_pixel_grid;
            }
            PaletteCommand::ToggleFullscreen => window.toggle_fullscreen(),
            PaletteCommand::CopyImage => {
                if let Some(key) = self.active_key.clone() {
                    let _ = self.cmd_tx.send(UiCommand::CopyImageToClipboard {
                        key,
                        transform: self.camera.transform,
                        annotations: self.annotate.items.clone(),
                    });
                }
            }
            PaletteCommand::CopyFileUri => {
                if let Some(key) = self.active_key.clone() {
                    let _ = self.cmd_tx.send(UiCommand::CopyFileToClipboard { path: key.path });
                }
            }
            PaletteCommand::RevealInFileManager => {
                if let Some(key) = self.active_key.clone() {
                    let _ = self.cmd_tx.send(UiCommand::RevealInFileManager { path: key.path });
                }
            }
            PaletteCommand::MoveToTrash => self.trigger_trash(),
            PaletteCommand::UndoTrash => self.trigger_undo_trash(),
            PaletteCommand::RunOcr => self.trigger_ocr(window, cx),
            PaletteCommand::FindSimilar => self.trigger_find_similar(window, cx),
            PaletteCommand::ToggleSingleInstance => {
                self.config.single_instance = !self.config.single_instance;
                let _ = self.cmd_tx.send(UiCommand::ConfigChanged(self.config.clone()));
                let msg = if self.config.single_instance {
                    "Single-instance reuse enabled"
                } else {
                    "Single-instance reuse disabled"
                };
                self.show_toast(msg.into(), None, false, window, cx);
            }
            PaletteCommand::ShowShortcuts => self.open_shortcuts_help(cx),
        }
        cx.notify();
    }

    fn request_visible_thumbnails(&mut self) {
        if !self.filmstrip.visible || self.entries.is_empty() {
            return;
        }
        let range = self
            .filmstrip
            .request_range(self.entries.len(), self.last_viewport_logical.0);
        let mut batch = Vec::new();
        for idx in range {
            if let Some(entry) = self.entries.get(idx) {
                let key = entry.image_key();
                if !self.atlas.has_thumbnail(&key) && !self.requested_thumbs.contains(&key) {
                    self.requested_thumbs.insert(key);
                    batch.push(entry.clone());
                }
            }
        }
        if !batch.is_empty() {
            let _ = self.cmd_tx.send(UiCommand::RequestThumbnails {
                entries: batch,
                size: ThumbnailSize::Large,
            });
        }
    }

    fn wake_hud(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.hud_visible = true;
        self.hud_deadline_gen += 1;
        let expected_gen = self.hud_deadline_gen;
        cx.notify();

        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            executor.timer(HUD_AUTO_HIDE_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if this.hud_deadline_gen == expected_gen
                    && !this.hud_hovered
                    && !this.crop.active
                    && !this.picker_active
                    && this.compare.is_none()
                {
                    this.hud_visible = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn show_toast(
        &mut self,
        message: String,
        undo_receipt: Option<TrashReceipt>,
        is_error: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toast_gen += 1;
        let expected_gen = self.toast_gen;
        self.toast = Some(ToastState {
            message,
            undo_receipt,
            is_error,
            shown_at: Instant::now(),
        });
        cx.notify();

        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            executor.timer(TOAST_AUTO_HIDE_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if this.toast_gen == expected_gen {
                    this.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn trigger_trash(&mut self) {
        if let Some(key) = &self.active_key {
            let _ = self.cmd_tx.send(UiCommand::TrashCurrent {
                path: key.path.clone(),
            });
        }
    }

    fn trigger_undo_trash(&mut self) {
        if let Some(receipt) = self.toast.as_ref().and_then(|t| t.undo_receipt.clone()) {
            self.toast = None;
            let _ = self.cmd_tx.send(UiCommand::UndoTrash { receipt });
        }
    }

    fn request_qr_detection(
        &self,
        key: &ImageKey,
        nav_gen: u64,
        transform: TransformState,
    ) {
        let _ = self.cmd_tx.send(UiCommand::DetectQr {
            key: key.clone(),
            nav_gen,
            transform,
        });
    }

    fn trigger_ocr(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.active_key.clone() else {
            return;
        };
        let _ = self.cmd_tx.send(UiCommand::RunOcr {
            key,
            transform: self.camera.transform,
        });
        self.show_toast("Running local OCR…".into(), None, false, window, cx);
    }

    fn trigger_find_similar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.active_key.clone() else {
            return;
        };
        let _ = self.cmd_tx.send(UiCommand::FindSimilar {
            key,
            nav_gen: self.nav_gen,
        });
        self.show_toast("Scanning folder for similar shots…".into(), None, false, window, cx);
    }

    fn cycle_theme(&mut self, cx: &mut Context<Self>) {
        self.theme_kind = self.theme_kind.next();
        self.config.theme_mode = self.theme_kind.slug().to_string();
        let _ = self.cmd_tx.send(UiCommand::ThemeChanged(self.theme_kind));
        let _ = self.cmd_tx.send(UiCommand::ConfigChanged(self.config.clone()));
        cx.notify();
    }

    fn collect_paint_tiles(&mut self) -> Vec<PaintTile> {
        if self.compare.is_some() {
            return Vec::new();
        }
        let (Some(key), Some(d), Some(bucket)) = (
            self.active_key.clone(),
            self.active_display.as_ref(),
            self.active_tile_bucket,
        ) else {
            return Vec::new();
        };
        let vp = self.last_viewport_logical;
        let scale = self.last_scale_factor;
        let coords =
            self.camera
                .visible_tile_coords(vp, scale, d.native_size, TIER2_TILE_SIZE, bucket, 0);
        let mut out = Vec::with_capacity(coords.len());
        for coord in coords {
            let slot = TileSlotKey {
                key: key.clone(),
                transform: self.camera.transform,
                coord,
            };
            if let Some(entry) = self.atlas.get_tile(&slot) {
                let rect = self.camera.tile_rect_logical(
                    coord,
                    entry.width,
                    entry.height,
                    TIER2_TILE_SIZE,
                    vp,
                    scale,
                    d.native_size,
                );
                out.push(PaintTile {
                    image: entry.image.clone(),
                    rect_local: rect,
                });
            }
        }
        out
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control;
        let shift = event.keystroke.modifiers.shift;
        let alt = event.keystroke.modifiers.alt;

        // Any key closes the `⋯` menu; Escape does nothing else.
        if self.more_menu_open {
            self.more_menu_open = false;
            cx.notify();
            if key == "escape" {
                return;
            }
        }

        // 1. Active modal overlay consumes all keyboard input.
        if self.modal.is_some() {
            self.handle_modal_key(event, window, cx);
            return;
        }

        // 1b. Inline Markup text entry consumes keyboard input cleanly.
        if self.annotate.active
            && let Some(idx) = self.annotate.editing_text
        {
            match key {
                "escape" | "enter" => {
                    self.annotate.finish_text_edit();
                    cx.notify();
                }
                "backspace" => {
                    if let Some(it) = self.annotate.items.get_mut(idx) {
                        it.text.pop();
                        cx.notify();
                    }
                }
                _ if !ctrl && !alt => {
                    if let Some(ch) = event.keystroke.key_char.as_deref()
                        && !ch.is_empty()
                        && ch.chars().all(|c| !c.is_control())
                        && let Some(it) = self.annotate.items.get_mut(idx)
                    {
                        it.text.push_str(ch);
                        cx.notify();
                    } else if key.len() == 1
                        && let Some(it) = self.annotate.items.get_mut(idx)
                    {
                        it.text.push_str(key);
                        cx.notify();
                    }
                }
                _ => {}
            }
            return;
        }

        // 1c. Selected annotation delete / arrow nudge in Markup mode (before Trash / navigation).
        if self.annotate.active && self.annotate.selected.is_some() && !ctrl && !alt {
            let step = if shift { 10.0 } else { 2.0 };
            match key {
                "delete" | "backspace" => {
                    self.annotate.delete_selected();
                    cx.notify();
                    return;
                }
                "left" => {
                    self.annotate.nudge_selected(-step, 0.0);
                    cx.notify();
                    return;
                }
                "right" => {
                    self.annotate.nudge_selected(step, 0.0);
                    cx.notify();
                    return;
                }
                "up" => {
                    self.annotate.nudge_selected(0.0, -step);
                    cx.notify();
                    return;
                }
                "down" => {
                    self.annotate.nudge_selected(0.0, step);
                    cx.notify();
                    return;
                }
                _ => {}
            }
        }

        // 2. Global overlay/file shortcuts (always work, including in Grid Overview).
        match (ctrl, shift, key) {
            (true, true, "w") => {
                self.trigger_set_wallpaper();
                return;
            }
            (true, false, "w") => {
                window.remove_window();
                return;
            }
            (true, true, "p") => {
                self.open_command_palette(cx);
                return;
            }
            (true, false, "k") => {
                self.open_quick_jump(cx);
                return;
            }
            (true, false, "o") => {
                self.trigger_open_file_dialog();
                return;
            }
            (true, true, "o") => {
                self.cycle_sort_order(cx);
                return;
            }
            (true, false, "g") => {
                self.toggle_grid_view(cx);
                return;
            }
            (false, _, "f1") | (false, _, "?") => {
                self.open_shortcuts_help(cx);
                return;
            }
            (false, false, "f5") => {
                self.toggle_slideshow(window, cx);
                return;
            }
            _ => {}
        }

        // 3. Grid Overview navigation keys.
        if self.grid.visible {
            let cols = self.grid.columns(self.last_window_content_logical.0) as isize;
            let total = self.entries.len();
            match (ctrl, shift, key) {
                (_, _, "escape") => {
                    self.grid.visible = false;
                    cx.notify();
                }
                (_, _, "left") => {
                    self.grid.move_selection(
                        -1,
                        total,
                        self.last_window_content_logical.0,
                        self.last_window_content_logical.1,
                    );
                    self.request_grid_thumbnails();
                    cx.notify();
                }
                (_, _, "right") => {
                    self.grid.move_selection(
                        1,
                        total,
                        self.last_window_content_logical.0,
                        self.last_window_content_logical.1,
                    );
                    self.request_grid_thumbnails();
                    cx.notify();
                }
                (_, _, "up") => {
                    self.grid.move_selection(
                        -cols,
                        total,
                        self.last_window_content_logical.0,
                        self.last_window_content_logical.1,
                    );
                    self.request_grid_thumbnails();
                    cx.notify();
                }
                (_, _, "down") => {
                    self.grid.move_selection(
                        cols,
                        total,
                        self.last_window_content_logical.0,
                        self.last_window_content_logical.1,
                    );
                    self.request_grid_thumbnails();
                    cx.notify();
                }
                (_, _, "pageup") => {
                    self.grid.move_selection(
                        -(cols * 3),
                        total,
                        self.last_window_content_logical.0,
                        self.last_window_content_logical.1,
                    );
                    self.request_grid_thumbnails();
                    cx.notify();
                }
                (_, _, "pagedown") => {
                    self.grid.move_selection(
                        cols * 3,
                        total,
                        self.last_window_content_logical.0,
                        self.last_window_content_logical.1,
                    );
                    self.request_grid_thumbnails();
                    cx.notify();
                }
                (_, _, "home") => {
                    self.grid.ensure_index_visible(
                        0,
                        total,
                        self.last_window_content_logical.0,
                        self.last_window_content_logical.1,
                    );
                    self.request_grid_thumbnails();
                    cx.notify();
                }
                (_, _, "end") if total > 0 => {
                    self.grid.ensure_index_visible(
                        total - 1,
                        total,
                        self.last_window_content_logical.0,
                        self.last_window_content_logical.1,
                    );
                    self.request_grid_thumbnails();
                    cx.notify();
                }
                (_, _, "enter") if total > 0 => {
                    let target = self.grid.selected_index.min(total - 1);
                    self.grid.visible = false;
                    self.navigate_to(target, window, cx);
                }
                (_, _, "t") if !ctrl => self.cycle_theme(cx),
                (_, _, "f") | (_, _, "f11") if !ctrl => {
                    window.toggle_fullscreen();
                    cx.notify();
                }
                _ => {}
            }
            return;
        }

        if !ctrl && !alt && event.keystroke.key_char.as_deref() == Some("?") {
            self.open_shortcuts_help(cx);
            return;
        }

        match (ctrl, shift, key) {
            (true, true, "z") if self.annotate.active => {
                self.annotate.redo();
                cx.notify();
            }
            (true, false, "z") => {
                if self.annotate.active && self.annotate.can_undo() {
                    self.annotate.undo();
                } else {
                    self.trigger_undo_trash();
                }
                cx.notify();
            }
            (true, false, "s") => {
                self.trigger_save_permanent();
            }
            (true, false, "c") => {
                if self.picker_active
                    && let Some(patch) = &self.picker_patch
                {
                    let hex = patch.hex_rgb();
                    self.copy_text_native(hex.clone(), &format!("Copied {hex}"), window, cx);
                } else if let Some(key) = self.active_key.clone() {
                    let _ = self.cmd_tx.send(UiCommand::CopyImageToClipboard {
                        key,
                        transform: self.camera.transform,
                        annotations: self.annotate.items.clone(),
                    });
                }
            }
            (true, true, "c") => {
                if let Some(key) = self.active_key.clone() {
                    let _ = self.cmd_tx.send(UiCommand::CopyFileToClipboard { path: key.path });
                }
            }
            (true, true, "r") => {
                if let Some(key) = self.active_key.clone() {
                    let _ = self.cmd_tx.send(UiCommand::RevealInFileManager { path: key.path });
                }
            }
            (true, true, "s") => {
                self.trigger_save_as();
            }
            (true, false, "t") => {
                self.trigger_ocr(window, cx);
            }
            (true, true, "d") => {
                self.trigger_find_similar(window, cx);
            }
            (true, _, "e") => {
                self.stop_slideshow();
                self.toggle_crop_mode(cx);
            }
            (true, false, "p") => {
                self.trigger_print();
            }
            (false, true, "enter") => {
                self.open_with_modal(cx);
            }
            (_, _, "enter") if self.crop.active => {
                self.trigger_export_crop();
            }
            (_, _, "escape") => {
                if self.annotate.active {
                    if self.annotate.selected.is_some() || self.annotate.drag.is_some() {
                        self.annotate.selected = None;
                        self.annotate.drag = None;
                        cx.notify();
                    } else {
                        self.annotate.active = false;
                        self.annotate.select_mode = false;
                        self.annotate.draft = None;
                        self.annotate.editing_text = None;
                        cx.notify();
                    }
                } else if self.slideshow_active {
                    self.stop_slideshow();
                    cx.notify();
                } else if self.crop.active {
                    self.crop.cancel();
                    cx.notify();
                } else if self.picker_active {
                    self.picker_active = false;
                    self.picker_patch = None;
                    cx.notify();
                } else if self.compare.is_some() {
                    self.compare = None;
                    self.atlas.pin_compare(None);
                    cx.notify();
                } else if window.is_fullscreen() {
                    window.toggle_fullscreen();
                } else {
                    window.remove_window();
                }
            }
            (_, _, "c") => self.toggle_compare_mode(cx),
            (false, false, "a") => self.toggle_annotate(cx),
            (false, false, "m") => self.set_triage_flag(CullFlag::Picked, window, cx),
            (false, false, "x") => self.set_triage_flag(CullFlag::Rejected, window, cx),
            (false, false, "u") => self.set_triage_flag(CullFlag::Unflagged, window, cx),
            (false, false, "0") if alt => self.set_triage_rating(0, window, cx),
            (false, false, "1") if alt => self.set_triage_rating(1, window, cx),
            (false, false, "2") if alt => self.set_triage_rating(2, window, cx),
            (false, false, "3") if alt => self.set_triage_rating(3, window, cx),
            (false, false, "4") if alt => self.set_triage_rating(4, window, cx),
            (false, false, "5") if alt => self.set_triage_rating(5, window, cx),
            (_, _, "tab") if self.compare.is_some() => {
                if let Some(cmp) = self.compare.as_mut() {
                    cmp.layout = match cmp.layout {
                        CompareLayout::SideBySide => CompareLayout::SplitSlider,
                        CompareLayout::SplitSlider => CompareLayout::SideBySide,
                    };
                    cx.notify();
                }
            }
            (_, _, "s") if self.compare.is_some() => {
                self.swap_compare_images(cx);
            }
            (_, _, "i") => self.toggle_inspector(cx),
            (_, _, "p") => self.toggle_picker(cx),
            (_, _, "right") => self.navigate_delta(1, window, cx),
            (_, _, "left") => self.navigate_delta(-1, window, cx),
            (_, _, "home") => self.navigate_to(0, window, cx),
            (_, _, "end") => {
                if !self.entries.is_empty() {
                    self.navigate_to(self.entries.len() - 1, window, cx);
                }
            }
            (_, _, "0") => {
                if let Some(d) = &self.active_display {
                    self.camera.fit_to_window(
                        self.last_viewport_logical,
                        self.last_scale_factor,
                        d.native_size,
                    );
                    self.sync_tier2_tiles();
                    cx.notify();
                }
            }
            (_, _, "1") => {
                if let Some(d) = &self.active_display {
                    let center = (
                        self.last_viewport_logical.0 * 0.5,
                        self.last_viewport_logical.1 * 0.5,
                    );
                    self.camera.set_zoom_100(
                        center,
                        self.last_viewport_logical,
                        self.last_scale_factor,
                        d.native_size,
                    );
                    self.maybe_request_higher_res_tier1();
                    cx.notify();
                }
            }
            (_, _, "+") | (_, _, "=") => {
                if let Some(d) = &self.active_display {
                    let center = (
                        self.last_viewport_logical.0 * 0.5,
                        self.last_viewport_logical.1 * 0.5,
                    );
                    self.camera.zoom_around_cursor(
                        1.25,
                        center,
                        self.last_viewport_logical,
                        self.last_scale_factor,
                        d.native_size,
                    );
                    self.maybe_request_higher_res_tier1();
                    cx.notify();
                }
            }
            (_, _, "-") => {
                if let Some(d) = &self.active_display {
                    let center = (
                        self.last_viewport_logical.0 * 0.5,
                        self.last_viewport_logical.1 * 0.5,
                    );
                    self.camera.zoom_around_cursor(
                        0.8,
                        center,
                        self.last_viewport_logical,
                        self.last_scale_factor,
                        d.native_size,
                    );
                    self.sync_tier2_tiles();
                    cx.notify();
                }
            }
            (_, _, "f") | (_, _, "f11") => {
                window.toggle_fullscreen();
                cx.notify();
            }
            (_, false, "r") => {
                self.camera.transform.rotate_cw();
                self.camera.pan_logical = (0.0, 0.0);
                self.crop.cancel();
                self.request_transformed_frame(true);
                cx.notify();
            }
            (_, true, "r") => {
                self.camera.transform.rotate_ccw();
                self.camera.pan_logical = (0.0, 0.0);
                self.crop.cancel();
                self.request_transformed_frame(true);
                cx.notify();
            }
            (_, _, "h") => {
                self.camera.transform.toggle_flip_h();
                self.request_transformed_frame(true);
                cx.notify();
            }
            (_, _, "v") => {
                self.camera.transform.toggle_flip_v();
                self.request_transformed_frame(true);
                cx.notify();
            }
            (_, _, "t") => self.cycle_theme(cx),
            (_, _, "b") => self.toggle_filmstrip(cx),
            (_, _, "g") => {
                self.show_pixel_grid = !self.show_pixel_grid;
                cx.notify();
            }
            (_, true, "d") => {
                self.trigger_raw_full_develop();
                cx.notify();
            }
            (_, _, "space") => {
                if let Some(d) = &self.active_display
                    && d.atlas_entry.anim_delays.len() > 1
                {
                    self.anim_playing = !self.anim_playing;
                    if self.anim_playing {
                        let delays = d.atlas_entry.anim_delays.clone();
                        self.start_animation_loop(delays, cx);
                    } else {
                        self.anim_gen += 1;
                    }
                    cx.notify();
                }
            }
            (_, _, ".") => {
                if let Some(d) = &self.active_display
                    && d.atlas_entry.anim_delays.len() > 1
                {
                    self.anim_playing = false;
                    self.anim_gen += 1;
                    self.anim_frame_index =
                        (self.anim_frame_index + 1) % d.atlas_entry.anim_delays.len();
                    cx.notify();
                }
            }
            (_, _, ",") => {
                if let Some(d) = &self.active_display
                    && d.atlas_entry.anim_delays.len() > 1
                {
                    self.anim_playing = false;
                    self.anim_gen += 1;
                    let len = d.atlas_entry.anim_delays.len();
                    self.anim_frame_index = (self.anim_frame_index + len - 1) % len;
                    cx.notify();
                }
            }
            (_, _, "delete") => self.trigger_trash(),
            _ => {}
        }
    }

    /// Window title bar: status chips, the file name, and the window controls.
    fn render_top_bar(
        &self,
        theme: LumenTheme,
        overlay: bool,
        right_reserve: f32,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let filename = self.current_file_name().unwrap_or("Lumen").to_string();
        let is_raw_preview = self.active_display.as_ref().is_some_and(|d| d.is_raw_preview);
        let anim_info = self.active_display.as_ref().and_then(|d| {
            let count = d.atlas_entry.anim_delays.len();
            (count > 1).then_some((self.anim_frame_index + 1, count, self.anim_playing))
        });

        div()
            .id("lumen-header")
            .absolute()
            .top_0()
            .left_0()
            .right(px(right_reserve))
            .h(px(TOP_BAR_HEIGHT))
            .px(px(6.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .when(overlay, |el| el.bg(theme.canvas_bg))
            .on_hover(cx.listener(|this, hovered: &bool, _, _| {
                this.hud_hovered = *hovered;
            }))
            .on_mouse_down(MouseButton::Left, |event, window, cx| {
                cx.stop_propagation();
                if event.click_count >= 2 {
                    window.zoom_window();
                } else {
                    window.start_window_move();
                }
            })
            .on_click(|event, window, cx| {
                if event.is_right_click() {
                    cx.stop_propagation();
                    window.show_window_menu(event.position());
                }
            })
            .child(
                // The two `flex_1` sides keep the file name centred.
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .when(is_raw_preview, |el| {
                        el.child(self.hud_pill_button_owned(
                            "raw-develop-btn",
                            "RAW Preview · Develop".to_string(),
                            theme,
                            cx.listener(|this, _, _, cx| {
                                this.trigger_raw_full_develop();
                                cx.notify();
                            }),
                        ))
                    })
                    .when_some(anim_info, |el, (cur, total, playing)| {
                        let is_multipage = self.active_display.as_ref().is_some_and(|d| {
                            d.atlas_entry
                                .anim_delays
                                .iter()
                                .all(|del| del.is_zero())
                        });
                        let label = if is_multipage {
                            format!("Page {cur}/{total}")
                        } else if playing {
                            format!("⏸ {cur}/{total}")
                        } else {
                            format!("▶ {cur}/{total}")
                        };
                        let speed_label = format!("{}×", self.anim_speed);
                        el.child(self.hud_pill_button_owned(
                            "anim-toggle-btn",
                            label,
                            theme,
                            cx.listener(move |this, _, _, cx| {
                                if is_multipage {
                                    if let Some(d) = &this.active_display {
                                        let len = d.atlas_entry.anim_delays.len();
                                        this.anim_frame_index = (this.anim_frame_index + 1) % len;
                                        cx.notify();
                                    }
                                    return;
                                }
                                if let Some(d) = &this.active_display
                                    && d.atlas_entry.anim_delays.len() > 1
                                {
                                    this.anim_playing = !this.anim_playing;
                                    if this.anim_playing {
                                        let delays = d.atlas_entry.anim_delays.clone();
                                        this.start_animation_loop(delays, cx);
                                    } else {
                                        this.anim_gen += 1;
                                    }
                                    cx.notify();
                                }
                            }),
                        ))
                        .when(!is_multipage, |el| {
                            el.child(self.hud_pill_button_owned(
                                "anim-speed-btn",
                                speed_label,
                                theme,
                                cx.listener(|this, _, _, cx| {
                                    this.anim_speed = match this.anim_speed {
                                        s if s < 0.4 => 0.5,
                                        s if s < 0.8 => 1.0,
                                        s if s < 1.5 => 2.0,
                                        _ => 0.25,
                                    };
                                    if this.anim_playing
                                        && let Some(d) = &this.active_display
                                    {
                                        let delays = d.atlas_entry.anim_delays.clone();
                                        this.start_animation_loop(delays, cx);
                                    }
                                    cx.notify();
                                }),
                            ))
                        })
                        .child(self.hud_pill_button(
                            "anim-save-frame-btn",
                            "Save Frame",
                            theme,
                            cx.listener(|this, _, _, _| {
                                this.trigger_export_frame();
                            }),
                        ))
                    })
                    .when(!self.current_triage().is_empty(), |el| {
                        let t = self.current_triage();
                        let mut parts = Vec::new();
                        if t.flag == CullFlag::Picked {
                            parts.push("Pick".to_string());
                        } else if t.flag == CullFlag::Rejected {
                            parts.push("Reject".to_string());
                        }
                        if t.rating > 0 {
                            parts.push(t.stars_label());
                        }
                        let badge_color = match t.flag {
                            CullFlag::Picked => gpui::rgba(0x22C55EFF),
                            CullFlag::Rejected => gpui::rgba(0xEF4444FF),
                            CullFlag::Unflagged => gpui::rgba(0xF59E0BFF),
                        };
                        el.child(
                            div()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(6.0))
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(badge_color)
                                .child(parts.join(" ")),
                        )
                    })
                    .when(self.slideshow_active, |el| {
                        let label = format!("Slideshow · {}s", self.config.slideshow_interval_secs);
                        el.child(self.hud_pill_button_owned(
                            "slideshow-pill",
                            label,
                            theme,
                            cx.listener(|this, _, window, cx| {
                                this.toggle_slideshow(window, cx);
                            }),
                        ))
                    })
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(13.0))
                    .text_color(theme.text_primary)
                    .child(filename),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_end()
                    .child(self.window_control_button(
                        "win-min",
                        icons::MINUS,
                        theme,
                        false,
                        |_, window, _| window.minimize_window(),
                    ))
                    .child(self.window_control_button(
                        "win-max",
                        icons::MAXIMIZE,
                        theme,
                        false,
                        |_, window, _| window.zoom_window(),
                    ))
                    .child(self.window_control_button(
                        "win-close",
                        icons::CLOSE,
                        theme,
                        true,
                        |_, window, _| window.remove_window(),
                    )),
            )
            .into_any_element()
    }

    fn render_compare_bar(
        &self,
        theme: LumenTheme,
        top: f32,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let Some(cmp) = &self.compare else {
            return div().into_any_element();
        };
        let name_a = cmp
            .key_a
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "A".into());
        let name_b = cmp
            .key_b
            .as_ref()
            .and_then(|k| k.path.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Loading…".into());
        let layout_label = match cmp.layout {
            CompareLayout::SideBySide => "Split",
            CompareLayout::SplitSlider => "Side by Side",
        };

        div()
            .id("lumen-compare-bar")
            .absolute()
            .top(px(top))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(px(10.0))
                    .bg(theme.surface)
                    .border_1()
                    .border_color(theme.border)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.text_primary)
                            .child(format!("A: {name_a}   |   B: {name_b}")),
                    )
                    .child(self.hud_divider(theme))
                    .child(self.hud_pill_button(
                        "cmp-layout-btn",
                        layout_label,
                        theme,
                        cx.listener(|this, _, _, cx| {
                            if let Some(c) = this.compare.as_mut() {
                                c.layout = match c.layout {
                                    CompareLayout::SideBySide => CompareLayout::SplitSlider,
                                    CompareLayout::SplitSlider => CompareLayout::SideBySide,
                                };
                                cx.notify();
                            }
                        }),
                    ))
                    .child(self.hud_pill_button(
                        "cmp-swap-btn",
                        "Swap",
                        theme,
                        cx.listener(|this, _, _, cx| this.swap_compare_images(cx)),
                    ))
                    .child(self.hud_pill_button(
                        "cmp-exit-btn",
                        "Exit",
                        theme,
                        cx.listener(|this, _, _, cx| {
                            this.compare = None;
                            this.atlas.pin_compare(None);
                            cx.notify();
                        }),
                    )),
            )
            .into_any_element()
    }

    fn render_crop_toolbar(
        &self,
        theme: LumenTheme,
        bottom: f32,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let bounds = self
            .active_display
            .as_ref()
            .map(|d| self.camera.effective_image_size(d.native_size))
            .unwrap_or((1, 1));
        let fmt_label = match self.crop.format {
            ExportFormat::Png => "PNG",
            ExportFormat::Jpeg => "JPEG",
            ExportFormat::WebP => "WebP",
        };
        let q_label = format!("Q{}", self.crop.quality);
        let dims_label = format!("{} × {} px", self.crop.rect.width, self.crop.rect.height);
        let show_quality = matches!(self.crop.format, ExportFormat::Jpeg | ExportFormat::WebP);

        div()
            .id("lumen-crop-toolbar")
            .absolute()
            .bottom(px(bottom))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(10.0))
                    .bg(theme.surface_solid)
                    .border_1()
                    .border_color(theme.border)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .children(CropAspect::ALL.into_iter().map(|aspect| {
                        let active = self.crop.aspect == aspect;
                        div()
                            .id(("crop-aspect", aspect as usize))
                            .px(px(7.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .text_xs()
                            .bg(if active {
                                theme.accent
                            } else {
                                theme.surface_solid
                            })
                            .text_color(if active {
                                theme.accent_text
                            } else {
                                theme.text_primary
                            })
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.crop.set_aspect(aspect, bounds);
                                cx.notify();
                            }))
                            .child(aspect.label())
                    }))
                    .child(self.hud_divider(theme))
                    .child(self.hud_pill_button(
                        "crop-fmt-btn",
                        fmt_label,
                        theme,
                        cx.listener(|this, _, _, cx| {
                            this.crop.format = match this.crop.format {
                                ExportFormat::Png => ExportFormat::Jpeg,
                                ExportFormat::Jpeg => ExportFormat::WebP,
                                ExportFormat::WebP => ExportFormat::Png,
                            };
                            cx.notify();
                        }),
                    ))
                    .when(show_quality, |el| {
                        el.child(self.hud_pill_button_owned(
                            "crop-q-btn",
                            q_label,
                            theme,
                            cx.listener(|this, _, _, cx| {
                                this.crop.cycle_quality();
                                cx.notify();
                            }),
                        ))
                    })
                    .child(self.hud_pill_button(
                        "crop-privacy-btn",
                        if self.strip_metadata {
                            "Strip EXIF •"
                        } else {
                            "Keep EXIF"
                        },
                        theme,
                        cx.listener(|this, _, _, cx| {
                            this.strip_metadata = !this.strip_metadata;
                            cx.notify();
                        }),
                    ))
                    .child(
                        div()
                            .px(px(6.0))
                            .text_xs()
                            .text_color(theme.text_muted)
                            .child(dims_label),
                    )
                    .child(
                        div()
                            .id("crop-export-btn")
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .bg(theme.accent)
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.accent_text)
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, _, _| this.trigger_export_crop()))
                            .child("Export Copy"),
                    )
                    .child(self.hud_pill_button(
                        "crop-cancel-btn",
                        "Cancel",
                        theme,
                        cx.listener(|this, _, _, cx| {
                            this.crop.cancel();
                            cx.notify();
                        }),
                    )),
            )
            .into_any_element()
    }

    fn render_inspector_panel(
        &self,
        theme: LumenTheme,
        rounding: Pixels,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let matching = self
            .inspector_data
            .as_ref()
            .filter(|(k, _, _)| self.active_key.as_ref() == Some(k));
        let hist_opt = matching.map(|(_, _, h)| h.clone());
        let log_scale = self.inspector_log_scale;

        let format_label = self
            .active_display
            .as_ref()
            .map(|d| d.format.display_name())
            .unwrap_or("—");
        let color_label = self
            .active_display
            .as_ref()
            .and_then(|d| d.color_space.badge_label())
            .unwrap_or_else(|| "sRGB".into());

        let mut rows: Vec<(&'static str, String)> = Vec::new();
        rows.push(("Format", format_label.to_string()));
        rows.push(("Color space", color_label));
        if let Some(d) = &self.active_display {
            let (ew, eh) = self.camera.effective_image_size(d.native_size);
            let mp = (ew as f64 * eh as f64) / 1_000_000.0;
            rows.push(("Dimensions", format!("{ew} × {eh} ({mp:.1} MP)")));
        }
        if let Some((_, exif, _)) = matching {
            if exif.file_size_bytes > 0 {
                rows.push(("Size", format_file_size(exif.file_size_bytes)));
            }
            if let Some(v) = &exif.camera_make {
                rows.push(("Make", v.clone()));
            }
            if let Some(v) = &exif.camera_model {
                rows.push(("Camera", v.clone()));
            }
            if let Some(v) = &exif.lens_model {
                rows.push(("Lens", v.clone()));
            }
            if let Some(v) = &exif.focal_length {
                rows.push(("Focal", v.clone()));
            }
            if let Some(v) = &exif.aperture {
                rows.push(("Aperture", v.clone()));
            }
            if let Some(v) = &exif.shutter_speed {
                rows.push(("Shutter", v.clone()));
            }
            if let Some(v) = &exif.iso {
                rows.push(("ISO", v.clone()));
            }
            if let Some(v) = &exif.date_taken {
                rows.push(("Date", v.clone()));
            }
            if let Some(v) = &exif.exposure_bias {
                rows.push(("Exposure", v.clone()));
            }
            if let Some(v) = &exif.metering_mode {
                rows.push(("Metering", v.clone()));
            }
            if let Some(v) = &exif.flash {
                rows.push(("Flash", v.clone()));
            }
            if let Some(v) = &exif.white_balance {
                rows.push(("WB", v.clone()));
            }
            if let Some(v) = &exif.software {
                rows.push(("Software", v.clone()));
            }
            if let Some(v) = &exif.copyright {
                rows.push(("Copyright", v.clone()));
            }
            rows.push(("Orientation", format!("{:?}", exif.orientation)));
        }

        let gps_coords = matching.and_then(|(_, exif, _)| exif.gps_lat_lon);
        let all_tags: Vec<(String, String)> = matching
            .map(|(_, exif, _)| exif.all_tags.clone())
            .unwrap_or_default();
        let show_all_tags = self.inspector_show_all_tags;

        let active_path = self.active_key.as_ref().map(|k| k.path.clone());

        div()
            .id("lumen-inspector")
            .absolute()
            .top_0()
            .right_0()
            .bottom_0()
            .w(px(INSPECTOR_WIDTH_PX))
            .bg(theme.surface_solid)
            .rounded_tr(rounding)
            .rounded_br(rounding)
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(16.0))
            .overflow_hidden()
            .on_hover(cx.listener(|this, hovered: &bool, _, _| {
                this.hud_hovered = *hovered;
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme.text_primary)
                            .child("Info"),
                    )
                    .child(self.hud_pill_button(
                        "insp-scale-btn",
                        if log_scale { "Log" } else { "Linear" },
                        theme,
                        cx.listener(|this, _, _, cx| {
                            this.inspector_log_scale = !this.inspector_log_scale;
                            cx.notify();
                        }),
                    )),
            )
            .child(
                div()
                    .h(px(64.0))
                    .flex_none()
                    .overflow_hidden()
                    .child(
                        canvas(
                            |bounds, _w, _cx| bounds,
                            move |bounds, _, window, _cx| {
                                if let Some(ref hist) = hist_opt {
                                    paint_histogram(window, bounds, hist, log_scale, &theme);
                                }
                            },
                        )
                        .size_full(),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .children(rows.into_iter().map(|(label, val)| {
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .text_size(px(13.0))
                            .child(div().text_color(theme.text_muted).child(label))
                            .child(div().text_color(theme.text_primary).child(val))
                    })),
            )
            .when_some(gps_coords, |el, (lat, lon)| {
                let lat_dir = if lat >= 0.0 { 'N' } else { 'S' };
                let lon_dir = if lon >= 0.0 { 'E' } else { 'W' };
                let label = format!("{:.4}° {lat_dir}, {:.4}° {lon_dir}", lat.abs(), lon.abs());
                let osm_url = format!(
                    "https://www.openstreetmap.org/?mlat={lat:.6}&mlon={lon:.6}#map=15/{lat:.6}/{lon:.6}"
                );
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.text_muted)
                                .child(label),
                        )
                        .child(self.hud_pill_button(
                            "insp-open-map",
                            "Open Map",
                            theme,
                            cx.listener(move |this, _, _, _| {
                                let _ = this.cmd_tx.send(UiCommand::OpenExternalUrl(osm_url.clone()));
                            }),
                        )),
                )
            })
            .when(!all_tags.is_empty(), |el| {
                let count = all_tags.len();
                let header = if show_all_tags {
                    format!("Hide Raw Tags ({count})")
                } else {
                    format!("All Tags ({count})")
                };
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(self.hud_pill_button_owned(
                            "insp-toggle-tags",
                            header,
                            theme,
                            cx.listener(|this, _, _, cx| {
                                this.inspector_show_all_tags = !this.inspector_show_all_tags;
                                cx.notify();
                            }),
                        ))
                        .when(show_all_tags, |el| {
                            el.child(
                                div()
                                    .max_h(px(180.0))
                                    .overflow_hidden()
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.0))
                                    .children(all_tags.into_iter().take(24).map(|(k, v)| {
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.text_muted)
                                                    .child(k),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.text_primary)
                                                    .child(v),
                                            )
                                    })),
                            )
                        }),
                )
            })
            .when_some(active_path, |el, path| {
                let p_copy = path.clone();
                let p_reveal = path;
                el.child(
                    div()
                        .mt_auto()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(self.hud_pill_button(
                            "insp-copy-path",
                            "Copy path",
                            theme,
                            cx.listener(move |this, _, window, cx| {
                                this.copy_text_native(
                                    p_copy.display().to_string(),
                                    "Copied path to clipboard",
                                    window,
                                    cx,
                                );
                            }),
                        ))
                        .child(self.hud_pill_button(
                            "insp-reveal-btn",
                            "Show in Files",
                            theme,
                            cx.listener(move |this, _, _, _| {
                                let _ = this.cmd_tx.send(UiCommand::RevealInFileManager {
                                    path: p_reveal.clone(),
                                });
                            }),
                        )),
                )
            })
            .into_any_element()
    }

    fn render_color_loupe_card(
        &self,
        patch: PixelSamplePatch,
        theme: LumenTheme,
    ) -> gpui::AnyElement {
        let card_w = 180.0_f32;
        let card_h = 212.0_f32;
        let (vp_w, vp_h) = self.last_viewport_logical;
        let (cx_pos, cy_pos) = self.picker_cursor_local;

        let mut left = cx_pos + 22.0;
        let mut top = cy_pos + 22.0;
        if left + card_w > vp_w - 8.0 {
            left = (cx_pos - card_w - 22.0).max(8.0);
        }
        if top + card_h > vp_h - 8.0 {
            top = (cy_pos - card_h - 22.0).max(8.0);
        }

        let hex = patch.hex_rgb();
        let rgb = patch.css_rgb();
        let hsl = patch.css_hsl();
        let coord_txt = format!("({}, {})", patch.center_x, patch.center_y);
        let [cr, cg, cb, ca] = patch.center_rgba;
        let swatch = gpui::rgba(
            ((cr as u32) << 24) | ((cg as u32) << 16) | ((cb as u32) << 8) | (ca as u32),
        );

        div()
            .id("lumen-color-loupe")
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(card_w))
            .p(px(8.0))
            .rounded(px(10.0))
            .bg(theme.surface_solid)
            .border_1()
            .border_color(theme.border)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .w_full()
                    .h(px(132.0))
                    .rounded(px(6.0))
                    .overflow_hidden()
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        canvas(
                            |bounds, _w, _cx| bounds,
                            move |bounds, _, window, _cx| {
                                paint_loupe_grid(window, bounds, &patch, &theme);
                            },
                        )
                        .size_full(),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .w(px(22.0))
                            .h(px(22.0))
                            .rounded(px(5.0))
                            .bg(swatch)
                            .border_1()
                            .border_color(theme.border),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.text_primary)
                                    .child(hex),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.text_muted)
                                    .child(coord_txt),
                            ),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.text_muted)
                    .child(format!("{rgb}  ·  {hsl}")),
            )
            .into_any_element()
    }

    fn pixel_grid_available(&self) -> bool {
        self.compare.is_none()
            && self.active_display.as_ref().is_some_and(|d| {
                !d.is_vector
                    && self.camera.resolved_zoom(
                        self.last_viewport_logical,
                        self.last_scale_factor,
                        d.native_size,
                    ) >= PIXEL_GRID_MIN_ZOOM
            })
    }

    fn zoom_from_center(&mut self, factor: f32, cx: &mut Context<Self>) {
        let Some(native_size) = self.active_display.as_ref().map(|d| d.native_size) else {
            return;
        };
        let center = (
            self.last_viewport_logical.0 * 0.5,
            self.last_viewport_logical.1 * 0.5,
        );
        self.camera.zoom_around_cursor(
            factor,
            center,
            self.last_viewport_logical,
            self.last_scale_factor,
            native_size,
        );
        if factor < 1.0 {
            self.sync_tier2_tiles();
        } else {
            self.maybe_request_higher_res_tier1();
        }
        cx.notify();
    }

    fn toggle_fit_100_from_center(&mut self, cx: &mut Context<Self>) {
        let Some(native_size) = self.active_display.as_ref().map(|d| d.native_size) else {
            return;
        };
        let center = (
            self.last_viewport_logical.0 * 0.5,
            self.last_viewport_logical.1 * 0.5,
        );
        self.camera.toggle_fit_100(
            center,
            self.last_viewport_logical,
            self.last_scale_factor,
            native_size,
        );
        self.maybe_request_higher_res_tier1();
        cx.notify();
    }

    /// One labelled tool in the bottom bar. Its label turns accent while the tool is on.
    fn bar_tool_button(
        &self,
        id: &'static str,
        label: &'static str,
        active: bool,
        theme: LumenTheme,
        on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> impl IntoElement {
        let color = if active { theme.accent } else { theme.text_muted };
        let hover_color = if active { theme.accent } else { theme.text_primary };
        div()
            .id(id)
            .h(px(28.0))
            .px(px(10.0))
            .flex()
            .items_center()
            .rounded(px(5.0))
            .text_size(px(13.0))
            .text_color(color)
            // A dark desktop accent reads dimmer than the muted labels, so fill it too.
            .when(active, |el| el.bg(theme.surface_hover))
            .cursor_pointer()
            .hover(move |s| s.bg(theme.surface_hover).text_color(hover_color))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(on_click)
            .child(label)
    }

    /// Bottom bar: position in the folder, the four main tools, zoom and `⋯`.
    fn render_bottom_bar(
        &self,
        theme: LumenTheme,
        overlay: bool,
        bottom: f32,
        right_reserve: f32,
        width: f32,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let can_prev = self.active_index.is_some_and(|i| i > 0);
        let can_next = self
            .active_index
            .is_some_and(|i| i + 1 < self.entries.len());
        let wide = width >= BAR_WIDE_WIDTH;
        let has_image = self.active_display.is_some();
        let counter = self
            .active_index
            .filter(|_| wide && !self.entries.is_empty())
            .map(|i| format!("{} / {}", i + 1, self.entries.len()));
        let zoom_label = self.active_display.as_ref().map(|d| {
            let pct = self.camera.zoom_percent(
                self.last_viewport_logical,
                self.last_scale_factor,
                d.native_size,
            );
            format!("{pct}%")
        });

        let position = div()
            .flex_1()
            .flex()
            .items_center()
            .gap(px(4.0))
            .child(self.hud_icon_btn(
                "nav-prev",
                icons::PREV,
                can_prev,
                theme,
                cx.listener(|this, _, window, cx| this.navigate_delta(-1, window, cx)),
            ))
            .when_some(counter, |el, counter| {
                el.child(
                    div()
                        .text_size(px(13.0))
                        .text_color(theme.text_muted)
                        .child(counter),
                )
            })
            .child(self.hud_icon_btn(
                "nav-next",
                icons::NEXT,
                can_next,
                theme,
                cx.listener(|this, _, window, cx| this.navigate_delta(1, window, cx)),
            ));

        let tools = (width >= BAR_TOOLS_WIDTH).then(|| {
            div()
                .flex()
                .items_center()
                .gap(px(2.0))
                .child(self.bar_tool_button(
                    "crop-toggle",
                    "Crop",
                    self.crop.active,
                    theme,
                    cx.listener(|this, _, _, cx| this.toggle_crop_mode(cx)),
                ))
                .child(self.bar_tool_button(
                    "annotate-toggle",
                    "Markup",
                    self.annotate.active,
                    theme,
                    cx.listener(|this, _, _, cx| this.toggle_annotate(cx)),
                ))
                .child(self.bar_tool_button(
                    "compare-toggle",
                    "Compare",
                    self.compare.is_some(),
                    theme,
                    cx.listener(|this, _, _, cx| this.toggle_compare_mode(cx)),
                ))
                .child(self.bar_tool_button(
                    "info-toggle",
                    "Info",
                    self.inspector_visible,
                    theme,
                    cx.listener(|this, _, _, cx| this.toggle_inspector(cx)),
                ))
        });

        let zoom = div()
            .flex_1()
            .flex()
            .items_center()
            .justify_end()
            .gap(px(2.0))
            .when(wide, |el| {
                el.child(self.hud_icon_btn(
                    "zoom-out",
                    icons::MINUS,
                    has_image,
                    theme,
                    cx.listener(|this, _, _, cx| this.zoom_from_center(0.8, cx)),
                ))
            })
            .when_some(zoom_label, |el, label| {
                el.child(
                    div()
                        .id("zoom-toggle")
                        .h(px(28.0))
                        .min_w(px(48.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(5.0))
                        .text_size(px(13.0))
                        .text_color(theme.text_primary)
                        .cursor_pointer()
                        .hover(move |s| s.bg(theme.surface_hover))
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_fit_100_from_center(cx)))
                        .child(label),
                )
            })
            .when(wide, |el| {
                el.child(self.hud_icon_btn(
                    "zoom-in",
                    icons::PLUS,
                    has_image,
                    theme,
                    cx.listener(|this, _, _, cx| this.zoom_from_center(1.25, cx)),
                ))
                .child(self.hud_divider(theme))
            })
            .child(self.hud_icon_btn(
                "more-btn",
                icons::MORE,
                true,
                theme,
                cx.listener(|this, _, _, cx| {
                    this.more_menu_open = true;
                    cx.notify();
                }),
            ));

        div()
            .id("lumen-bottom-bar")
            .absolute()
            .bottom(px(bottom))
            .left_0()
            .right(px(right_reserve))
            .h(px(BOTTOM_BAR_HEIGHT))
            .px(px(8.0))
            .flex()
            .items_center()
            .when(overlay, |el| el.bg(theme.canvas_bg))
            .on_hover(cx.listener(|this, hovered: &bool, _, _| {
                this.hud_hovered = *hovered;
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(position)
            .when_some(tools, |el, tools| el.child(tools))
            .child(zoom)
            .into_any_element()
    }

    /// The `⋯` popover holding everything that is not in the bars.
    fn render_more_menu(
        &self,
        theme: LumenTheme,
        right: f32,
        bottom: f32,
        max_height: f32,
        bar_shows_tools: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let hidden_tools: &[MenuItem] = if bar_shows_tools { &[] } else { MORE_MENU_TOOLS };
        let has_image = self.active_display.is_some();
        let pixel_grid_available = self.pixel_grid_available();

        let rows = hidden_tools
            .iter()
            .chain(MORE_MENU)
            .enumerate()
            .map(|(i, &item)| {
                let (label, shortcut, command) = match item {
                    MenuItem::Separator => {
                        return div()
                            .flex_none()
                            .h(px(1.0))
                            .mx(px(4.0))
                            .my(px(5.0))
                            .bg(theme.border)
                            .into_any_element();
                    }
                    MenuItem::AllCommands => ("All commands…", "Ctrl+Shift+P", None),
                    MenuItem::Command(label, shortcut, command) => (label, shortcut, Some(command)),
                };
                let enabled = match command {
                    Some(PaletteCommand::TogglePixelGrid) => pixel_grid_available,
                    Some(PaletteCommand::MoveToTrash) => self.active_key.is_some(),
                    Some(
                        PaletteCommand::ToggleCrop
                        | PaletteCommand::ToggleAnnotate
                        | PaletteCommand::TogglePicker
                        | PaletteCommand::RotateCw
                        | PaletteCommand::RotateCcw
                        | PaletteCommand::FlipH
                        | PaletteCommand::CopyImage
                        | PaletteCommand::Print,
                    ) => has_image,
                    _ => true,
                };
                let on = match command {
                    Some(PaletteCommand::ToggleCrop) => self.crop.active,
                    Some(PaletteCommand::ToggleAnnotate) => self.annotate.active,
                    Some(PaletteCommand::ToggleCompare) => self.compare.is_some(),
                    Some(PaletteCommand::ToggleInspector) => self.inspector_visible,
                    Some(PaletteCommand::TogglePicker) => self.picker_active,
                    Some(PaletteCommand::ToggleFilmstrip) => self.filmstrip.visible,
                    Some(PaletteCommand::TogglePixelGrid) => {
                        pixel_grid_available && self.show_pixel_grid
                    }
                    _ => false,
                };
                let color = if !enabled {
                    theme.text_muted
                } else if command == Some(PaletteCommand::MoveToTrash) {
                    theme.danger
                } else if on {
                    theme.accent
                } else {
                    theme.text_primary
                };

                div()
                    .id(("more-menu-item", i))
                    .flex_none()
                    .h(px(28.0))
                    .px(px(9.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .rounded(px(5.0))
                    .text_size(px(13.0))
                    .text_color(color)
                    .when(!enabled, |el| el.opacity(0.5))
                    .when(enabled, |el| {
                        el.cursor_pointer()
                            .hover(move |s| s.bg(theme.surface_hover))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.more_menu_open = false;
                                match command {
                                    Some(command) => {
                                        this.execute_palette_command(command, window, cx)
                                    }
                                    None => this.open_command_palette(cx),
                                }
                                cx.notify();
                            }))
                    })
                    .child(label)
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme.text_muted)
                            .child(shortcut),
                    )
                    .into_any_element()
            })
            .collect::<Vec<_>>();

        // The backdrop closes the menu on an outside click without touching the photo.
        div()
            .id("lumen-more-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.more_menu_open = false;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .id("lumen-more-menu")
                    .absolute()
                    .right(px(right))
                    .bottom(px(bottom))
                    .w(px(236.0))
                    .max_h(px(max_height.max(1.0)))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .p(px(5.0))
                    .rounded(px(9.0))
                    .bg(theme.surface_solid)
                    .border_1()
                    .border_color(theme.border)
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .children(rows),
            )
            .into_any_element()
    }

    fn handle_modal_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control;
        let alt = event.keystroke.modifiers.alt;

        if key == "escape" {
            self.modal = None;
            cx.notify();
            return;
        }
        if ctrl && key == "w" {
            window.remove_window();
            return;
        }

        let Some(current) = self.modal.clone() else {
            return;
        };

        match current {
            ModalKind::ShortcutsHelp => {
                if matches!(key, "enter" | "f1" | "?") {
                    self.modal = None;
                    cx.notify();
                }
            }
            ModalKind::CommandPalette {
                mut query,
                mut selected,
            } => {
                let matches = filter_commands(&query);
                match key {
                    "up" if !matches.is_empty() => {
                        selected = if selected == 0 {
                            matches.len() - 1
                        } else {
                            selected - 1
                        };
                        self.modal = Some(ModalKind::CommandPalette { query, selected });
                        cx.notify();
                    }
                    "down" if !matches.is_empty() => {
                        selected = (selected + 1) % matches.len();
                        self.modal = Some(ModalKind::CommandPalette { query, selected });
                        cx.notify();
                    }
                    "enter" => {
                        if let Some(&cmd_idx) = matches.get(selected.min(matches.len().saturating_sub(1))) {
                            let cmd = PALETTE_COMMANDS[cmd_idx].id;
                            self.execute_palette_command(cmd, window, cx);
                        } else {
                            self.modal = None;
                            cx.notify();
                        }
                    }
                    "backspace" => {
                        query.pop();
                        self.modal = Some(ModalKind::CommandPalette { query, selected: 0 });
                        cx.notify();
                    }
                    _ if !ctrl && !alt => {
                        if let Some(ch) = event.keystroke.key_char.as_deref()
                            && !ch.is_empty()
                            && ch.chars().all(|c| !c.is_control())
                        {
                            query.push_str(ch);
                            self.modal = Some(ModalKind::CommandPalette { query, selected: 0 });
                            cx.notify();
                        } else if key.len() == 1 {
                            query.push_str(key);
                            self.modal = Some(ModalKind::CommandPalette { query, selected: 0 });
                            cx.notify();
                        }
                    }
                    _ => {}
                }
            }
            ModalKind::QuickJump {
                mut query,
                mut selected,
            } => {
                let matches = filter_entries(&self.entries, &query);
                match key {
                    "up" if !matches.is_empty() => {
                        selected = if selected == 0 {
                            matches.len() - 1
                        } else {
                            selected - 1
                        };
                        self.modal = Some(ModalKind::QuickJump { query, selected });
                        cx.notify();
                    }
                    "down" if !matches.is_empty() => {
                        selected = (selected + 1) % matches.len();
                        self.modal = Some(ModalKind::QuickJump { query, selected });
                        cx.notify();
                    }
                    "enter" => {
                        if let Some(&entry_idx) = matches.get(selected.min(matches.len().saturating_sub(1))) {
                            self.modal = None;
                            self.grid.visible = false;
                            self.navigate_to(entry_idx, window, cx);
                        } else {
                            self.modal = None;
                            cx.notify();
                        }
                    }
                    "backspace" => {
                        query.pop();
                        self.modal = Some(ModalKind::QuickJump { query, selected: 0 });
                        cx.notify();
                    }
                    _ if !ctrl && !alt => {
                        if let Some(ch) = event.keystroke.key_char.as_deref()
                            && !ch.is_empty()
                            && ch.chars().all(|c| !c.is_control())
                        {
                            query.push_str(ch);
                            self.modal = Some(ModalKind::QuickJump { query, selected: 0 });
                            cx.notify();
                        } else if key.len() == 1 {
                            query.push_str(key);
                            self.modal = Some(ModalKind::QuickJump { query, selected: 0 });
                            cx.notify();
                        }
                    }
                    _ => {}
                }
            }
            ModalKind::OpenWith {
                path,
                apps,
                mut selected,
                loading,
            } => {
                if loading || apps.is_empty() {
                    return;
                }
                match key {
                    "up" => {
                        selected = if selected == 0 {
                            apps.len() - 1
                        } else {
                            selected - 1
                        };
                        self.modal = Some(ModalKind::OpenWith {
                            path,
                            apps,
                            selected,
                            loading,
                        });
                        cx.notify();
                    }
                    "down" => {
                        selected = (selected + 1) % apps.len();
                        self.modal = Some(ModalKind::OpenWith {
                            path,
                            apps,
                            selected,
                            loading,
                        });
                        cx.notify();
                    }
                    "enter" => {
                        if let Some(app) = apps.get(selected.min(apps.len() - 1)) {
                            let _ = self.cmd_tx.send(UiCommand::LaunchOpenWithApp {
                                name: app.name.clone(),
                                exec: app.exec.clone(),
                                path,
                            });
                        }
                        self.modal = None;
                        cx.notify();
                    }
                    _ => {}
                }
            }
        }
    }

    fn render_annotate_toolbar(
        &self,
        theme: LumenTheme,
        top: f32,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let active_tool = self.annotate.tool;
        let select_mode = self.annotate.select_mode;
        let has_selection = self.annotate.selected.is_some();
        let active_color = self.annotate.color;
        let stroke_label = self.annotate.stroke_label();

        div()
            .id("lumen-annotate-toolbar")
            .absolute()
            .top(px(top))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(10.0))
                    .bg(theme.surface_solid)
                    .border_1()
                    .border_color(theme.border)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .id("ann-tool-move")
                            .px(px(7.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .text_xs()
                            .cursor_pointer()
                            .bg(if select_mode {
                                theme.accent
                            } else {
                                theme.surface_solid
                            })
                            .text_color(if select_mode {
                                theme.accent_text
                            } else {
                                theme.text_primary
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.annotate.finish_text_edit();
                                this.annotate.select_mode = true;
                                cx.notify();
                            }))
                            .child("Move"),
                    )
                    .children(AnnotationTool::ALL.into_iter().map(|tool| {
                        let sel = !select_mode && tool == active_tool;
                        div()
                            .id(("ann-tool", tool as usize))
                            .px(px(7.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .text_xs()
                            .cursor_pointer()
                            .bg(if sel {
                                theme.accent
                            } else {
                                theme.surface_solid
                            })
                            .text_color(if sel {
                                theme.accent_text
                            } else {
                                theme.text_primary
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.annotate.finish_text_edit();
                                this.annotate.select_mode = false;
                                this.annotate.tool = tool;
                                cx.notify();
                            }))
                            .child(tool.label())
                    }))
                    .child(self.hud_divider(theme))
                    .children(AnnotationColor::ALL.into_iter().map(|col| {
                        let sel = col == active_color;
                        div()
                            .id(("ann-color", col as usize))
                            .w(px(16.0))
                            .h(px(16.0))
                            .rounded(px(8.0))
                            .cursor_pointer()
                            .bg(gpui::rgba(col.hex_u32()))
                            .border(if sel { px(2.0) } else { px(1.0) })
                            .border_color(if sel {
                                theme.text_primary
                            } else {
                                theme.border
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.annotate.apply_color(col);
                                cx.notify();
                            }))
                    }))
                    .child(self.hud_pill_button_owned(
                        "ann-stroke-btn",
                        stroke_label.to_string(),
                        theme,
                        cx.listener(|this, _, _, cx| {
                            this.annotate.cycle_stroke();
                            cx.notify();
                        }),
                    ))
                    .when(has_selection, |el| {
                        el.child(self.hud_pill_button(
                            "ann-delete-btn",
                            "Del",
                            theme,
                            cx.listener(|this, _, _, cx| {
                                this.annotate.delete_selected();
                                cx.notify();
                            }),
                        ))
                    })
                    .child(self.hud_divider(theme))
                    .child(self.hud_pill_button(
                        "ann-undo-btn",
                        "Undo",
                        theme,
                        cx.listener(|this, _, _, cx| {
                            this.annotate.undo();
                            cx.notify();
                        }),
                    ))
                    .child(self.hud_pill_button(
                        "ann-redo-btn",
                        "Redo",
                        theme,
                        cx.listener(|this, _, _, cx| {
                            this.annotate.redo();
                            cx.notify();
                        }),
                    ))
                    .child(self.hud_pill_button(
                        "ann-clear-btn",
                        "Clear",
                        theme,
                        cx.listener(|this, _, _, cx| {
                            this.annotate.clear();
                            cx.notify();
                        }),
                    ))
                    .child(self.hud_pill_button(
                        "ann-copy-btn",
                        "Copy PNG",
                        theme,
                        cx.listener(|this, _, _, _| {
                            if let Some(key) = this.active_key.clone() {
                                let _ = this.cmd_tx.send(UiCommand::CopyImageToClipboard {
                                    key,
                                    transform: this.camera.transform,
                                    annotations: this.annotate.items.clone(),
                                });
                            }
                        }),
                    ))
                    .child(self.hud_pill_button(
                        "ann-save-btn",
                        "Save As",
                        theme,
                        cx.listener(|this, _, _, _| this.trigger_save_as()),
                    ))
                    .child(self.hud_pill_button(
                        "ann-done-btn",
                        "Done",
                        theme,
                        cx.listener(|this, _, _, cx| this.toggle_annotate(cx)),
                    )),
            )
            .into_any_element()
    }

    fn render_grid_overview(
        &mut self,
        theme: LumenTheme,
        width: f32,
        height: f32,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let total = self.entries.len();
        let cols = self.grid.columns(width);
        let cell_w = self.grid.cell_width(width);
        let scroll_off = self.grid.scroll_offset_px;
        let filtered_indices: Vec<usize> = (0..total)
            .filter(|&i| {
                let st = self
                    .entries
                    .get(i)
                    .and_then(|e| self.triage.get(&e.path).copied())
                    .unwrap_or_default();
                self.grid_filter.matches(st)
            })
            .collect();
        let shown_total = filtered_indices.len();
        let range = self.grid.visible_range(shown_total, width, height);
        let selected_idx = self.grid.selected_index;
        let active_idx = self.active_index;
        let sort_label = self.config.sort_order.label();

        let mut cards = Vec::with_capacity(range.len());
        for (pos, &idx) in filtered_indices
            .iter()
            .enumerate()
            .skip(range.start)
            .take(range.len())
        {
            let Some(entry) = self.entries.get(idx) else {
                continue;
            };
            let key = entry.image_key();
            let thumb = self
                .atlas
                .get_thumbnail(&key)
                .map(|t| (t.image.clone(), t.width, t.height));
            let row = pos / cols;
            let col = pos % cols;
            let left_px = GridViewState::PAD_X + col as f32 * (cell_w + GridViewState::CELL_GAP);
            let top_px =
                GridViewState::PAD_Y + row as f32 * GridViewState::ROW_STRIDE - scroll_off;
            let st = self.triage.get(&entry.path).copied().unwrap_or_default();
            cards.push((
                idx,
                entry.file_name.clone(),
                left_px,
                top_px,
                thumb,
                idx == selected_idx,
                active_idx == Some(idx),
                st,
            ));
        }

        div()
            .id("lumen-grid-overlay")
            .absolute()
            .inset_0()
            .flex()
            .flex_col()
            .bg(theme.canvas_bg)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .h(px(GridViewState::HEADER_HEIGHT))
                    .px(px(16.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .bg(theme.surface_solid)
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.text_primary)
                                    .child("Grid Overview"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.text_muted)
                                    .child(format!("{total} items")),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(self.hud_pill_button_owned(
                                "grid-filter-btn",
                                format!("Filter: {}", self.grid_filter.label()),
                                theme,
                                cx.listener(|this, _, _, cx| {
                                    this.grid_filter = this.grid_filter.next();
                                    cx.notify();
                                }),
                            ))
                            .child(self.hud_pill_button(
                                "grid-trash-rej-btn",
                                "Trash Rejected",
                                theme,
                                cx.listener(|this, _, window, cx| {
                                    this.trash_rejected_batch(window, cx);
                                }),
                            ))
                            .child(self.hud_pill_button(
                                "grid-copy-pick-btn",
                                "Copy Picked",
                                theme,
                                cx.listener(|this, _, window, cx| {
                                    this.copy_picked_batch(window, cx);
                                }),
                            ))
                            .child(self.hud_pill_button_owned(
                                "grid-sort-btn",
                                format!("Sort: {sort_label}"),
                                theme,
                                cx.listener(|this, _, _, cx| this.cycle_sort_order(cx)),
                            ))
                            .child(self.hud_pill_button(
                                "grid-jump-btn",
                                "Jump (Ctrl+K)",
                                theme,
                                cx.listener(|this, _, _, cx| this.open_quick_jump(cx)),
                            ))
                            .child(self.hud_pill_button(
                                "grid-open-btn",
                                "Open (Ctrl+O)",
                                theme,
                                cx.listener(|this, _, _, _| this.trigger_open_file_dialog()),
                            ))
                            .child(self.hud_pill_button(
                                "grid-close-btn",
                                "Close (Esc)",
                                theme,
                                cx.listener(|this, _, _, cx| {
                                    this.grid.visible = false;
                                    cx.notify();
                                }),
                            )),
                    ),
            )
            .child(
                div()
                    .id("lumen-grid-body")
                    .relative()
                    .flex_1()
                    .w_full()
                    .overflow_hidden()
                    .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                        cx.stop_propagation();
                        let dy = match event.delta {
                            ScrollDelta::Lines(p) => -p.y * 64.0,
                            ScrollDelta::Pixels(p) => -p.y.as_f32(),
                        };
                        this.grid.scroll_by(
                            dy,
                            this.entries.len(),
                            this.last_window_content_logical.0,
                            this.last_window_content_logical.1,
                        );
                        this.request_grid_thumbnails();
                        cx.notify();
                    }))
                    .when(total == 0, |el| {
                        el.child(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_sm()
                                .text_color(theme.text_muted)
                                .child("No images loaded. Press Ctrl+O to open files."),
                        )
                    })
                    .children(cards.into_iter().map(
                        move |(idx, name, left_px, top_px, thumb, is_selected, is_active, st)| {
                            let border_color = if is_selected {
                                theme.accent
                            } else if st.flag == CullFlag::Picked {
                                gpui::rgba(0x22C55EFF)
                            } else if st.flag == CullFlag::Rejected {
                                gpui::rgba(0xEF4444FF)
                            } else if is_active {
                                theme.text_muted
                            } else {
                                theme.border
                            };
                            let border_w = if is_selected { px(2.0) } else { px(1.0) };
                            div()
                                .id(("grid-cell", idx))
                                .absolute()
                                .left(px(left_px))
                                .top(px(top_px))
                                .w(px(cell_w))
                                .h(px(GridViewState::CELL_H))
                                .rounded(px(8.0))
                                .overflow_hidden()
                                .bg(theme.surface_solid)
                                .border(border_w)
                                .border_color(border_color)
                                .cursor_pointer()
                                .flex()
                                .flex_col()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.grid.visible = false;
                                    this.navigate_to(idx, window, cx);
                                }))
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(GridViewState::THUMB_H))
                                        .bg(theme.canvas_bg)
                                        .overflow_hidden()
                                        .when_some(thumb, |el, (img, tw, th)| {
                                            el.child(
                                                canvas(
                                                    |bounds, _, _| bounds,
                                                    move |bounds, _, window, _| {
                                                        let bw = bounds.size.width.as_f32();
                                                        let bh = bounds.size.height.as_f32();
                                                        let sw = tw.max(1) as f32;
                                                        let sh = th.max(1) as f32;
                                                        let s = (bw / sw).min(bh / sh);
                                                        let dw = sw * s;
                                                        let dh = sh * s;
                                                        let ox =
                                                            bounds.origin.x + px((bw - dw) * 0.5);
                                                        let oy =
                                                            bounds.origin.y + px((bh - dh) * 0.5);
                                                        let target = Bounds::new(
                                                            point(ox, oy),
                                                            size(px(dw), px(dh)),
                                                        );
                                                        let _ = window.paint_image(
                                                            bounds,
                                                            target,
                                                            Corners::default(),
                                                            img.clone(),
                                                            0,
                                                            false,
                                                        );
                                                    },
                                                )
                                                .size_full(),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .h(px(GridViewState::LABEL_H))
                                        .px(px(8.0))
                                        .flex()
                                        .items_center()
                                        .overflow_hidden()
                                        .text_xs()
                                        .text_color(if is_selected {
                                            theme.text_primary
                                        } else {
                                            theme.text_muted
                                        })
                                        .child(name),
                                )
                        },
                    )),
            )
            .into_any_element()
    }

    fn render_modal(
        &self,
        modal: &ModalKind,
        theme: LumenTheme,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let backdrop = div()
            .id("lumen-modal-backdrop")
            .absolute()
            .inset_0()
            .flex()
            .items_start()
            .justify_center()
            .pt(px(72.0))
            .bg(Hsla {
                h: 0.0,
                s: 0.0,
                l: 0.0,
                a: 0.52,
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, _, cx| {
                this.modal = None;
                cx.notify();
            }));

        let card = match modal {
            ModalKind::CommandPalette { query, selected } => {
                let matches = filter_commands(query);
                let sel = (*selected).min(matches.len().saturating_sub(1));
                let win_start = sel.saturating_sub(5);
                let win_end = (win_start + 10).min(matches.len());

                div()
                    .id("palette-card")
                    .w(px(520.0))
                    .rounded(px(12.0))
                    .overflow_hidden()
                    .bg(theme.surface_solid)
                    .border_1()
                    .border_color(theme.border)
                    .flex()
                    .flex_col()
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .h(px(44.0))
                            .px(px(14.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .border_b_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(if query.is_empty() {
                                        theme.text_muted
                                    } else {
                                        theme.text_primary
                                    })
                                    .child(if query.is_empty() {
                                        "Type a command…".to_string()
                                    } else {
                                        format!("{query}▏")
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.text_muted)
                                    .child("Command Palette"),
                            ),
                    )
                    .child(
                        div()
                            .p(px(6.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .when(matches.is_empty(), |el| {
                                el.child(
                                    div()
                                        .p(px(12.0))
                                        .text_xs()
                                        .text_color(theme.text_muted)
                                        .child("No matching commands"),
                                )
                            })
                            .children(matches[win_start..win_end].iter().enumerate().map(
                                |(offset, &cmd_idx)| {
                                    let row_idx = win_start + offset;
                                    let def = PALETTE_COMMANDS[cmd_idx];
                                    let is_sel = row_idx == sel;
                                    let cmd = def.id;
                                    div()
                                        .id(("palette-row", cmd_idx))
                                        .px(px(10.0))
                                        .py(px(7.0))
                                        .rounded(px(7.0))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .cursor_pointer()
                                        .bg(if is_sel {
                                            theme.surface_hover
                                        } else {
                                            theme.surface_solid
                                        })
                                        .when(is_sel, |el| {
                                            el.border_1().border_color(theme.accent)
                                        })
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.execute_palette_command(cmd, window, cx);
                                        }))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(8.0))
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(theme.text_muted)
                                                        .child(def.category),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(theme.text_primary)
                                                        .child(def.label),
                                                ),
                                        )
                                        .when(!def.shortcut.is_empty(), |el| {
                                            el.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.text_muted)
                                                    .child(def.shortcut),
                                            )
                                        })
                                },
                            )),
                    )
            }
            ModalKind::QuickJump { query, selected } => {
                let matches = filter_entries(&self.entries, query);
                let sel = (*selected).min(matches.len().saturating_sub(1));
                let win_start = sel.saturating_sub(5);
                let win_end = (win_start + 10).min(matches.len());

                div()
                    .id("jump-card")
                    .w(px(500.0))
                    .rounded(px(12.0))
                    .overflow_hidden()
                    .bg(theme.surface_solid)
                    .border_1()
                    .border_color(theme.border)
                    .flex()
                    .flex_col()
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .h(px(44.0))
                            .px(px(14.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .border_b_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(if query.is_empty() {
                                        theme.text_muted
                                    } else {
                                        theme.text_primary
                                    })
                                    .child(if query.is_empty() {
                                        "Jump to image by filename…".to_string()
                                    } else {
                                        format!("{query}▏")
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.text_muted)
                                    .child(format!("{} / {}", matches.len(), self.entries.len())),
                            ),
                    )
                    .child(
                        div()
                            .p(px(6.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .when(matches.is_empty(), |el| {
                                el.child(
                                    div()
                                        .p(px(12.0))
                                        .text_xs()
                                        .text_color(theme.text_muted)
                                        .child("No matching images"),
                                )
                            })
                            .children(matches[win_start..win_end].iter().enumerate().map(
                                |(offset, &entry_idx)| {
                                    let row_idx = win_start + offset;
                                    let entry = &self.entries[entry_idx];
                                    let is_sel = row_idx == sel;
                                    div()
                                        .id(("jump-row", entry_idx))
                                        .px(px(10.0))
                                        .py(px(7.0))
                                        .rounded(px(7.0))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .cursor_pointer()
                                        .bg(if is_sel {
                                            theme.surface_hover
                                        } else {
                                            theme.surface_solid
                                        })
                                        .when(is_sel, |el| {
                                            el.border_1().border_color(theme.accent)
                                        })
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.modal = None;
                                            this.grid.visible = false;
                                            this.navigate_to(entry_idx, window, cx);
                                        }))
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(theme.text_primary)
                                                .child(entry.file_name.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(theme.text_muted)
                                                .child(format!("#{}", entry_idx + 1)),
                                        )
                                },
                            )),
                    )
            }
            ModalKind::OpenWith {
                path,
                apps,
                selected,
                loading,
            } => {
                let sel = (*selected).min(apps.len().saturating_sub(1));
                div()
                    .id("open-with-card")
                    .w(px(460.0))
                    .rounded(px(12.0))
                    .overflow_hidden()
                    .bg(theme.surface_solid)
                    .border_1()
                    .border_color(theme.border)
                    .flex()
                    .flex_col()
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .h(px(42.0))
                            .px(px(14.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .border_b_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.text_primary)
                                    .child("Open With…"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.text_muted)
                                    .child(
                                        path.file_name()
                                            .map(|n| n.to_string_lossy().into_owned())
                                            .unwrap_or_default(),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .p(px(6.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .when(*loading, |el| {
                                el.child(
                                    div()
                                        .p(px(12.0))
                                        .text_xs()
                                        .text_color(theme.text_muted)
                                        .child("Scanning installed applications…"),
                                )
                            })
                            .when(!loading && apps.is_empty(), |el| {
                                el.child(
                                    div()
                                        .p(px(12.0))
                                        .text_xs()
                                        .text_color(theme.text_muted)
                                        .child("No other applications registered for this format."),
                                )
                            })
                            .children(apps.iter().take(10).enumerate().map(|(i, app)| {
                                let is_sel = i == sel;
                                let name = app.name.clone();
                                let exec = app.exec.clone();
                                let target = path.clone();
                                let subtitle = app.generic_name.clone().unwrap_or_default();
                                div()
                                    .id(("open-with-row", i))
                                    .px(px(10.0))
                                    .py(px(7.0))
                                    .rounded(px(7.0))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .cursor_pointer()
                                    .bg(if is_sel {
                                        theme.surface_hover
                                    } else {
                                        theme.surface_solid
                                    })
                                    .when(is_sel, |el| el.border_1().border_color(theme.accent))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let _ = this.cmd_tx.send(UiCommand::LaunchOpenWithApp {
                                            name: name.clone(),
                                            exec: exec.clone(),
                                            path: target.clone(),
                                        });
                                        this.modal = None;
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.text_primary)
                                            .child(app.name.clone()),
                                    )
                                    .when(!subtitle.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .text_xs()
                                                .text_color(theme.text_muted)
                                                .child(subtitle),
                                        )
                                    })
                            })),
                    )
            }
            ModalKind::ShortcutsHelp => div()
                .id("shortcuts-card")
                .w(px(760.0))
                .rounded(px(12.0))
                .overflow_hidden()
                .bg(theme.surface_solid)
                .border_1()
                .border_color(theme.border)
                .flex()
                .flex_col()
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .h(px(44.0))
                        .px(px(16.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.text_primary)
                                .child("Keyboard Shortcuts"),
                        )
                        .child(self.hud_pill_button(
                            "help-close-btn",
                            "Close (Esc)",
                            theme,
                            cx.listener(|this, _, _, cx| {
                                this.modal = None;
                                cx.notify();
                            }),
                        )),
                )
                .child(
                    div()
                        .p(px(16.0))
                        .flex()
                        .gap(px(20.0))
                        .children(SHORTCUT_GROUPS.iter().map(|(group, items)| {
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(theme.accent)
                                        .child(*group),
                                )
                                .children(items.iter().map(|(label, keys)| {
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(theme.text_primary)
                                                .child(*label),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(theme.text_muted)
                                                .child(*keys),
                                        )
                                }))
                        })),
                ),
        };

        backdrop.child(card).into_any_element()
    }

    fn render_filmstrip(
        &mut self,
        theme: LumenTheme,
        strip_width: f32,
        bottom: f32,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let range = self.filmstrip.visible_range(self.entries.len(), strip_width);
        let scroll_off = self.filmstrip.scroll_offset_px;
        let active_idx = self.compare.as_ref().and_then(|c| c.index_b).or(self.active_index);

        let mut slots = Vec::with_capacity(range.len());
        for idx in range {
            let Some(entry) = self.entries.get(idx) else {
                continue;
            };
            let key = entry.image_key();
            let thumb = self
                .atlas
                .get_thumbnail(&key)
                .map(|t| (t.image.clone(), t.width, t.height));
            let left_px =
                FilmstripState::STRIP_PAD_X + idx as f32 * FilmstripState::SLOT_STRIDE - scroll_off;
            let st = self.triage.get(&entry.path).copied().unwrap_or_default();
            slots.push((idx, left_px, thumb, active_idx == Some(idx), st));
        }

        div()
            .id("lumen-filmstrip")
            .absolute()
            .bottom(px(bottom))
            .left_0()
            .w(px(strip_width))
            .h(px(FilmstripState::STRIP_HEIGHT))
            .overflow_hidden()
            .on_hover(cx.listener(|this, hovered: &bool, _, _| {
                this.hud_hovered = *hovered;
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_scroll(cx.listener(move |this, event: &ScrollEvent, _, cx| {
                cx.stop_propagation();
                let (dx, dy) = match event.delta {
                    ScrollDelta::Lines(p) => (p.x * 48.0, p.y * 48.0),
                    ScrollDelta::Pixels(p) => (p.x.as_f32(), p.y.as_f32()),
                };
                let delta = if dx.abs() > dy.abs() { -dx } else { -dy };
                this.filmstrip.scroll_by(
                    delta,
                    this.entries.len(),
                    this.last_viewport_logical.0,
                );
                this.request_visible_thumbnails();
                cx.notify();
            }))
            .children(slots.into_iter().map(move |(idx, left_px, thumb, is_active, st)| {
                let border_color = if is_active {
                    theme.accent
                } else if st.flag == CullFlag::Picked {
                    gpui::rgba(0x22C55EFF)
                } else if st.flag == CullFlag::Rejected {
                    gpui::rgba(0xEF4444FF)
                } else {
                    transparent_black().into()
                };

                div()
                    .id(("filmstrip-slot", idx))
                    .absolute()
                    .top(px((FilmstripState::STRIP_HEIGHT - FilmstripState::SLOT_H) * 0.5))
                    .left(px(left_px))
                    .w(px(FilmstripState::SLOT_W))
                    .h(px(FilmstripState::SLOT_H))
                    .rounded(px(4.0))
                    .overflow_hidden()
                    .bg(theme.surface_solid)
                    .border_2()
                    .border_color(border_color)
                    .when(!is_active, |el| el.opacity(0.5))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.navigate_to(idx, window, cx);
                    }))
                    .when_some(thumb, |el, (img, tw, th)| {
                        el.child(
                            canvas(
                                |bounds, _window, _cx| bounds,
                                move |bounds, _, window, _cx| {
                                    let bw = bounds.size.width.as_f32();
                                    let bh = bounds.size.height.as_f32();
                                    let sw = tw.max(1) as f32;
                                    let sh = th.max(1) as f32;
                                    let s = (bw / sw).min(bh / sh);
                                    let dw = sw * s;
                                    let dh = sh * s;
                                    let ox = bounds.origin.x + px((bw - dw) * 0.5);
                                    let oy = bounds.origin.y + px((bh - dh) * 0.5);
                                    let target = Bounds::new(point(ox, oy), size(px(dw), px(dh)));
                                    let _ = window.paint_image(
                                        bounds,
                                        target,
                                        Corners::all(px(4.0)),
                                        img.clone(),
                                        0,
                                        false,
                                    );
                                },
                            )
                            .size_full(),
                        )
                    })
            }))
            .into_any_element()
    }

    fn render_toast(
        &self,
        toast: &ToastState,
        theme: LumenTheme,
        bottom: f32,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let _ = toast.shown_at;

        div()
            .id("lumen-toast")
            .absolute()
            .bottom(px(bottom))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .px(px(14.0))
                    .py(px(8.0))
                    .rounded(px(10.0))
                    .bg(theme.surface_solid)
                    .border_1()
                    .border_color(if toast.is_error {
                        theme.danger
                    } else {
                        theme.border
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.text_primary)
                            .child(toast.message.clone()),
                    )
                    .when(toast.undo_receipt.is_some(), |el| {
                        el.child(
                            div()
                                .id("toast-undo-btn")
                                .px(px(10.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .bg(theme.accent)
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.accent_text)
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.trigger_undo_trash();
                                    cx.notify();
                                }))
                                .child("Undo"),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_qr_pill(
        &self,
        payloads: &[QrPayload],
        theme: LumenTheme,
        bottom: f32,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let Some(first) = payloads.first() else {
            return div().into_any_element();
        };
        let content = first.content.clone();
        let copy_content = content.clone();
        let open_url = first.is_url.then(|| content.clone());
        let preview = if content.chars().count() > 42 {
            let head: String = content.chars().take(42).collect();
            format!("{head}…")
        } else {
            content
        };
        let badge = if payloads.len() > 1 {
            format!("QR ({})", payloads.len())
        } else {
            "QR".to_string()
        };
        div()
            .id("lumen-qr-pill")
            .absolute()
            .bottom(px(bottom))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .px(px(12.0))
                    .py(px(7.0))
                    .rounded(px(10.0))
                    .bg(theme.surface_solid)
                    .border_1()
                    .border_color(theme.border)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(5.0))
                            .bg(theme.accent)
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.accent_text)
                            .child(badge),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.text_primary)
                            .child(preview),
                    )
                    .child(
                        div()
                            .id("qr-copy-btn")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .bg(theme.surface_hover)
                            .text_xs()
                            .text_color(theme.text_primary)
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.copy_text_native(
                                    copy_content.clone(),
                                    "Copied QR content",
                                    window,
                                    cx,
                                );
                            }))
                            .child("Copy"),
                    )
                    .when_some(open_url, |el, url| {
                        el.child(
                            div()
                                .id("qr-open-btn")
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .bg(theme.accent)
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.accent_text)
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, _cx| {
                                    let _ = this.cmd_tx.send(UiCommand::OpenExternalUrl(url.clone()));
                                }))
                                .child("Open"),
                        )
                    })
                    .child(
                        div()
                            .id("qr-dismiss-btn")
                            .w(px(22.0))
                            .h(px(22.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(5.0))
                            .text_xs()
                            .text_color(theme.text_muted)
                            .cursor_pointer()
                            .hover(move |s| s.bg(theme.surface_hover))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.qr_dismissed_key = this.active_key.clone();
                                this.detected_qr = None;
                                cx.notify();
                            }))
                            .child("×"),
                    ),
            )
            .into_any_element()
    }

    fn hud_divider(&self, theme: LumenTheme) -> impl IntoElement {
        div().w(px(1.0)).h(px(18.0)).mx(px(4.0)).bg(theme.border)
    }

    fn hud_pill_button(
        &self,
        id: &'static str,
        label: &'static str,
        theme: LumenTheme,
        on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> impl IntoElement {
        self.hud_pill_button_owned(id, label.to_string(), theme, on_click)
    }

    fn hud_pill_button_owned(
        &self,
        id: &'static str,
        label: String,
        theme: LumenTheme,
        on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> impl IntoElement {
        div()
            .id(id)
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(6.0))
            .text_xs()
            .text_color(theme.text_primary)
            .cursor_pointer()
            .hover(move |s| s.bg(theme.surface_hover))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(on_click)
            .child(label)
    }

    fn hud_icon_btn(
        &self,
        id: &'static str,
        icon: &'static str,
        enabled: bool,
        theme: LumenTheme,
        on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> impl IntoElement {
        div()
            .id(id)
            .size(px(28.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.0))
            .when(enabled, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.bg(theme.surface_hover))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(on_click)
            })
            .when(!enabled, |el| el.opacity(0.4))
            .child(line_icon(icon, theme.text_primary))
    }

    fn trigger_print(&self) {
        if let Some(key) = self.active_key.clone() {
            let _ = self.cmd_tx.send(UiCommand::PrintImage {
                key,
                transform: self.camera.transform,
            });
        }
    }

    fn window_control_button(
        &self,
        id: &'static str,
        icon: &'static str,
        theme: LumenTheme,
        is_close: bool,
        on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> impl IntoElement {
        let hover_bg = if is_close {
            theme.danger
        } else {
            theme.surface_hover
        };
        div()
            .id(id)
            .size(px(28.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.0))
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(on_click)
            .child(line_icon(icon, theme.text_primary))
    }
}

impl Focusable for LumenViewer {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for LumenViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self
            .theme_kind
            .palette()
            .with_accent(self.portal_accent)
            .with_checkerboard(self.config.checkerboard_style);
        let decorations = window.window_decorations();
        let is_maximized_or_fs = window.is_maximized() || window.is_fullscreen();
        let use_csd_frame = matches!(decorations, Decorations::Client { .. }) && !is_maximized_or_fs;

        let inset = if use_csd_frame {
            px(CSD_SHADOW_INSET_PX)
        } else {
            px(0.0)
        };
        let rounding = if use_csd_frame {
            px(CSD_CORNER_RADIUS_PX)
        } else {
            px(0.0)
        };
        window.set_client_inset(inset);

        self.atlas.flush_drops(window);
        for img in self.blur_pending_drops.drain(..) {
            let _ = window.drop_image(img);
        }

        let win_size = window.viewport_size();
        let scale_factor = window.scale_factor();
        let inset_f = inset.as_f32();
        let content_w = (win_size.width.as_f32() - inset_f * 2.0).max(1.0);
        let content_h = (win_size.height.as_f32() - inset_f * 2.0).max(1.0);
        let strip_reserve = if self.filmstrip.visible {
            FilmstripState::STRIP_HEIGHT
        } else {
            0.0
        };
        let insp_reserve = if self.inspector_visible {
            INSPECTOR_WIDTH_PX
        } else {
            0.0
        };
        // In a window the bars get their own rows, so they never cover the photo.
        // Fullscreen gives the photo the whole screen and overlays them on mouse move.
        let docked = !window.is_fullscreen();
        let top_reserve = if docked { TOP_BAR_HEIGHT } else { 0.0 };
        let bar_reserve = if docked { BOTTOM_BAR_HEIGHT } else { 0.0 };
        let viewport_w = (content_w - insp_reserve).max(1.0);
        let viewport_h = (content_h - top_reserve - bar_reserve - strip_reserve).max(1.0);
        self.last_window_content_logical = (content_w, content_h);
        self.last_viewport_logical = (viewport_w, viewport_h);
        self.last_scale_factor = scale_factor;

        if self.filmstrip.visible {
            self.filmstrip.clamp_scroll(self.entries.len(), viewport_w);
            self.request_visible_thumbnails();
        }

        if self.active_display.is_some() && !self.first_frame_reported {
            self.first_frame_reported = true;
            let cb = self.on_first_frame.take();
            let cmd_tx = self.cmd_tx.clone();
            let deferred_qr = if self.config.auto_detect_qr && cb.is_none() {
                self.active_key.clone().map(|key| (key, self.nav_gen, self.camera.transform))
            } else {
                None
            };
            window.on_next_frame(move |window, cx| {
                if let Some(cb) = cb {
                    cb(window, cx);
                } else {
                    let _ = cmd_tx.send(UiCommand::FirstFramePresented);
                    if let Some((key, nav_gen, transform)) = deferred_qr {
                        let _ = cmd_tx.send(UiCommand::DetectQr {
                            key,
                            nav_gen,
                            transform,
                        });
                    }
                }
            });
        }

        let paint_tiles = self.collect_paint_tiles();
        let frame_index = self.anim_frame_index;
        let show_pixel_grid = self.show_pixel_grid;
        let crop_rect_local = if self.crop.active {
            self.active_display.as_ref().map(|d| {
                self.camera.image_rect_to_viewport_logical(
                    self.crop.rect,
                    (viewport_w, viewport_h),
                    scale_factor,
                    d.native_size,
                )
            })
        } else {
            None
        };

        let compare_draw = self.compare.as_ref().map(|cmp| {
            let (vp_a, vp_b) = match cmp.layout {
                CompareLayout::SideBySide => ((viewport_w * 0.5, viewport_h), (viewport_w * 0.5, viewport_h)),
                CompareLayout::SplitSlider => ((viewport_w, viewport_h), (viewport_w, viewport_h)),
            };
            let draw_a = Some(CompareDraw {
                image: cmp.display_a.atlas_entry.image.clone(),
                rect_local: self
                    .camera
                    .image_rect_logical(vp_a, scale_factor, cmp.display_a.native_size),
                has_alpha: cmp.display_a.has_alpha,
            });
            let draw_b = cmp.display_b.as_ref().map(|b| CompareDraw {
                image: b.atlas_entry.image.clone(),
                rect_local: self
                    .camera
                    .image_rect_logical(vp_b, scale_factor, b.native_size),
                has_alpha: b.has_alpha,
            });
            (cmp.layout, cmp.split_fraction, draw_a, draw_b)
        });

        let active_draw = self.active_display.as_ref().map(|d| {
            let rect = self
                .camera
                .image_rect_logical((viewport_w, viewport_h), scale_factor, d.native_size);
            let z = self
                .camera
                .resolved_zoom((viewport_w, viewport_h), scale_factor, d.native_size);
            (d.atlas_entry.image.clone(), rect, d.has_alpha, d.is_vector, z)
        });

        let annotate_items = self.annotate.items.clone();
        let annotate_draft = self.annotate.draft.clone();
        let annotate_active = self.annotate.active;
        let annotate_selected = self.annotate.selected;
        let annotate_eff = self
            .active_display
            .as_ref()
            .map(|d| self.camera.effective_image_size(d.native_size));
        let (annotate_blur_patches, annotate_draft_blur) = if annotate_items
            .iter()
            .any(|it| it.tool == AnnotationTool::Blur)
            || annotate_draft
                .as_ref()
                .is_some_and(|d| d.tool == AnnotationTool::Blur)
            || !self.blur_patch_cache.is_empty()
        {
            self.build_or_get_blur_patches(
                &annotate_items,
                annotate_draft.as_ref(),
                frame_index,
                annotate_eff,
            )
        } else {
            (Vec::new(), None)
        };

        let viewport_canvas = canvas(
            |bounds, _window, _cx| bounds,
            move |bounds, _, window, _cx| {
                if let Some((layout, split_frac, draw_a, draw_b)) = compare_draw {
                    match layout {
                        CompareLayout::SideBySide => {
                            paint_compare_side_by_side(window, bounds, draw_a, draw_b, &theme);
                        }
                        CompareLayout::SplitSlider => {
                            paint_compare_split_slider(
                                window,
                                bounds,
                                draw_a,
                                draw_b,
                                split_frac,
                                &theme,
                            );
                        }
                    }
                } else if let Some((image, rect, has_alpha, is_vector, z)) = active_draw {
                    paint_active_image(
                        window,
                        bounds,
                        rect,
                        image,
                        frame_index,
                        has_alpha,
                        &paint_tiles,
                        z,
                        scale_factor,
                        is_vector,
                        show_pixel_grid,
                        &theme,
                    );
                    if let Some(crop_local) = crop_rect_local {
                        paint_crop_overlay(window, bounds, crop_local, &theme);
                    }
                    if let Some(eff) = annotate_eff
                        && (!annotate_items.is_empty() || annotate_draft.is_some())
                    {
                        paint_annotations(
                            window,
                            bounds,
                            rect,
                            eff,
                            &annotate_items,
                            &annotate_blur_patches,
                            annotate_draft.as_ref(),
                            annotate_draft_blur.as_ref(),
                            annotate_active,
                            annotate_selected,
                            theme.accent.into(),
                        );
                    }
                }
            },
        )
        .size_full();

        // Tools floating over the photo step clear of the bars when those overlay it.
        let float_top = FLOAT_GAP + TOP_BAR_HEIGHT - top_reserve;
        let float_bottom = FLOAT_GAP + BOTTOM_BAR_HEIGHT - bar_reserve;
        let toast_bottom = float_bottom + if self.crop.active { 48.0 } else { 0.0 };
        let qr_bottom = toast_bottom + if self.toast.is_some() { 50.0 } else { 0.0 };
        // The bottom bar sits under the filmstrip, or just above it in fullscreen.
        let bar_bottom = if docked { 0.0 } else { strip_reserve };
        let show_chrome = docked || self.hud_visible || self.more_menu_open;

        let filmstrip_el = self
            .filmstrip
            .visible
            .then(|| self.render_filmstrip(theme, viewport_w, bar_reserve, cx));
        let inspector_el = self
            .inspector_visible
            .then(|| self.render_inspector_panel(theme, rounding, cx));
        let compare_bar_el = self
            .compare
            .is_some()
            .then(|| self.render_compare_bar(theme, float_top, cx));
        let crop_bar_el = self
            .crop
            .active
            .then(|| self.render_crop_toolbar(theme, float_bottom, cx));
        let annotate_bar_el = self
            .annotate
            .active
            .then(|| self.render_annotate_toolbar(theme, float_top, cx));
        let more_menu_el = self.more_menu_open.then(|| {
            let bottom = bar_bottom + BOTTOM_BAR_HEIGHT + 4.0;
            self.render_more_menu(
                theme,
                insp_reserve + 8.0,
                bottom,
                content_h - bottom - 8.0,
                viewport_w >= BAR_TOOLS_WIDTH,
                cx,
            )
        });
        let loupe_el = if self.picker_active {
            self.picker_patch
                .clone()
                .map(|p| self.render_color_loupe_card(p, theme))
        } else {
            None
        };

        // Pointer position in the photo area's own coordinates.
        let to_stage = move |p: Point<Pixels>| {
            (p.x.as_f32() - inset_f, p.y.as_f32() - inset_f - top_reserve)
        };

        let inner_content = div()
            .id("lumen-content")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(theme.canvas_bg)
            .rounded(rounding)
            .when(use_csd_frame, |el| {
                el.border_1()
                    .border_color(theme.border)
                    .shadow(vec![
                        BoxShadow::new(
                            px(0.0),
                            px(2.0),
                            Hsla {
                                h: 0.0,
                                s: 0.0,
                                l: 0.0,
                                a: 0.42,
                            },
                        )
                        .blur_radius(px(10.0)),
                    ])
            })
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, window, cx| {
                cx.stop_propagation();
                let local = to_stage(event.position);
                if let Some(cmp) = this.compare.as_mut()
                    && cmp.dragging_split
                {
                    cmp.split_fraction = (local.0 / this.last_viewport_logical.0.max(1.0))
                        .clamp(0.05, 0.95);
                    cx.notify();
                    return;
                }
                if this.crop.active
                    && let Some(drag) = this.crop.drag
                    && let Some(d) = &this.active_display
                {
                    let z = this.camera.resolved_zoom(
                        this.last_viewport_logical,
                        this.last_scale_factor,
                        d.native_size,
                    );
                    let dev_per_logical = this.last_scale_factor.max(0.5) / z.max(1e-4);
                    let dx_img =
                        ((local.0 - drag.start_cursor_local.0) * dev_per_logical).round() as i32;
                    let dy_img =
                        ((local.1 - drag.start_cursor_local.1) * dev_per_logical).round() as i32;
                    let bounds = this.camera.effective_image_size(d.native_size);
                    this.crop.rect = CropState::apply_drag(
                        drag.handle,
                        drag.start_rect,
                        dx_img,
                        dy_img,
                        bounds,
                        this.crop.aspect.ratio(),
                    );
                    cx.notify();
                    return;
                }
                if this.annotate.active
                    && let Some(d) = &this.active_display
                {
                    if let Some(mut drag) = this.annotate.drag.take() {
                        let (ix, iy) = this.camera.cursor_to_image_pixel_unclamped(
                            local,
                            this.last_viewport_logical,
                            this.last_scale_factor,
                            d.native_size,
                        );
                        let dx = ix - drag.start_cursor_img.0;
                        let dy = iy - drag.start_cursor_img.1;
                        if dx.abs() > 0.5 || dy.abs() > 0.5 {
                            drag.moved = true;
                        }
                        if let Some(slot) = this.annotate.items.get_mut(drag.index) {
                            *slot = AnnotateState::apply_drag(&drag.start_item, drag.handle, dx, dy);
                        }
                        this.annotate.drag = Some(drag);
                        cx.notify();
                        return;
                    }
                    if let Some(mut draft) = this.annotate.draft.take() {
                        let (ix, iy) = this.camera.cursor_to_image_pixel_unclamped(
                            local,
                            this.last_viewport_logical,
                            this.last_scale_factor,
                            d.native_size,
                        );
                        draft.x1 = ix;
                        draft.y1 = iy;
                        this.annotate.draft = Some(draft);
                        cx.notify();
                        return;
                    }
                }
                if this.picker_active {
                    this.maybe_sample_color_at(local);
                    cx.notify();
                    return;
                }
                if this.dragging_pan {
                    let dx = event.position.x.as_f32() - this.last_drag_pos.x.as_f32();
                    let dy = event.position.y.as_f32() - this.last_drag_pos.y.as_f32();
                    this.last_drag_pos = event.position;
                    if let Some(d) = &this.active_display {
                        this.camera.pan_by(
                            dx,
                            dy,
                            this.last_viewport_logical,
                            this.last_scale_factor,
                            d.native_size,
                        );
                        this.sync_tier2_tiles();
                        cx.notify();
                    }
                } else {
                    this.wake_hud(window, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    window.focus(&this.focus_handle, cx);
                    let local_cursor = to_stage(event.position);
                    if this.picker_active {
                        if let Some(patch) = &this.picker_patch {
                            let text = if event.modifiers.shift {
                                patch.css_rgb()
                            } else {
                                patch.hex_rgb()
                            };
                            this.copy_text_native(
                                text.clone(),
                                &format!("Copied {text}"),
                                window,
                                cx,
                            );
                        }
                        return;
                    }
                    if let Some(cmp) = this.compare.as_mut()
                        && cmp.layout == CompareLayout::SplitSlider
                    {
                        let split_x = this.last_viewport_logical.0 * cmp.split_fraction;
                        if (local_cursor.0 - split_x).abs() <= 14.0 {
                            cmp.dragging_split = true;
                            return;
                        }
                    }
                    if this.annotate.active
                        && let Some(d) = &this.active_display
                    {
                        let (ix, iy) = this.camera.cursor_to_image_pixel_unclamped(
                            local_cursor,
                            this.last_viewport_logical,
                            this.last_scale_factor,
                            d.native_size,
                        );
                        this.annotate.finish_text_edit();
                        let (ew, eh) = this.camera.effective_image_size(d.native_size);
                        let img_rect = this.camera.image_rect_logical(
                            this.last_viewport_logical,
                            this.last_scale_factor,
                            d.native_size,
                        );
                        let sx = img_rect.2 / ew.max(1) as f32;
                        let sy = img_rect.3 / eh.max(1) as f32;
                        let tol_img = 10.0 / sx.max(0.05);

                        if let Some((idx, handle)) =
                            this.annotate.hit_test_topmost((ix, iy), tol_img, (sx, sy))
                        {
                            let is_text = this.annotate.items[idx].tool == AnnotationTool::Text;
                            if event.click_count == 2 && is_text {
                                this.annotate.selected = Some(idx);
                                this.annotate.editing_text = Some(idx);
                                cx.notify();
                                return;
                            }
                            let start_item = this.annotate.items[idx].clone();
                            this.annotate.color = start_item.color;
                            this.annotate.stroke_px = start_item.stroke_px;
                            this.annotate.selected = Some(idx);
                            this.annotate.drag = Some(AnnotateDrag {
                                index: idx,
                                handle,
                                start_cursor_img: (ix, iy),
                                start_item,
                                moved: false,
                                snapshot_before: this.annotate.items.clone(),
                            });
                            cx.notify();
                            return;
                        }

                        if this.annotate.select_mode {
                            this.annotate.selected = None;
                            cx.notify();
                            return;
                        }

                        this.annotate.selected = None;
                        if this.annotate.tool == AnnotationTool::Text {
                            let idx = this.annotate.items.len();
                            this.annotate.commit(AnnotationItem {
                                tool: AnnotationTool::Text,
                                x0: ix,
                                y0: iy,
                                x1: ix,
                                y1: iy,
                                color: this.annotate.color,
                                stroke_px: this.annotate.stroke_px,
                                text: String::new(),
                            });
                            this.annotate.editing_text = Some(idx);
                            cx.notify();
                            return;
                        }
                        this.annotate.draft = Some(AnnotationItem {
                            tool: this.annotate.tool,
                            x0: ix,
                            y0: iy,
                            x1: ix,
                            y1: iy,
                            color: this.annotate.color,
                            stroke_px: this.annotate.stroke_px,
                            text: String::new(),
                        });
                        return;
                    }
                    if this.crop.active
                        && let Some(d) = &this.active_display
                    {
                        let r_local = this.camera.image_rect_to_viewport_logical(
                            this.crop.rect,
                            this.last_viewport_logical,
                            this.last_scale_factor,
                            d.native_size,
                        );
                        if let Some(handle) = CropState::hit_test(local_cursor, r_local) {
                            this.crop.drag = Some(CropDrag {
                                handle,
                                start_cursor_local: local_cursor,
                                start_rect: this.crop.rect,
                            });
                            return;
                        }
                    }
                    if event.click_count == 2 {
                        if let Some(d) = &this.active_display {
                            this.camera.toggle_fit_100(
                                local_cursor,
                                this.last_viewport_logical,
                                this.last_scale_factor,
                                d.native_size,
                            );
                            this.maybe_request_higher_res_tier1();
                            cx.notify();
                        }
                    } else if !this.camera.fit_mode {
                        this.dragging_pan = true;
                        this.last_drag_pos = event.position;
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    this.dragging_pan = false;
                    this.crop.drag = None;
                    if let Some(drag) = this.annotate.drag.take() {
                        if drag.moved {
                            this.annotate.push_undo_snapshot(drag.snapshot_before);
                        }
                        cx.notify();
                    }
                    if let Some(draft) = this.annotate.draft.take() {
                        let dx = (draft.x1 - draft.x0).abs();
                        let dy = (draft.y1 - draft.y0).abs();
                        if dx >= 2.0 || dy >= 2.0 {
                            this.annotate.commit(draft);
                            cx.notify();
                        }
                    }
                    if let Some(cmp) = this.compare.as_mut() {
                        cmp.dragging_split = false;
                    }
                }),
            )
            .on_pinch(cx.listener(move |this, event: &PinchEvent, _, cx| {
                let Some(native_size) = this.active_display.as_ref().map(|d| d.native_size) else {
                    return;
                };
                match event.phase {
                    TouchPhase::Started => {
                        this.pinch_last_scale = 1.0;
                    }
                    TouchPhase::Moved => {
                        let next = (this.pinch_last_scale + event.delta).max(0.05);
                        let factor = (next / this.pinch_last_scale.max(0.05)).clamp(0.5, 2.0);
                        this.pinch_last_scale = next;
                        let local_cursor = to_stage(event.position);
                        this.camera.zoom_around_cursor(
                            factor,
                            local_cursor,
                            this.last_viewport_logical,
                            this.last_scale_factor,
                            native_size,
                        );
                        this.maybe_request_higher_res_tier1();
                        cx.notify();
                    }
                    TouchPhase::Ended | TouchPhase::Cancelled => {
                        this.pinch_last_scale = 1.0;
                        this.maybe_request_higher_res_tier1();
                    }
                }
            }))
            .on_scroll(cx.listener(move |this, event: &ScrollEvent, window, cx| {
                let Some(native_size) = this.active_display.as_ref().map(|d| d.native_size) else {
                    return;
                };
                let now = Instant::now();
                let action = classify_touchpad_scroll(
                    event.delta,
                    event.modifiers.control,
                    this.camera.fit_mode,
                    &mut this.touchpad_swipe_accum_x,
                    &mut this.touchpad_swipe_last_at,
                    &mut this.touchpad_swipe_cooldown_until,
                    now,
                );
                match action {
                    TouchpadScrollAction::Zoom(factor) => {
                        let local_cursor = to_stage(event.position);
                        this.camera.zoom_around_cursor(
                            factor,
                            local_cursor,
                            this.last_viewport_logical,
                            this.last_scale_factor,
                            native_size,
                        );
                        this.maybe_request_higher_res_tier1();
                        cx.notify();
                    }
                    TouchpadScrollAction::Pan(dx, dy) => {
                        this.camera.pan_by(
                            dx,
                            dy,
                            this.last_viewport_logical,
                            this.last_scale_factor,
                            native_size,
                        );
                        this.sync_tier2_tiles();
                        cx.notify();
                    }
                    TouchpadScrollAction::SwipeNav(delta) => {
                        this.navigate_delta(delta as isize, window, cx);
                    }
                    TouchpadScrollAction::None => {}
                }
            }))
            .child(
                // The photo area. Everything inside is positioned relative to it.
                div()
                    .absolute()
                    .top(px(top_reserve))
                    .left_0()
                    .right(px(insp_reserve))
                    .bottom(px(bar_reserve + strip_reserve))
                    .overflow_hidden()
                    .child(viewport_canvas)
            .when(self.active_display.is_none() && self.decode_error.is_none(), |el| {
                el.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_2xl()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.text_primary)
                                .child("Lumen"),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(theme.text_muted)
                                .child("Drop image files here, pass paths on the CLI, or press Ctrl+O"),
                        )
                        .child(
                            div()
                                .id("empty-open-btn")
                                .mt(px(8.0))
                                .px(px(14.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .bg(theme.accent)
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.accent_text)
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, _| {
                                    this.trigger_open_file_dialog();
                                }))
                                .child("Open Image…"),
                        ),
                )
            })
            .when_some(self.decode_error.clone(), |el, err| {
                el.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_base()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.danger)
                                .child("Unable to display image"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.text_muted)
                                .child(err),
                        ),
                )
            })
            .when_some(compare_bar_el, |el, bar| el.child(bar))
            .when_some(annotate_bar_el, |el, bar| el.child(bar))
            .when_some(crop_bar_el, |el, bar| el.child(bar))
            .children(self.annotate.items.iter().enumerate().filter_map(|(i, it)| {
                if it.tool != AnnotationTool::Text {
                    return None;
                }
                let d = self.active_display.as_ref()?;
                let (ew, eh) = self.camera.effective_image_size(d.native_size);
                let (ix, iy, dw, dh) = self.camera.image_rect_logical(
                    self.last_viewport_logical,
                    self.last_scale_factor,
                    d.native_size,
                );
                let sx = ix + (it.x0 / ew.max(1) as f32) * dw;
                let sy = iy + (it.y0 / eh.max(1) as f32) * dh;
                let editing = self.annotate.editing_text == Some(i);
                let selected = self.annotate.active && self.annotate.selected == Some(i);
                let label = if editing {
                    format!("{}▏", it.text)
                } else {
                    it.text.clone()
                };
                if label.is_empty() && !editing {
                    return None;
                }
                Some(
                    div()
                        .absolute()
                        .left(px(sx))
                        .top(px(sy))
                        .px(px(7.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .bg(gpui::rgba(0x0F172AD8))
                        .when(selected || editing, |el| {
                            el.border_2().border_color(theme.accent)
                        })
                        .when(!selected && !editing, |el| {
                            el.border_1().border_color(gpui::rgba(it.color.hex_u32()))
                        })
                        .when(self.annotate.active, |el| el.cursor_pointer())
                        .text_xs()
                        .text_color(gpui::rgba(it.color.hex_u32()))
                        .child(label),
                )
            }))
            .when_some(loupe_el, |el, loupe| el.child(loupe))
            .when_some(
                self.detected_qr
                    .as_ref()
                    .filter(|(k, _)| self.active_key.as_ref() == Some(k) && self.compare.is_none())
                    .map(|(_, p)| p.clone()),
                |el, payloads| el.child(self.render_qr_pill(&payloads, theme, qr_bottom, cx)),
            )
            .when_some(self.toast.clone(), |el, toast| {
                el.child(self.render_toast(&toast, theme, toast_bottom, cx))
            }),
            )
            .when(show_chrome, |el| {
                el.child(self.render_top_bar(theme, !docked, insp_reserve, cx))
                    .child(self.render_bottom_bar(
                        theme,
                        !docked,
                        bar_bottom,
                        insp_reserve,
                        viewport_w,
                        cx,
                    ))
            })
            .when_some(inspector_el, |el, panel| el.child(panel))
            .when_some(filmstrip_el, |el, strip| el.child(strip))
            .when_some(more_menu_el, |el, menu| el.child(menu))
            .when(self.grid.visible, |el| {
                el.child(self.render_grid_overview(theme, content_w, content_h, cx))
            })
            .when_some(self.modal.clone(), |el, modal| {
                el.child(self.render_modal(&modal, theme, cx))
            });

        div()
            .id("lumen-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style.border_2().border_color(theme.accent)
            })
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _window, cx| {
                let dropped = paths.paths();
                if dropped.is_empty() {
                    return;
                }
                if this.compare.is_some() {
                    let key = ImageKey::from_path_only(dropped[0].clone());
                    this.load_compare_b_key(key, None, cx);
                } else if dropped.len() > 1 {
                    let _ = this.cmd_tx.send(UiCommand::OpenPaths(dropped.to_vec()));
                } else {
                    let _ = this.cmd_tx.send(UiCommand::OpenPath(dropped[0].clone()));
                }
            }))
            .size_full()
            .bg(if use_csd_frame {
                transparent_black()
            } else {
                theme.canvas_bg.into()
            })
            .when(use_csd_frame, |el| {
                let shadow_px = px(CSD_SHADOW_INSET_PX);
                el.p(shadow_px)
                    .child(
                        canvas(
                            |_bounds, window, _cx| {
                                window.insert_hitbox(
                                    Bounds::new(
                                        point(px(0.0), px(0.0)),
                                        window.window_bounds().get_bounds().size,
                                    ),
                                    HitboxBehavior::Normal,
                                )
                            },
                            move |_bounds, hitbox, window, _cx| {
                                let mouse = window.mouse_position();
                                let win = window.window_bounds().get_bounds().size;
                                if let Some(edge) = csd_resize_edge(mouse, shadow_px, win) {
                                    window.set_cursor_style(
                                        match edge {
                                            ResizeEdge::Top | ResizeEdge::Bottom => {
                                                CursorStyle::ResizeUpDown
                                            }
                                            ResizeEdge::Left | ResizeEdge::Right => {
                                                CursorStyle::ResizeLeftRight
                                            }
                                            ResizeEdge::TopLeft | ResizeEdge::BottomRight => {
                                                CursorStyle::ResizeUpLeftDownRight
                                            }
                                            ResizeEdge::TopRight | ResizeEdge::BottomLeft => {
                                                CursorStyle::ResizeUpRightDownLeft
                                            }
                                        },
                                        &hitbox,
                                    );
                                }
                            },
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .on_mouse_down(MouseButton::Left, move |e, window, _cx| {
                        let win = window.window_bounds().get_bounds().size;
                        if let Some(edge) = csd_resize_edge(e.position, shadow_px, win) {
                            window.start_window_resize(edge);
                        }
                    })
            })
            .child(inner_content)
    }
}

fn csd_resize_edge(pos: Point<Pixels>, inset: Pixels, size: Size<Pixels>) -> Option<ResizeEdge> {
    let edge = if pos.y < inset && pos.x < inset {
        ResizeEdge::TopLeft
    } else if pos.y < inset && pos.x > size.width - inset {
        ResizeEdge::TopRight
    } else if pos.y < inset {
        ResizeEdge::Top
    } else if pos.y > size.height - inset && pos.x < inset {
        ResizeEdge::BottomLeft
    } else if pos.y > size.height - inset && pos.x > size.width - inset {
        ResizeEdge::BottomRight
    } else if pos.y > size.height - inset {
        ResizeEdge::Bottom
    } else if pos.x < inset {
        ResizeEdge::Left
    } else if pos.x > size.width - inset {
        ResizeEdge::Right
    } else {
        return None;
    };
    Some(edge)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum TouchpadScrollAction {
    Zoom(f32),
    Pan(f32, f32),
    SwipeNav(i32),
    None,
}

fn classify_touchpad_scroll(
    delta: ScrollDelta,
    ctrl_held: bool,
    fit_mode: bool,
    swipe_accum_x: &mut f32,
    swipe_last_at: &mut Option<Instant>,
    swipe_cooldown_until: &mut Option<Instant>,
    now: Instant,
) -> TouchpadScrollAction {
    match delta {
        ScrollDelta::Lines(p) => {
            if p.y.abs() < 1e-4 {
                TouchpadScrollAction::None
            } else {
                TouchpadScrollAction::Zoom((1.15_f32).powf(p.y.clamp(-4.0, 4.0)))
            }
        }
        ScrollDelta::Pixels(p) => {
            let dx = p.x.as_f32();
            let dy = p.y.as_f32();
            if dx.abs() < 1e-4 && dy.abs() < 1e-4 {
                return TouchpadScrollAction::None;
            }
            if ctrl_held {
                if dy.abs() < 1e-4 {
                    return TouchpadScrollAction::None;
                }
                return TouchpadScrollAction::Zoom((1.008_f32).powf(dy.clamp(-120.0, 120.0)));
            }
            if !fit_mode {
                return TouchpadScrollAction::Pan(dx, dy);
            }
            if swipe_last_at.is_some_and(|t| now.duration_since(t) > Duration::from_millis(180)) {
                *swipe_accum_x = 0.0;
            }
            *swipe_last_at = Some(now);
            if dx.abs() > dy.abs() * 1.2 {
                if swipe_cooldown_until.is_some_and(|until| now < until) {
                    return TouchpadScrollAction::None;
                }
                *swipe_accum_x += dx;
                if swipe_accum_x.abs() >= 110.0 {
                    let dir = if *swipe_accum_x < 0.0 { 1 } else { -1 };
                    *swipe_accum_x = 0.0;
                    *swipe_cooldown_until = Some(now + Duration::from_millis(260));
                    return TouchpadScrollAction::SwipeNav(dir);
                }
                TouchpadScrollAction::None
            } else if dy.abs() > dx.abs() * 1.4 {
                TouchpadScrollAction::Zoom((1.008_f32).powf(dy.clamp(-120.0, 120.0)))
            } else {
                TouchpadScrollAction::None
            }
        }
    }
}

#[cfg(test)]
mod touchpad_tests {
    use super::*;

    #[test]
    fn touchpad_scroll_zooms_pans_and_swipes_correctly() {
        let now = Instant::now();
        let mut accum = 0.0;
        let mut last = None;
        let mut cooldown = None;

        // Mouse wheel lines -> Zoom
        let wheel = classify_touchpad_scroll(
            ScrollDelta::Lines(point(0.0, 1.0)),
            false,
            true,
            &mut accum,
            &mut last,
            &mut cooldown,
            now,
        );
        assert!(matches!(wheel, TouchpadScrollAction::Zoom(f) if f > 1.1));

        // Zoomed-in pixel scroll -> 2D Pan
        let pan = classify_touchpad_scroll(
            ScrollDelta::Pixels(point(px(-18.0), px(12.0))),
            false,
            false,
            &mut accum,
            &mut last,
            &mut cooldown,
            now,
        );
        assert_eq!(pan, TouchpadScrollAction::Pan(-18.0, 12.0));

        // Ctrl + vertical pixel scroll -> smooth Zoom even when zoomed in
        let ctrl_zoom = classify_touchpad_scroll(
            ScrollDelta::Pixels(point(px(0.0), px(25.0))),
            true,
            false,
            &mut accum,
            &mut last,
            &mut cooldown,
            now,
        );
        assert!(matches!(ctrl_zoom, TouchpadScrollAction::Zoom(f) if f > 1.0));

        // Horizontal two-finger swipe in fit mode -> SwipeNav(1) then cooldown
        let s1 = classify_touchpad_scroll(
            ScrollDelta::Pixels(point(px(-70.0), px(2.0))),
            false,
            true,
            &mut accum,
            &mut last,
            &mut cooldown,
            now,
        );
        assert_eq!(s1, TouchpadScrollAction::None);
        let s2 = classify_touchpad_scroll(
            ScrollDelta::Pixels(point(px(-60.0), px(0.0))),
            false,
            true,
            &mut accum,
            &mut last,
            &mut cooldown,
            now + Duration::from_millis(20),
        );
        assert_eq!(s2, TouchpadScrollAction::SwipeNav(1));
        let s3 = classify_touchpad_scroll(
            ScrollDelta::Pixels(point(px(-150.0), px(0.0))),
            false,
            true,
            &mut accum,
            &mut last,
            &mut cooldown,
            now + Duration::from_millis(60),
        );
        assert_eq!(s3, TouchpadScrollAction::None);
    }
}
