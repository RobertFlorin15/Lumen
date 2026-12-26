use std::cmp::Ordering;
use std::collections::{BinaryHeap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use flume::{Receiver, Sender};
use lumen_core::{
    ClipboardPayload, CropRect, DecodeRequest, DesktopInterop, ExportFormat, ExportRequest,
    FolderEntry, FolderEvent, FolderSource, GenerationTracker, ImageCache, ImageDecoder,
    ImageFormat, ImageKey, LruImageCache, LumenConfig, LumenError, PixelSamplePatch,
    PrefetchPlanner, PrintOutcome, RawDecodeMode, SimilarityMatch, SortOrder, ThumbnailSize,
    TileCoord, TransformState, WallpaperOutcome, WatchHandle,
};
use lumen_decode::{LumenDecoder, render_scaled_animation_frames, smart};
use lumen_interop::{
    IpcServerGuard, LinuxDesktopInterop, LinuxFolderSource, save_config, save_theme_slug,
    sort_entries, start_ipc_listener,
};
use lumen_ui::{BackendEvent, UiCommand};
use parking_lot::{Condvar, Mutex};

/// Scheduling priority for `DecodePool` jobs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum JobPriority {
    P3Prefetch = 0,
    P2Metadata = 1,
    P1Interactive = 2,
    P0Critical = 3,
}

enum DecodeTask {
    LoadActive {
        key: ImageKey,
        nav_gen: u64,
        viewport_px: (u32, u32),
        transform: TransformState,
        high_quality: bool,
    },
    LoadCompareB {
        key: ImageKey,
        compare_gen: u64,
        viewport_px: (u32, u32),
    },
    RenderTile {
        key: ImageKey,
        nav_gen: u64,
        tile_gen: u64,
        transform: TransformState,
        coord: TileCoord,
    },
    DevelopRawFull {
        key: ImageKey,
        nav_gen: u64,
        viewport_px: (u32, u32),
        transform: TransformState,
    },
    LoadInspector {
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
        annotations: Vec<lumen_core::AnnotationItem>,
        strip_metadata: bool,
    },
    CopyImageToClipboard {
        key: ImageKey,
        transform: TransformState,
        annotations: Vec<lumen_core::AnnotationItem>,
    },
    ExportAnimationFrame {
        key: ImageKey,
        frame_index: usize,
        transform: TransformState,
    },
    DetectQr {
        key: ImageKey,
        nav_gen: u64,
        transform: TransformState,
    },
    RunOcr {
        key: ImageKey,
        transform: TransformState,
    },
    WarmNeighbor {
        key: ImageKey,
        nav_gen: u64,
        viewport_px: (u32, u32),
        send_tier1: bool,
    },
}

struct PrioritizedJob {
    priority: JobPriority,
    seq: u64,
    task: DecodeTask,
}

impl PartialEq for PrioritizedJob {
    fn eq(&self, other: &Self) -> bool {
        self.priority == other.priority && self.seq == other.seq
    }
}

impl Eq for PrioritizedJob {}

impl PartialOrd for PrioritizedJob {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for PrioritizedJob {
    fn cmp(&self, other: &Self) -> Ordering {
        self.priority
            .cmp(&other.priority)
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

const MAX_CONCURRENT_PREFETCH: usize = 2;

struct QueueState {
    heap: BinaryHeap<PrioritizedJob>,
    seq: u64,
    in_flight_prefetch: usize,
    shutdown: bool,
}

struct PrefetchSlotGuard<'a> {
    shared: &'a (Mutex<QueueState>, Condvar),
}

impl Drop for PrefetchSlotGuard<'_> {
    fn drop(&mut self) {
        let (lock, cvar) = self.shared;
        let mut guard = lock.lock();
        guard.in_flight_prefetch = guard.in_flight_prefetch.saturating_sub(1);
        cvar.notify_one();
    }
}

struct DecodePool {
    state: Arc<(Mutex<QueueState>, Condvar)>,
    workers: Vec<thread::JoinHandle<()>>,
}

impl DecodePool {
    fn start(
        cache: Arc<LruImageCache>,
        generations: Arc<GenerationTracker>,
        event_tx: Sender<BackendEvent>,
    ) -> Self {
        let num_workers = thread::available_parallelism()
            .map(|n| (n.get() / 4).clamp(2, 4))
            .unwrap_or(2);

        let state = Arc::new((
            Mutex::new(QueueState {
                heap: BinaryHeap::new(),
                seq: 0,
                in_flight_prefetch: 0,
                shutdown: false,
            }),
            Condvar::new(),
        ));

        let mut workers = Vec::with_capacity(num_workers);
        for i in 0..num_workers {
            let shared = Arc::clone(&state);
            let cache = Arc::clone(&cache);
            let generations = Arc::clone(&generations);
            let event_tx = event_tx.clone();
            let handle = thread::Builder::new()
                .name(format!("lumen-decode-{i}"))
                .spawn(move || {
                    let decoder = LumenDecoder::new();
                    let interop = LinuxDesktopInterop::new();
                    loop {
                        let (task, is_prefetch) = {
                            let (lock, cvar) = &*shared;
                            let mut guard = lock.lock();
                            loop {
                                if guard.shutdown {
                                    return;
                                }
                                if let Some(top) = guard.heap.peek() {
                                    if top.priority == JobPriority::P3Prefetch
                                        && guard.in_flight_prefetch >= MAX_CONCURRENT_PREFETCH
                                    {
                                        cvar.wait(&mut guard);
                                        continue;
                                    }
                                    if let Some(job) = guard.heap.pop() {
                                        let is_pf = job.priority == JobPriority::P3Prefetch;
                                        if is_pf {
                                            guard.in_flight_prefetch += 1;
                                        }
                                        break (job.task, is_pf);
                                    }
                                }
                                cvar.wait(&mut guard);
                            }
                        };
                        let _pf_guard = is_prefetch.then_some(PrefetchSlotGuard {
                            shared: &shared,
                        });
                        Self::execute_task(&decoder, &interop, &cache, &generations, &event_tx, task);
                    }
                })
                .expect("failed to spawn decode worker thread");
            workers.push(handle);
        }

        Self { state, workers }
    }

    fn submit(&self, priority: JobPriority, task: DecodeTask) {
        let (lock, cvar) = &*self.state;
        let mut guard = lock.lock();
        if guard.shutdown {
            return;
        }
        guard.seq += 1;
        let seq = guard.seq;
        guard.heap.push(PrioritizedJob {
            priority,
            seq,
            task,
        });
        cvar.notify_one();
    }

    fn execute_task(
        decoder: &LumenDecoder,
        interop: &LinuxDesktopInterop,
        cache: &LruImageCache,
        generations: &Arc<GenerationTracker>,
        event_tx: &Sender<BackendEvent>,
        task: DecodeTask,
    ) {
        match task {
            DecodeTask::LoadActive {
                key,
                nav_gen,
                viewport_px,
                transform,
                high_quality,
            } => {
                if generations.is_shutdown() || generations.current_nav() != nav_gen {
                    return;
                }
                let asset = if let Some(cached) = cache.get(&key) {
                    cached
                } else {
                    let cancel = generations.token_for_nav(nav_gen);
                    let req = DecodeRequest::fast_viewport(key.clone(), viewport_px);
                    match decoder.decode(&req, &cancel) {
                        Ok(decoded) => {
                            if cancel.is_cancelled() {
                                return;
                            }
                            let arc = Arc::new(decoded);
                            cache.set_pinned([key.clone()]);
                            cache.insert(key.clone(), Arc::clone(&arc));
                            arc
                        }
                        Err(LumenError::Cancelled) => return,
                        Err(err) => {
                            if !cancel.is_cancelled() {
                                let _ = event_tx.send(BackendEvent::DecodeFailed {
                                    key,
                                    nav_gen,
                                    message: err.to_string(),
                                });
                            }
                            return;
                        }
                    }
                };

                if generations.current_nav() != nav_gen {
                    return;
                }

                let animation_frames = if let Some(seq) = asset.source.animation_frames()
                    && seq.len() > 1
                {
                    render_scaled_animation_frames(
                        seq,
                        viewport_px.0,
                        viewport_px.1,
                        transform,
                        high_quality,
                    )
                    .ok()
                } else {
                    None
                };

                let (nw, nh) = asset.source.native_size();
                let (fit_w, fit_h) = fit_within_bounds(nw, nh, viewport_px.0, viewport_px.1);
                let frame = if let Some(first) = animation_frames.as_ref().and_then(|s| s.first()) {
                    first.clone()
                } else if transform.is_identity()
                    && let Some(init) = &asset.initial_frame
                    && init.width >= fit_w.saturating_mul(9) / 10
                    && init.height >= fit_h.saturating_mul(9) / 10
                {
                    init.clone()
                } else {
                    match asset.source.render_viewport_frame(
                        viewport_px.0,
                        viewport_px.1,
                        transform,
                        high_quality,
                    ) {
                        Ok(f) => {
                            cache.refresh_usage(&key);
                            f
                        }
                        Err(err) => {
                            let _ = event_tx.send(BackendEvent::DecodeFailed {
                                key,
                                nav_gen,
                                message: err.to_string(),
                            });
                            return;
                        }
                    }
                };

                if generations.current_nav() != nav_gen {
                    return;
                }

                let _ = event_tx.send(BackendEvent::FrameReady {
                    key,
                    nav_gen,
                    frame,
                    native_size: asset.source.native_size(),
                    format: asset.info.format,
                    has_alpha: asset.info.has_alpha,
                    transform,
                    is_vector: asset.source.is_vector(),
                    is_raw_preview: asset.info.is_raw_preview_available,
                    color_space: asset.info.color_space.clone(),
                    animation_frames,
                });
            }
            DecodeTask::LoadCompareB {
                key,
                compare_gen,
                viewport_px,
            } => {
                if generations.is_shutdown() || generations.current_compare() != compare_gen {
                    return;
                }
                let asset = if let Some(cached) = cache.get(&key) {
                    cached
                } else {
                    let cancel = GenerationTracker::never_cancelled();
                    let req = DecodeRequest::fast_viewport(key.clone(), viewport_px);
                    match decoder.decode(&req, &cancel) {
                        Ok(decoded) => {
                            let arc = Arc::new(decoded);
                            cache.insert(key.clone(), Arc::clone(&arc));
                            arc
                        }
                        Err(err) => {
                            let _ = event_tx.send(BackendEvent::ToastError(format!(
                                "Compare load failed: {err}"
                            )));
                            return;
                        }
                    }
                };
                if generations.current_compare() != compare_gen {
                    return;
                }
                let frame = asset.initial_frame.clone().or_else(|| {
                    asset
                        .source
                        .render_viewport_frame(
                            viewport_px.0,
                            viewport_px.1,
                            TransformState::default(),
                            true,
                        )
                        .ok()
                });
                if let Some(frame) = frame {
                    let _ = event_tx.send(BackendEvent::CompareFrameReady {
                        key,
                        compare_gen,
                        frame,
                        native_size: asset.source.native_size(),
                        format: asset.info.format,
                        has_alpha: asset.info.has_alpha,
                        is_vector: asset.source.is_vector(),
                        color_space: asset.info.color_space.clone(),
                    });
                }
            }
            DecodeTask::RenderTile {
                key,
                nav_gen,
                tile_gen,
                transform,
                coord,
            } => {
                if generations.is_shutdown()
                    || generations.current_nav() != nav_gen
                    || generations.current_tile() != tile_gen
                {
                    return;
                }
                let Some(asset) = cache.get(&key) else {
                    return;
                };
                let Ok(frame) = asset.source.render_tile_transformed(coord, transform) else {
                    return;
                };
                cache.refresh_usage(&key);
                if generations.current_nav() != nav_gen || generations.current_tile() != tile_gen {
                    return;
                }
                let _ = event_tx.send(BackendEvent::TileReady {
                    key,
                    nav_gen,
                    tile_gen,
                    transform,
                    coord,
                    frame,
                });
            }
            DecodeTask::DevelopRawFull {
                key,
                nav_gen,
                viewport_px,
                transform,
            } => {
                if generations.is_shutdown() || generations.current_nav() != nav_gen {
                    return;
                }
                let cancel = generations.token_for_nav(nav_gen);
                let req = DecodeRequest {
                    key: key.clone(),
                    target_viewport_px: Some(viewport_px),
                    raw_mode: RawDecodeMode::FullDemosaic,
                    apply_icc_to_srgb: true,
                    apply_exif_orientation: true,
                };
                let decoded = match decoder.decode(&req, &cancel) {
                    Ok(d) => d,
                    Err(LumenError::Cancelled) => return,
                    Err(err) => {
                        let _ = event_tx.send(BackendEvent::ToastError(format!(
                            "RAW develop failed: {err}"
                        )));
                        return;
                    }
                };
                if cancel.is_cancelled() {
                    return;
                }
                let arc = Arc::new(decoded);
                cache.set_pinned([key.clone()]);
                cache.insert(key.clone(), Arc::clone(&arc));

                let frame = if transform.is_identity()
                    && let Some(init) = &arc.initial_frame
                {
                    init.clone()
                } else {
                    match arc.source.render_viewport_frame(
                        viewport_px.0,
                        viewport_px.1,
                        transform,
                        true,
                    ) {
                        Ok(f) => f,
                        Err(_) => return,
                    }
                };
                if generations.current_nav() != nav_gen {
                    return;
                }
                let _ = event_tx.send(BackendEvent::FrameReady {
                    key,
                    nav_gen,
                    frame,
                    native_size: arc.source.native_size(),
                    format: arc.info.format,
                    has_alpha: arc.info.has_alpha,
                    transform,
                    is_vector: false,
                    is_raw_preview: false,
                    color_space: arc.info.color_space.clone(),
                    animation_frames: None,
                });
            }
            DecodeTask::LoadInspector { key, nav_gen } => {
                if generations.is_shutdown() || generations.current_nav() != nav_gen {
                    return;
                }
                let exif = decoder.extract_exif(&key.path).unwrap_or_default();
                let histogram = if let Some(asset) = cache.get(&key) {
                    decoder.compute_histogram(asset.source.as_ref())
                } else {
                    let cancel = generations.token_for_nav(nav_gen);
                    let req = DecodeRequest::fast_viewport(key.clone(), (1024, 1024));
                    decoder
                        .decode(&req, &cancel)
                        .map(|a| decoder.compute_histogram(a.source.as_ref()))
                        .unwrap_or_default()
                };
                if generations.current_nav() != nav_gen {
                    return;
                }
                let _ = event_tx.send(BackendEvent::InspectorReady {
                    key,
                    nav_gen,
                    exif: Box::new(exif),
                    histogram: Box::new(histogram),
                });
            }
            DecodeTask::SamplePixels {
                key,
                nav_gen,
                sample_gen,
                center_x,
                center_y,
                side,
                transform,
            } => {
                if generations.is_shutdown()
                    || generations.current_nav() != nav_gen
                    || generations.current_sample() != sample_gen
                {
                    return;
                }
                let Some(asset) = cache.get(&key) else {
                    return;
                };
                let half = (side / 2) as i32;
                let Some(pixels) = asset.source.sample_region_transformed(
                    center_x as i32 - half,
                    center_y as i32 - half,
                    side,
                    side,
                    transform,
                ) else {
                    return;
                };
                cache.refresh_usage(&key);
                let center_idx = (half as usize) * (side as usize) + (half as usize);
                let center_rgba = pixels.get(center_idx).copied().unwrap_or([0, 0, 0, 0]);
                if generations.current_sample() != sample_gen {
                    return;
                }
                let _ = event_tx.send(BackendEvent::PixelSampleReady {
                    key,
                    nav_gen,
                    sample_gen,
                    patch: PixelSamplePatch {
                        center_x,
                        center_y,
                        side,
                        pixels,
                        center_rgba,
                    },
                });
            }
            DecodeTask::ExportCrop {
                key,
                format,
                quality,
                crop,
                transform,
                annotations,
                strip_metadata,
            } => {
                let asset = if let Some(cached) = cache.get(&key) {
                    cached
                } else {
                    let cancel = GenerationTracker::never_cancelled();
                    let req = DecodeRequest {
                        key: key.clone(),
                        target_viewport_px: None,
                        raw_mode: RawDecodeMode::FullDemosaic,
                        apply_icc_to_srgb: true,
                        apply_exif_orientation: true,
                    };
                    match decoder.decode(&req, &cancel) {
                        Ok(d) => Arc::new(d),
                        Err(e) => {
                            let _ = event_tx
                                .send(BackendEvent::ToastError(format!("Export failed: {e}")));
                            return;
                        }
                    }
                };
                let output_path =
                    LumenDecoder::non_destructive_export_path(&key.path, format, crop.is_some());
                let req = ExportRequest {
                    output_path: output_path.clone(),
                    format,
                    quality,
                    crop,
                    transform,
                    annotations,
                    strip_metadata,
                };
                match decoder.export_crop(asset.source.as_ref(), &req) {
                    Ok(()) => {
                        cache.refresh_usage(&key);
                        let _ = event_tx.send(BackendEvent::ExportCompleted { output_path });
                    }
                    Err(e) => {
                        let _ =
                            event_tx.send(BackendEvent::ToastError(format!("Export failed: {e}")));
                    }
                }
            }
            DecodeTask::CopyImageToClipboard {
                key,
                transform,
                annotations,
            } => {
                let asset = if let Some(cached) = cache.get(&key) {
                    cached
                } else {
                    let cancel = GenerationTracker::never_cancelled();
                    let req = DecodeRequest {
                        key: key.clone(),
                        target_viewport_px: None,
                        raw_mode: RawDecodeMode::FastEmbeddedPreview,
                        apply_icc_to_srgb: true,
                        apply_exif_orientation: true,
                    };
                    match decoder.decode(&req, &cancel) {
                        Ok(d) => Arc::new(d),
                        Err(e) => {
                            let _ = event_tx
                                .send(BackendEvent::ToastError(format!("Copy failed: {e}")));
                            return;
                        }
                    }
                };
                match decoder.encode_png_bytes(asset.source.as_ref(), transform, &annotations) {
                    Ok(png) => match interop.copy_to_clipboard(ClipboardPayload::PngBytes(png)) {
                        Ok(()) => {
                            let _ = event_tx.send(BackendEvent::ToastInfo(
                                "Copied image to clipboard".into(),
                            ));
                        }
                        Err(e) => {
                            let _ = event_tx.send(BackendEvent::ToastError(e.to_string()));
                        }
                    },
                    Err(e) => {
                        let _ =
                            event_tx.send(BackendEvent::ToastError(format!("Copy failed: {e}")));
                    }
                }
            }
            DecodeTask::ExportAnimationFrame {
                key,
                frame_index,
                transform,
            } => {
                let asset = if let Some(cached) = cache.get(&key) {
                    cached
                } else {
                    let cancel = GenerationTracker::never_cancelled();
                    let req = DecodeRequest {
                        key: key.clone(),
                        target_viewport_px: None,
                        raw_mode: RawDecodeMode::FullDemosaic,
                        apply_icc_to_srgb: true,
                        apply_exif_orientation: true,
                    };
                    match decoder.decode(&req, &cancel) {
                        Ok(d) => Arc::new(d),
                        Err(e) => {
                            let _ = event_tx
                                .send(BackendEvent::ToastError(format!("Frame export failed: {e}")));
                            return;
                        }
                    }
                };
                match decoder.export_animation_frame(
                    asset.source.as_ref(),
                    frame_index,
                    transform,
                    &key.path,
                ) {
                    Ok(output_path) => {
                        cache.refresh_usage(&key);
                        let _ = event_tx.send(BackendEvent::ExportCompleted { output_path });
                    }
                    Err(e) => {
                        let _ = event_tx
                            .send(BackendEvent::ToastError(format!("Frame export failed: {e}")));
                    }
                }
            }
            DecodeTask::DetectQr {
                key,
                nav_gen,
                transform,
            } => {
                if generations.is_shutdown() || generations.current_nav() != nav_gen {
                    return;
                }
                let Some(asset) = cache.get(&key) else {
                    return;
                };
                let payloads = smart::detect_qr_for_source(asset.source.as_ref(), transform);
                if generations.current_nav() != nav_gen {
                    return;
                }
                let _ = event_tx.send(BackendEvent::QrDetected {
                    key,
                    nav_gen,
                    payloads,
                });
            }
            DecodeTask::RunOcr { key, transform } => {
                let asset = if let Some(cached) = cache.get(&key) {
                    cached
                } else {
                    let cancel = GenerationTracker::never_cancelled();
                    let req = DecodeRequest {
                        key: key.clone(),
                        target_viewport_px: None,
                        raw_mode: RawDecodeMode::FastEmbeddedPreview,
                        apply_icc_to_srgb: true,
                        apply_exif_orientation: true,
                    };
                    match decoder.decode(&req, &cancel) {
                        Ok(d) => Arc::new(d),
                        Err(e) => {
                            let _ = event_tx
                                .send(BackendEvent::ToastError(format!("OCR decode failed: {e}")));
                            return;
                        }
                    }
                };
                match decoder.encode_png_bytes(asset.source.as_ref(), transform, &[]) {
                    Ok(png) => match interop.run_local_ocr(&png) {
                        Ok(text) => {
                            let _ = event_tx.send(BackendEvent::OcrCompleted { key, text });
                        }
                        Err(e) => {
                            let _ = event_tx.send(BackendEvent::ToastError(e.to_string()));
                        }
                    },
                    Err(e) => {
                        let _ = event_tx
                            .send(BackendEvent::ToastError(format!("OCR render failed: {e}")));
                    }
                }
            }
            DecodeTask::WarmNeighbor {
                key,
                nav_gen,
                viewport_px,
                send_tier1,
            } => {
                if generations.is_shutdown() || generations.current_nav() != nav_gen {
                    return;
                }
                let asset = if let Some(cached) = cache.get(&key) {
                    cached
                } else {
                    let cancel = generations.token_for_nav(nav_gen);
                    let req = DecodeRequest::fast_viewport(key.clone(), viewport_px);
                    match decoder.decode(&req, &cancel) {
                        Ok(decoded) => {
                            if cancel.is_cancelled() {
                                return;
                            }
                            let arc = Arc::new(decoded);
                            cache.insert(key.clone(), Arc::clone(&arc));
                            arc
                        }
                        Err(_) => return,
                    }
                };

                if !send_tier1 || generations.current_nav() != nav_gen {
                    return;
                }
                let frame = asset.initial_frame.clone().or_else(|| {
                    asset
                        .source
                        .render_viewport_frame(
                            viewport_px.0,
                            viewport_px.1,
                            TransformState::default(),
                            true,
                        )
                        .ok()
                });
                if let Some(frame) = frame
                    && generations.current_nav() == nav_gen
                {
                    let _ = event_tx.send(BackendEvent::NeighborWarmed {
                        key,
                        frame,
                        native_size: asset.source.native_size(),
                        format: asset.info.format,
                        has_alpha: asset.info.has_alpha,
                        transform: TransformState::default(),
                        is_vector: asset.source.is_vector(),
                        is_raw_preview: asset.info.is_raw_preview_available,
                        color_space: asset.info.color_space.clone(),
                    });
                }
            }
        }
    }
}

impl Drop for DecodePool {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.state;
            let mut guard = lock.lock();
            guard.shutdown = true;
            cvar.notify_all();
        }
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

struct ThumbQueueState {
    jobs: VecDeque<(FolderEntry, ThumbnailSize)>,
    shutdown: bool,
}

/// Isolated 2-thread thumbnail pool so filmstrip scrolling never starves `DecodePool`.
struct ThumbPool {
    state: Arc<(Mutex<ThumbQueueState>, Condvar)>,
    workers: Vec<thread::JoinHandle<()>>,
}

impl ThumbPool {
    fn start(generations: Arc<GenerationTracker>, event_tx: Sender<BackendEvent>) -> Self {
        let state = Arc::new((
            Mutex::new(ThumbQueueState {
                jobs: VecDeque::new(),
                shutdown: false,
            }),
            Condvar::new(),
        ));

        let mut workers = Vec::with_capacity(2);
        for i in 0..2 {
            let shared = Arc::clone(&state);
            let generations = Arc::clone(&generations);
            let event_tx = event_tx.clone();
            let handle = thread::Builder::new()
                .name(format!("lumen-thumb-{i}"))
                .spawn(move || {
                    let decoder = LumenDecoder::new();
                    let interop = LinuxDesktopInterop::new();
                    loop {
                        let (entry, size) = {
                            let (lock, cvar) = &*shared;
                            let mut guard = lock.lock();
                            loop {
                                if guard.shutdown {
                                    return;
                                }
                                if let Some(job) = guard.jobs.pop_front() {
                                    break job;
                                }
                                cvar.wait(&mut guard);
                            }
                        };
                        if generations.is_shutdown() {
                            return;
                        }
                        let key = entry.image_key();
                        if let Some(frame) = interop.read_cached_thumbnail(&key, size) {
                            let _ = event_tx.send(BackendEvent::ThumbnailReady { key, frame });
                            continue;
                        }
                        let cancel = GenerationTracker::never_cancelled();
                        if let Ok(frame) =
                            decoder.decode_thumbnail(&entry.path, size.max_edge_px(), &cancel)
                        {
                            let _ = interop.write_cached_thumbnail(&key, size, &frame);
                            let _ = event_tx.send(BackendEvent::ThumbnailReady { key, frame });
                        }
                    }
                })
                .expect("failed to spawn thumbnail worker thread");
            workers.push(handle);
        }

        Self { state, workers }
    }

    fn replace_batch(&self, entries: Vec<FolderEntry>, size: ThumbnailSize) {
        let (lock, cvar) = &*self.state;
        let mut guard = lock.lock();
        if guard.shutdown {
            return;
        }
        guard.jobs.clear();
        for entry in entries {
            guard.jobs.push_back((entry, size));
        }
        cvar.notify_all();
    }
}

impl Drop for ThumbPool {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.state;
            let mut guard = lock.lock();
            guard.shutdown = true;
            guard.jobs.clear();
            cvar.notify_all();
        }
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

/// Fast-start backend coordinator tying together `DecodePool`, isolated `ThumbPool`,
/// `LruImageCache`, `LinuxFolderSource` (`inotify`), and `LinuxDesktopInterop`.
pub struct Orchestrator {
    generations: Arc<GenerationTracker>,
    _pool: Arc<DecodePool>,
    _coord_handle: Option<thread::JoinHandle<()>>,
}

impl Orchestrator {
    pub fn start(
        initial_targets: Vec<PathBuf>,
        config: LumenConfig,
        initial_viewport_px: (u32, u32),
        enable_ipc: bool,
        event_tx: Sender<BackendEvent>,
        cmd_tx: Sender<UiCommand>,
        cmd_rx: Receiver<UiCommand>,
    ) -> Self {
        let ram_budget = config.ram_budget_mib.clamp(64, 4096) * 1024 * 1024;
        let cache = Arc::new(LruImageCache::new(ram_budget));
        let generations = Arc::new(GenerationTracker::new());
        let initial_nav = generations.next_nav();
        let pool = Arc::new(DecodePool::start(
            Arc::clone(&cache),
            Arc::clone(&generations),
            event_tx.clone(),
        ));

        let (target_dir, initial_file, explicit_files) = split_target_paths(initial_targets);

        // Cold-start optimization: kick off P0 decode IMMEDIATELY before scanning folder or creating UI!
        if let Some(ref file) = initial_file {
            let key = key_for_path(file);
            pool.submit(
                JobPriority::P0Critical,
                DecodeTask::LoadActive {
                    key,
                    nav_gen: initial_nav,
                    viewport_px: initial_viewport_px,
                    transform: TransformState::default(),
                    high_quality: true,
                },
            );
        }

        let pool_for_coord = Arc::clone(&pool);
        let gen_for_coord = Arc::clone(&generations);
        let coord_handle = thread::Builder::new()
            .name("lumen-coordinator".into())
            .spawn(move || {
                run_coordinator(
                    target_dir,
                    initial_file,
                    explicit_files,
                    config.sort_order,
                    initial_viewport_px,
                    initial_nav,
                    enable_ipc,
                    pool_for_coord,
                    cache,
                    gen_for_coord,
                    event_tx,
                    cmd_tx,
                    cmd_rx,
                );
            })
            .expect("failed to spawn coordinator thread");

        Self {
            generations,
            _pool: pool,
            _coord_handle: Some(coord_handle),
        }
    }
}

impl Drop for Orchestrator {
    fn drop(&mut self) {
        self.generations.shutdown();
    }
}

fn split_target_path(target: Option<PathBuf>) -> (Option<PathBuf>, Option<PathBuf>) {
    let resolved = target.map(|p| fs::canonicalize(&p).unwrap_or(p));
    match resolved {
        Some(path) if path.is_dir() => (Some(path), None),
        Some(path) if path.is_file() => (path.parent().map(Path::to_path_buf), Some(path)),
        Some(path) => (path.parent().map(Path::to_path_buf), Some(path)),
        None => (None, None),
    }
}

fn split_target_paths(
    targets: Vec<PathBuf>,
) -> (Option<PathBuf>, Option<PathBuf>, Option<Vec<PathBuf>>) {
    if targets.len() >= 2 {
        let resolved: Vec<PathBuf> = targets
            .into_iter()
            .map(|p| fs::canonicalize(&p).unwrap_or(p))
            .collect();
        let first = resolved.first().cloned();
        (None, first, Some(resolved))
    } else {
        let (dir, file) = split_target_path(targets.into_iter().next());
        (dir, file, None)
    }
}

fn build_explicit_entries(paths: &[PathBuf]) -> Vec<FolderEntry> {
    let mut out = Vec::with_capacity(paths.len());
    for p in paths {
        let resolved = fs::canonicalize(p).unwrap_or_else(|_| p.clone());
        let Ok(meta) = fs::metadata(&resolved) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Some(ext) = resolved.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !ImageFormat::is_supported_extension(ext) {
            continue;
        }
        let file_name = resolved
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        out.push(FolderEntry {
            path: resolved,
            file_name,
            modified: meta.modified().ok(),
            byte_len: meta.len(),
        });
    }
    out
}

enum CoordMsg {
    Ui(UiCommand),
    FsChanged,
}

#[allow(clippy::too_many_arguments)]
fn run_coordinator(
    mut target_dir: Option<PathBuf>,
    initial_file: Option<PathBuf>,
    mut explicit_files: Option<Vec<PathBuf>>,
    mut current_sort: SortOrder,
    initial_viewport_px: (u32, u32),
    initial_nav: u64,
    enable_ipc: bool,
    pool: Arc<DecodePool>,
    cache: Arc<LruImageCache>,
    generations: Arc<GenerationTracker>,
    event_tx: Sender<BackendEvent>,
    cmd_tx: Sender<UiCommand>,
    cmd_rx: Receiver<UiCommand>,
) {
    let folder_source = LinuxFolderSource::new();
    let interop = LinuxDesktopInterop::new();
    let (fs_tx, fs_rx) = flume::unbounded::<()>();

    let mut thumb_pool: Option<ThumbPool> = None;
    let mut entries: Vec<FolderEntry> = Vec::new();
    let mut active_index: Option<usize> = None;
    let mut compare_key: Option<ImageKey> = None;
    let mut last_dir = 1_i32;
    let mut active_viewport = initial_viewport_px;
    let mut _watch_handle: Option<WatchHandle> = None;
    let mut _portal_handle: Option<WatchHandle> = None;
    let mut _ipc_guard: Option<IpcServerGuard> = None;
    let mut deferred_started = false;

    let bind_directory = |dir: &Path,
                          focus_file: Option<&Path>,
                          sort: SortOrder,
                          nav_gen: u64,
                          submit_first: bool,
                          dir_hint: i32,
                          vp: (u32, u32),
                          entries: &mut Vec<FolderEntry>,
                          active_index: &mut Option<usize>,
                          watch_handle: &mut Option<WatchHandle>| {
        if let Ok(list) = folder_source.list_directory(dir, sort) {
            *active_index = match focus_file {
                Some(f) => list.iter().position(|e| e.path == f),
                None => (!list.is_empty()).then_some(0),
            };
            *entries = list;
            let _ = event_tx.send(BackendEvent::FolderLoaded {
                entries: entries.clone(),
                active_index: *active_index,
            });
            if submit_first
                && let Some(idx) = *active_index
                && let Some(entry) = entries.get(idx)
            {
                pool.submit(
                    JobPriority::P0Critical,
                    DecodeTask::LoadActive {
                        key: entry.image_key(),
                        nav_gen,
                        viewport_px: vp,
                        transform: TransformState::default(),
                        high_quality: true,
                    },
                );
            }
            if let Some(idx) = *active_index {
                schedule_prefetch(&pool, entries, idx, nav_gen, dir_hint, vp);
            }
        }
        let fs_tx_cb = fs_tx.clone();
        *watch_handle = folder_source
            .watch_directory(
                dir,
                Box::new(move |FolderEvent::Changed| {
                    let _ = fs_tx_cb.send(());
                }),
            )
            .ok();
    };

    let bind_explicit = |paths: &[PathBuf],
                         nav_gen: u64,
                         submit_first: bool,
                         dir_hint: i32,
                         vp: (u32, u32),
                         entries: &mut Vec<FolderEntry>,
                         active_index: &mut Option<usize>,
                         watch_handle: &mut Option<WatchHandle>| {
        *watch_handle = None;
        let list = build_explicit_entries(paths);
        *active_index = (!list.is_empty()).then_some(0);
        *entries = list;
        let _ = event_tx.send(BackendEvent::FolderLoaded {
            entries: entries.clone(),
            active_index: *active_index,
        });
        if submit_first
            && let Some(idx) = *active_index
            && let Some(entry) = entries.get(idx)
        {
            pool.submit(
                JobPriority::P0Critical,
                DecodeTask::LoadActive {
                    key: entry.image_key(),
                    nav_gen,
                    viewport_px: vp,
                    transform: TransformState::default(),
                    high_quality: true,
                },
            );
        }
        if let Some(idx) = *active_index {
            schedule_prefetch(&pool, entries, idx, nav_gen, dir_hint, vp);
        }
    };

    let subscribe_portal = |portal_handle: &mut Option<WatchHandle>,
                            ipc_guard: &mut Option<IpcServerGuard>| {
        if portal_handle.is_none() {
            let portal_tx = event_tx.clone();
            *portal_handle = interop
                .subscribe_portal_appearance(Box::new(move |appearance| {
                    let _ = portal_tx.send(BackendEvent::PortalAppearanceChanged(appearance));
                }))
                .ok();
        }
        if enable_ipc && ipc_guard.is_none() {
            let ipc_tx = event_tx.clone();
            *ipc_guard = start_ipc_listener(Box::new(move |req| {
                let _ = ipc_tx.send(BackendEvent::ExternalOpenRequested {
                    paths: req.paths,
                    start_compare: req.start_compare,
                });
            }))
            .ok();
        }
    };

    let start_deferred = |deferred_started: &mut bool,
                          portal_handle: &mut Option<WatchHandle>,
                          ipc_guard: &mut Option<IpcServerGuard>,
                          entries: &mut Vec<FolderEntry>,
                          active_index: &mut Option<usize>,
                          watch_handle: &mut Option<WatchHandle>,
                          dir: Option<&Path>,
                          focus_file: Option<&Path>,
                          explicit: Option<&[PathBuf]>,
                          sort: SortOrder,
                          dir_hint: i32,
                          vp: (u32, u32)| {
        if *deferred_started {
            return;
        }
        *deferred_started = true;
        subscribe_portal(portal_handle, ipc_guard);
        if let Some(paths) = explicit {
            bind_explicit(
                paths,
                initial_nav,
                focus_file.is_none(),
                dir_hint,
                vp,
                entries,
                active_index,
                watch_handle,
            );
        } else if let Some(dir) = dir {
            bind_directory(
                dir,
                focus_file,
                sort,
                initial_nav,
                focus_file.is_none(),
                dir_hint,
                vp,
                entries,
                active_index,
                watch_handle,
            );
        }
    };

    // Only run directory scan, prefetch, and portal subscription immediately when there is
    // no initial file frame to present first.
    if initial_file.is_none() {
        start_deferred(
            &mut deferred_started,
            &mut _portal_handle,
            &mut _ipc_guard,
            &mut entries,
            &mut active_index,
            &mut _watch_handle,
            target_dir.as_deref(),
            initial_file.as_deref(),
            explicit_files.as_deref(),
            current_sort,
            last_dir,
            active_viewport,
        );
    }

    loop {
        let msg = flume::Selector::new()
            .recv(&cmd_rx, |r| r.ok().map(CoordMsg::Ui))
            .recv(&fs_rx, |r| r.ok().map(|_| CoordMsg::FsChanged))
            .wait();

        let Some(msg) = msg else {
            break;
        };

        match msg {
            CoordMsg::Ui(UiCommand::FirstFramePresented) => {
                start_deferred(
                    &mut deferred_started,
                    &mut _portal_handle,
                    &mut _ipc_guard,
                    &mut entries,
                    &mut active_index,
                    &mut _watch_handle,
                    target_dir.as_deref(),
                    initial_file.as_deref(),
                    explicit_files.as_deref(),
                    current_sort,
                    last_dir,
                    active_viewport,
                );
            }
            CoordMsg::Ui(UiCommand::OpenPath(path)) => {
                if !deferred_started {
                    deferred_started = true;
                    subscribe_portal(&mut _portal_handle, &mut _ipc_guard);
                }
                explicit_files = None;
                let (new_dir, new_file) = split_target_path(Some(path));
                target_dir = new_dir.clone();
                compare_key = None;
                let new_gen = generations.next_nav();
                if let Some(ref file) = new_file {
                    let key = key_for_path(file);
                    cache.set_pinned([key.clone()]);
                    pool.submit(
                        JobPriority::P0Critical,
                        DecodeTask::LoadActive {
                            key,
                            nav_gen: new_gen,
                            viewport_px: active_viewport,
                            transform: TransformState::default(),
                            high_quality: true,
                        },
                    );
                }
                if let Some(ref dir) = new_dir {
                    bind_directory(
                        dir,
                        new_file.as_deref(),
                        current_sort,
                        new_gen,
                        new_file.is_none(),
                        last_dir,
                        active_viewport,
                        &mut entries,
                        &mut active_index,
                        &mut _watch_handle,
                    );
                }
            }
            CoordMsg::Ui(UiCommand::OpenPaths(paths)) => {
                if paths.is_empty() {
                    continue;
                }
                if paths.len() == 1 {
                    let _ = cmd_tx.send(UiCommand::OpenPath(paths[0].clone()));
                    continue;
                }
                if !deferred_started {
                    deferred_started = true;
                    subscribe_portal(&mut _portal_handle, &mut _ipc_guard);
                }
                target_dir = None;
                explicit_files = Some(paths.clone());
                compare_key = None;
                let new_gen = generations.next_nav();
                bind_explicit(
                    &paths,
                    new_gen,
                    true,
                    last_dir,
                    active_viewport,
                    &mut entries,
                    &mut active_index,
                    &mut _watch_handle,
                );
            }
            CoordMsg::Ui(UiCommand::OpenFileDialog { initial_dir }) => {
                let cmd_tx_c = cmd_tx.clone();
                let event_tx_c = event_tx.clone();
                let _ = thread::Builder::new()
                    .name("lumen-chooser".into())
                    .spawn(move || {
                        let interop = LinuxDesktopInterop::new();
                        match interop.open_file_dialog("Open Images", initial_dir.as_deref()) {
                            Ok(paths) if !paths.is_empty() => {
                                let _ = cmd_tx_c.send(UiCommand::OpenPaths(paths));
                            }
                            Ok(_) => {}
                            Err(e) => {
                                let _ = event_tx_c
                                    .send(BackendEvent::ToastError(format!("Open failed: {e}")));
                            }
                        }
                    });
            }
            CoordMsg::Ui(UiCommand::SaveImageAs {
                key,
                format,
                quality,
                crop,
                transform,
                annotations,
                strip_metadata,
            }) => {
                let cache = Arc::clone(&cache);
                let event_tx_c = event_tx.clone();
                let _ = thread::Builder::new()
                    .name("lumen-save-as".into())
                    .spawn(move || {
                        let interop = LinuxDesktopInterop::new();
                        let suggested = key
                            .path
                            .file_stem()
                            .map(|s| format!("{}-edited.{}", s.to_string_lossy(), format.extension()))
                            .unwrap_or_else(|| format!("image.{}", format.extension()));
                        let initial_dir = key.path.parent();
                        let dest = match interop.save_file_dialog(
                            "Save Image As",
                            &suggested,
                            initial_dir,
                        ) {
                            Ok(Some(p)) => p,
                            Ok(None) => return,
                            Err(e) => {
                                let _ = event_tx_c
                                    .send(BackendEvent::ToastError(format!("Save failed: {e}")));
                                return;
                            }
                        };
                        let out_fmt = ExportFormat::from_path(&dest).unwrap_or(format);
                        let decoder = LumenDecoder::new();
                        let asset = if let Some(cached) = cache.get(&key) {
                            cached
                        } else {
                            let cancel = GenerationTracker::never_cancelled();
                            let req = DecodeRequest {
                                key: key.clone(),
                                target_viewport_px: None,
                                raw_mode: RawDecodeMode::FullDemosaic,
                                apply_icc_to_srgb: true,
                                apply_exif_orientation: true,
                            };
                            match decoder.decode(&req, &cancel) {
                                Ok(d) => Arc::new(d),
                                Err(e) => {
                                    let _ = event_tx_c.send(BackendEvent::ToastError(format!(
                                        "Save failed: {e}"
                                    )));
                                    return;
                                }
                            }
                        };
                        let req = ExportRequest {
                            output_path: dest.clone(),
                            format: out_fmt,
                            quality,
                            crop,
                            transform,
                            annotations,
                            strip_metadata,
                        };
                        match decoder.export_crop(asset.source.as_ref(), &req) {
                            Ok(()) => {
                                cache.refresh_usage(&key);
                                let _ = event_tx_c
                                    .send(BackendEvent::ExportCompleted { output_path: dest });
                            }
                            Err(e) => {
                                let _ = event_tx_c
                                    .send(BackendEvent::ToastError(format!("Save failed: {e}")));
                            }
                        }
                    });
            }
            CoordMsg::Ui(UiCommand::SavePermanent {
                key,
                format,
                quality,
                crop,
                transform,
                annotations,
                strip_metadata,
            }) => {
                if format == ImageFormat::Jpeg
                    && crop.is_none()
                    && annotations.is_empty()
                    && transform != TransformState::default()
                {
                    let cache_c = Arc::clone(&cache);
                    let event_tx_c = event_tx.clone();
                    let pool_c = Arc::clone(&pool);
                    let gens_c = Arc::clone(&generations);
                    let vp = active_viewport;
                    let path = key.path.clone();
                    let _ = thread::Builder::new()
                        .name("lumen-save-lossless".into())
                        .spawn(move || {
                            match LumenDecoder::save_lossless_jpeg_orientation(&path, transform) {
                                Ok(_) => {
                                    cache_c.invalidate(&key);
                                    let new_key = key_for_path(&path);
                                    let new_gen = gens_c.next_nav();
                                    let _ = event_tx_c.send(BackendEvent::SaveCompleted(
                                        lumen_core::SaveOutcome::LosslessExifPatched(path),
                                    ));
                                    pool_c.submit(
                                        JobPriority::P0Critical,
                                        DecodeTask::LoadActive {
                                            key: new_key,
                                            nav_gen: new_gen,
                                            viewport_px: vp,
                                            transform: TransformState::default(),
                                            high_quality: true,
                                        },
                                    );
                                }
                                Err(e) => {
                                    let _ = event_tx_c.send(BackendEvent::ToastError(format!(
                                        "Lossless save failed: {e}"
                                    )));
                                }
                            }
                        });
                } else {
                    let out_fmt = match format {
                        ImageFormat::Jpeg => ExportFormat::Jpeg,
                        ImageFormat::WebP => ExportFormat::WebP,
                        _ => ExportFormat::Png,
                    };
                    pool.submit(
                        JobPriority::P1Interactive,
                        DecodeTask::ExportCrop {
                            key,
                            format: out_fmt,
                            quality,
                            crop,
                            transform,
                            annotations,
                            strip_metadata,
                        },
                    );
                }
            }
            CoordMsg::Ui(UiCommand::ExportAnimationFrame {
                key,
                frame_index,
                transform,
            }) => {
                pool.submit(
                    JobPriority::P1Interactive,
                    DecodeTask::ExportAnimationFrame {
                        key,
                        frame_index,
                        transform,
                    },
                );
            }
            CoordMsg::Ui(UiCommand::OpenExternalUrl(url)) => {
                if let Err(e) = interop.open_external_url(&url) {
                    let _ = event_tx.send(BackendEvent::ToastError(e.to_string()));
                }
            }
            CoordMsg::Ui(UiCommand::SetPhotoTriage { path, triage }) => {
                if let Err(e) = interop.write_photo_triage(&path, triage) {
                    let _ = event_tx.send(BackendEvent::ToastError(e.to_string()));
                }
            }
            CoordMsg::Ui(UiCommand::LoadFolderTriage(paths)) => {
                let event_tx_c = event_tx.clone();
                let _ = thread::Builder::new()
                    .name("lumen-triage-scan".into())
                    .spawn(move || {
                        let interop = LinuxDesktopInterop::new();
                        let loaded: Vec<(PathBuf, lumen_core::PhotoTriage)> = paths
                            .into_iter()
                            .filter_map(|p| {
                                let t = interop.read_photo_triage(&p);
                                (!t.is_empty()).then_some((p, t))
                            })
                            .collect();
                        if !loaded.is_empty() {
                            let _ = event_tx_c.send(BackendEvent::FolderTriageLoaded(loaded));
                        }
                    });
            }
            CoordMsg::Ui(UiCommand::TrashBatch(paths)) => {
                let mut count = 0usize;
                for p in &paths {
                    if interop.move_to_trash(p).is_ok() {
                        cache.invalidate(&key_for_path(p));
                        count += 1;
                    }
                }
                if count > 0 {
                    if let Some(ref mut exp) = explicit_files {
                        exp.retain(|p| !paths.contains(p));
                        entries.retain(|e| !paths.contains(&e.path));
                    } else if let Some(ref dir) = target_dir
                        && let Ok(list) = folder_source.list_directory(dir, current_sort)
                    {
                        entries = list;
                    }
                    active_index = if entries.is_empty() {
                        None
                    } else {
                        Some(active_index.unwrap_or(0).min(entries.len() - 1))
                    };
                    let _ = event_tx.send(BackendEvent::FolderUpdated {
                        entries: entries.clone(),
                        active_index,
                    });
                    let _ = event_tx.send(BackendEvent::BatchTrashed { count });
                }
            }
            CoordMsg::Ui(UiCommand::CopyFilesToClipboard(paths)) => {
                let n = paths.len();
                match interop.copy_to_clipboard(ClipboardPayload::FileUris(paths)) {
                    Ok(()) => {
                        let _ = event_tx.send(BackendEvent::ToastInfo(format!(
                            "Copied {n} picked photo(s) to clipboard"
                        )));
                    }
                    Err(e) => {
                        let _ = event_tx.send(BackendEvent::ToastError(e.to_string()));
                    }
                }
            }
            CoordMsg::Ui(UiCommand::SetAsWallpaper { path }) => {
                let event_tx_c = event_tx.clone();
                let _ = thread::Builder::new()
                    .name("lumen-wallpaper".into())
                    .spawn(move || {
                        let interop = LinuxDesktopInterop::new();
                        match interop.set_wallpaper(&path) {
                            Ok(WallpaperOutcome::Set) => {
                                let _ = event_tx_c
                                    .send(BackendEvent::ToastInfo("Wallpaper updated".into()));
                            }
                            Ok(WallpaperOutcome::Cancelled) => {}
                            Err(e) => {
                                let _ = event_tx_c.send(BackendEvent::ToastError(format!(
                                    "Wallpaper failed: {e}"
                                )));
                            }
                        }
                    });
            }
            CoordMsg::Ui(UiCommand::SetSortOrder(order)) => {
                current_sort = order;
                if !entries.is_empty() {
                    let prev_path = active_index
                        .and_then(|i| entries.get(i))
                        .map(|e| e.path.clone());
                    sort_entries(&mut entries, order);
                    active_index = prev_path
                        .as_ref()
                        .and_then(|p| entries.iter().position(|e| &e.path == p))
                        .or(Some(0));
                    let _ = event_tx.send(BackendEvent::FolderUpdated {
                        entries: entries.clone(),
                        active_index,
                    });
                    if let Some(idx) = active_index {
                        schedule_prefetch(
                            &pool,
                            &entries,
                            idx,
                            generations.current_nav(),
                            last_dir,
                            active_viewport,
                        );
                    }
                }
                let _ = event_tx.send(BackendEvent::SortOrderApplied(order));
            }
            CoordMsg::Ui(UiCommand::RequestOpenWithApps { path, format }) => {
                let event_tx_c = event_tx.clone();
                let _ = thread::Builder::new()
                    .name("lumen-open-with".into())
                    .spawn(move || {
                        let interop = LinuxDesktopInterop::new();
                        let apps = interop.list_open_with_apps(format);
                        let _ = event_tx_c.send(BackendEvent::OpenWithAppsReady { path, apps });
                    });
            }
            CoordMsg::Ui(UiCommand::LaunchOpenWithApp { name, exec, path }) => {
                match interop.launch_with_app(&exec, &path) {
                    Ok(()) => {
                        let _ = event_tx
                            .send(BackendEvent::ToastInfo(format!("Opened in {name}")));
                    }
                    Err(e) => {
                        let _ = event_tx.send(BackendEvent::ToastError(e.to_string()));
                    }
                }
            }
            CoordMsg::Ui(UiCommand::ConfigChanged(cfg)) => {
                save_config(&cfg);
                if !cfg.theme_mode.eq_ignore_ascii_case("auto") {
                    save_theme_slug(&cfg.theme_mode);
                }
            }
            CoordMsg::Ui(UiCommand::Navigate {
                index,
                nav_gen,
                viewport_px,
                transform,
            }) => {
                start_deferred(
                    &mut deferred_started,
                    &mut _portal_handle,
                    &mut _ipc_guard,
                    &mut entries,
                    &mut active_index,
                    &mut _watch_handle,
                    target_dir.as_deref(),
                    initial_file.as_deref(),
                    explicit_files.as_deref(),
                    current_sort,
                    last_dir,
                    active_viewport,
                );
                if let Some(prev) = active_index {
                    if index > prev {
                        last_dir = 1;
                    } else if index < prev {
                        last_dir = -1;
                    }
                }
                active_viewport = viewport_px;
                generations.set_nav(nav_gen);

                if let Some(entry) = entries.get(index) {
                    active_index = Some(index);
                    let key = entry.image_key();
                    let mut pins = vec![key.clone()];
                    if let Some(ck) = &compare_key {
                        pins.push(ck.clone());
                    }
                    cache.set_pinned(pins);
                    pool.submit(
                        JobPriority::P0Critical,
                        DecodeTask::LoadActive {
                            key,
                            nav_gen,
                            viewport_px,
                            transform,
                            high_quality: true,
                        },
                    );
                    schedule_prefetch(&pool, &entries, index, nav_gen, last_dir, viewport_px);
                }
            }
            CoordMsg::Ui(UiCommand::LoadCompareB {
                key,
                compare_gen,
                viewport_px,
            }) => {
                generations.set_compare(compare_gen);
                compare_key = Some(key.clone());
                let mut pins = vec![key.clone()];
                if let Some(idx) = active_index
                    && let Some(entry) = entries.get(idx)
                {
                    pins.push(entry.image_key());
                }
                cache.set_pinned(pins);
                pool.submit(
                    JobPriority::P0Critical,
                    DecodeTask::LoadCompareB {
                        key,
                        compare_gen,
                        viewport_px,
                    },
                );
            }
            CoordMsg::Ui(UiCommand::RequestViewportFrame {
                key,
                nav_gen,
                viewport_px,
                transform,
                high_quality,
            }) => {
                active_viewport = viewport_px;
                generations.set_nav(nav_gen);
                pool.submit(
                    JobPriority::P1Interactive,
                    DecodeTask::LoadActive {
                        key,
                        nav_gen,
                        viewport_px,
                        transform,
                        high_quality,
                    },
                );
            }
            CoordMsg::Ui(UiCommand::RequestTiles {
                key,
                nav_gen,
                tile_gen,
                transform,
                coords,
            }) => {
                generations.set_nav(nav_gen);
                generations.set_tile(tile_gen);
                for coord in coords {
                    pool.submit(
                        JobPriority::P1Interactive,
                        DecodeTask::RenderTile {
                            key: key.clone(),
                            nav_gen,
                            tile_gen,
                            transform,
                            coord,
                        },
                    );
                }
            }
            CoordMsg::Ui(UiCommand::DevelopRawFull {
                key,
                nav_gen,
                viewport_px,
                transform,
            }) => {
                generations.set_nav(nav_gen);
                pool.submit(
                    JobPriority::P1Interactive,
                    DecodeTask::DevelopRawFull {
                        key,
                        nav_gen,
                        viewport_px,
                        transform,
                    },
                );
            }
            CoordMsg::Ui(UiCommand::RequestThumbnails { entries: req_entries, size }) => {
                start_deferred(
                    &mut deferred_started,
                    &mut _portal_handle,
                    &mut _ipc_guard,
                    &mut entries,
                    &mut active_index,
                    &mut _watch_handle,
                    target_dir.as_deref(),
                    initial_file.as_deref(),
                    explicit_files.as_deref(),
                    current_sort,
                    last_dir,
                    active_viewport,
                );
                let tp = thumb_pool.get_or_insert_with(|| {
                    ThumbPool::start(Arc::clone(&generations), event_tx.clone())
                });
                tp.replace_batch(req_entries, size);
            }
            CoordMsg::Ui(UiCommand::RequestInspectorData { key, nav_gen }) => {
                generations.set_nav(nav_gen);
                pool.submit(
                    JobPriority::P2Metadata,
                    DecodeTask::LoadInspector { key, nav_gen },
                );
            }
            CoordMsg::Ui(UiCommand::SamplePixels {
                key,
                nav_gen,
                sample_gen,
                center_x,
                center_y,
                side,
                transform,
            }) => {
                generations.set_nav(nav_gen);
                generations.set_sample(sample_gen);
                pool.submit(
                    JobPriority::P1Interactive,
                    DecodeTask::SamplePixels {
                        key,
                        nav_gen,
                        sample_gen,
                        center_x,
                        center_y,
                        side,
                        transform,
                    },
                );
            }
            CoordMsg::Ui(UiCommand::ExportCrop {
                key,
                format,
                quality,
                crop,
                transform,
                annotations,
                strip_metadata,
            }) => {
                pool.submit(
                    JobPriority::P1Interactive,
                    DecodeTask::ExportCrop {
                        key,
                        format,
                        quality,
                        crop,
                        transform,
                        annotations,
                        strip_metadata,
                    },
                );
            }
            CoordMsg::Ui(UiCommand::CopyImageToClipboard {
                key,
                transform,
                annotations,
            }) => {
                pool.submit(
                    JobPriority::P1Interactive,
                    DecodeTask::CopyImageToClipboard {
                        key,
                        transform,
                        annotations,
                    },
                );
            }
            CoordMsg::Ui(UiCommand::PrintImage { key, transform }) => {
                let cache = Arc::clone(&cache);
                let event_tx = event_tx.clone();
                let _ = thread::Builder::new()
                    .name("lumen-print".into())
                    .spawn(move || {
                        let decoder = LumenDecoder::new();
                        let interop = LinuxDesktopInterop::new();
                        let asset = if let Some(cached) = cache.get(&key) {
                            cached
                        } else {
                            let cancel = GenerationTracker::never_cancelled();
                            let req = DecodeRequest {
                                key: key.clone(),
                                target_viewport_px: None,
                                raw_mode: RawDecodeMode::FullDemosaic,
                                apply_icc_to_srgb: true,
                                apply_exif_orientation: true,
                            };
                            match decoder.decode(&req, &cancel) {
                                Ok(d) => Arc::new(d),
                                Err(e) => {
                                    let _ = event_tx.send(BackendEvent::ToastError(format!(
                                        "Print failed: {e}"
                                    )));
                                    return;
                                }
                            }
                        };
                        let (jpeg_bytes, w, h) =
                            match decoder.encode_print_jpeg_bytes(asset.source.as_ref(), transform)
                            {
                                Ok(res) => res,
                                Err(e) => {
                                    let _ = event_tx.send(BackendEvent::ToastError(format!(
                                        "Print failed: {e}"
                                    )));
                                    return;
                                }
                            };
                        cache.refresh_usage(&key);
                        let filename = key
                            .path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "image".into());
                        let title = format!("Print — {filename}");
                        match interop.print_image_jpeg(&title, &jpeg_bytes, w, h) {
                            Ok(PrintOutcome::Sent) => {
                                let _ = event_tx
                                    .send(BackendEvent::ToastInfo("Sent to printer".into()));
                            }
                            Ok(PrintOutcome::Cancelled) => {}
                            Err(e) => {
                                let _ = event_tx.send(BackendEvent::ToastError(format!(
                                    "Print failed: {e}"
                                )));
                            }
                        }
                    });
            }
            CoordMsg::Ui(UiCommand::CopyFileToClipboard { path }) => {
                match interop.copy_to_clipboard(ClipboardPayload::FileUri(path)) {
                    Ok(()) => {
                        let _ = event_tx.send(BackendEvent::ToastInfo(
                            "Copied file to clipboard".into(),
                        ));
                    }
                    Err(e) => {
                        let _ = event_tx.send(BackendEvent::ToastError(e.to_string()));
                    }
                }
            }
            CoordMsg::Ui(UiCommand::RevealInFileManager { path }) => {
                if let Err(e) = interop.reveal_in_file_manager(&path) {
                    let _ = event_tx.send(BackendEvent::ToastError(e.to_string()));
                }
            }
            CoordMsg::Ui(UiCommand::TrashCurrent { path }) => {
                start_deferred(
                    &mut deferred_started,
                    &mut _portal_handle,
                    &mut _ipc_guard,
                    &mut entries,
                    &mut active_index,
                    &mut _watch_handle,
                    target_dir.as_deref(),
                    initial_file.as_deref(),
                    explicit_files.as_deref(),
                    current_sort,
                    last_dir,
                    active_viewport,
                );
                let filename = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                match interop.move_to_trash(&path) {
                    Ok(receipt) => {
                        cache.invalidate(&key_for_path(&path));
                        let _ = event_tx.send(BackendEvent::Trashed { receipt, filename });

                        if let Some(ref mut exp) = explicit_files {
                            exp.retain(|p| p != &path);
                            entries.retain(|e| e.path != path);
                            active_index = if entries.is_empty() {
                                None
                            } else {
                                Some(active_index.unwrap_or(0).min(entries.len() - 1))
                            };
                            let _ = event_tx.send(BackendEvent::FolderUpdated {
                                entries: entries.clone(),
                                active_index,
                            });
                        } else if let Some(ref dir) = target_dir
                            && let Ok(list) = folder_source.list_directory(dir, current_sort)
                        {
                            let next_idx = if list.is_empty() {
                                None
                            } else {
                                Some(active_index.unwrap_or(0).min(list.len() - 1))
                            };
                            entries = list;
                            active_index = next_idx;
                            let _ = event_tx.send(BackendEvent::FolderUpdated {
                                entries: entries.clone(),
                                active_index,
                            });
                        }
                        if let Some(idx) = active_index
                            && let Some(entry) = entries.get(idx)
                        {
                            let new_gen = generations.next_nav();
                            pool.submit(
                                JobPriority::P0Critical,
                                DecodeTask::LoadActive {
                                    key: entry.image_key(),
                                    nav_gen: new_gen,
                                    viewport_px: active_viewport,
                                    transform: TransformState::default(),
                                    high_quality: true,
                                },
                            );
                            schedule_prefetch(
                                &pool,
                                &entries,
                                idx,
                                new_gen,
                                last_dir,
                                active_viewport,
                            );
                        }
                    }
                    Err(e) => {
                        let _ = event_tx.send(BackendEvent::ToastError(e.to_string()));
                    }
                }
            }
            CoordMsg::Ui(UiCommand::UndoTrash { receipt }) => {
                match interop.restore_from_trash(&receipt) {
                    Ok(restored_path) => {
                        let _ = event_tx.send(BackendEvent::Restored {
                            path: restored_path.clone(),
                        });
                        if let Some(ref mut exp) = explicit_files {
                            if !exp.contains(&restored_path) {
                                exp.push(restored_path.clone());
                            }
                            let mut list = build_explicit_entries(exp);
                            sort_entries(&mut list, current_sort);
                            active_index = list.iter().position(|e| e.path == restored_path);
                            entries = list;
                            let _ = event_tx.send(BackendEvent::FolderUpdated {
                                entries: entries.clone(),
                                active_index,
                            });
                        } else if let Some(ref dir) = target_dir
                            && let Ok(list) = folder_source.list_directory(dir, current_sort)
                        {
                            active_index = list.iter().position(|e| e.path == restored_path);
                            entries = list;
                            let _ = event_tx.send(BackendEvent::FolderUpdated {
                                entries: entries.clone(),
                                active_index,
                            });
                        }
                        if let Some(idx) = active_index
                            && let Some(entry) = entries.get(idx)
                        {
                            let new_gen = generations.next_nav();
                            pool.submit(
                                JobPriority::P0Critical,
                                DecodeTask::LoadActive {
                                    key: entry.image_key(),
                                    nav_gen: new_gen,
                                    viewport_px: active_viewport,
                                    transform: TransformState::default(),
                                    high_quality: true,
                                },
                            );
                        }
                    }
                    Err(e) => {
                        let _ = event_tx.send(BackendEvent::ToastError(e.to_string()));
                    }
                }
            }
            CoordMsg::Ui(UiCommand::ThemeChanged(kind)) => {
                save_theme_slug(kind.slug());
            }
            CoordMsg::Ui(UiCommand::DetectQr {
                key,
                nav_gen,
                transform,
            }) => {
                pool.submit(
                    JobPriority::P2Metadata,
                    DecodeTask::DetectQr {
                        key,
                        nav_gen,
                        transform,
                    },
                );
            }
            CoordMsg::Ui(UiCommand::RunOcr { key, transform }) => {
                pool.submit(
                    JobPriority::P1Interactive,
                    DecodeTask::RunOcr { key, transform },
                );
            }
            CoordMsg::Ui(UiCommand::FindSimilar { key, nav_gen }) => {
                let candidates = entries.clone();
                let cache_clone = Arc::clone(&cache);
                let gen_clone = Arc::clone(&generations);
                let tx = event_tx.clone();
                let _ = thread::Builder::new()
                    .name("lumen-similar".into())
                    .spawn(move || {
                        let decoder = LumenDecoder::new();
                        let cancel = gen_clone.token_for_nav(nav_gen);
                        let target_hash = if let Some(cached) = cache_clone.get(&key) {
                            smart::compute_dhash_for_source(cached.source.as_ref())
                        } else {
                            let req = DecodeRequest::fast_viewport(key.clone(), (128, 128));
                            decoder
                                .decode(&req, &cancel)
                                .ok()
                                .and_then(|a| smart::compute_dhash_for_source(a.source.as_ref()))
                        };
                        let Some(ref_hash) = target_hash else {
                            let _ = tx.send(BackendEvent::SimilarFound {
                                key,
                                nav_gen,
                                matches: Vec::new(),
                            });
                            return;
                        };
                        let mut matches: Vec<SimilarityMatch> = Vec::new();
                        for entry in candidates {
                            if gen_clone.is_shutdown() || cancel.is_cancelled() {
                                return;
                            }
                            if entry.path == key.path {
                                continue;
                            }
                            let ekey = entry.image_key();
                            let h = if let Some(cached) = cache_clone.get(&ekey) {
                                smart::compute_dhash_for_source(cached.source.as_ref())
                            } else {
                                let req = DecodeRequest::fast_viewport(ekey, (128, 128));
                                decoder
                                    .decode(&req, &cancel)
                                    .ok()
                                    .and_then(|a| smart::compute_dhash_for_source(a.source.as_ref()))
                            };
                            if let Some(cand_hash) = h {
                                let dist = smart::dhash_distance(ref_hash, cand_hash);
                                if dist <= 12 {
                                    matches.push(SimilarityMatch {
                                        path: entry.path,
                                        distance: dist,
                                    });
                                }
                            }
                        }
                        matches.sort_by(|a, b| a.distance.cmp(&b.distance).then_with(|| a.path.cmp(&b.path)));
                        if !cancel.is_cancelled() && gen_clone.current_nav() == nav_gen {
                            let _ = tx.send(BackendEvent::SimilarFound {
                                key,
                                nav_gen,
                                matches,
                            });
                        }
                    });
            }
            CoordMsg::FsChanged => {
                let Some(ref dir) = target_dir else {
                    continue;
                };
                let prev_path = active_index
                    .and_then(|i| entries.get(i))
                    .map(|e| e.path.clone());
                if let Ok(list) = folder_source.list_directory(dir, current_sort) {
                    let new_active = prev_path
                        .as_ref()
                        .and_then(|p| list.iter().position(|e| &e.path == p))
                        .or_else(|| {
                            if list.is_empty() {
                                None
                            } else {
                                Some(active_index.unwrap_or(0).min(list.len() - 1))
                            }
                        });
                    entries = list;
                    active_index = new_active;
                    let _ = event_tx.send(BackendEvent::FolderUpdated {
                        entries: entries.clone(),
                        active_index,
                    });
                }
            }
        }
    }
}

fn schedule_prefetch(
    pool: &DecodePool,
    entries: &[FolderEntry],
    active_index: usize,
    nav_gen: u64,
    direction: i32,
    viewport_px: (u32, u32),
) {
    let plan = PrefetchPlanner::plan(active_index, entries.len(), direction);
    for (rank, idx) in plan.into_iter().enumerate() {
        let Some(entry) = entries.get(idx) else {
            continue;
        };
        let send_tier1 = rank < 2;
        pool.submit(
            JobPriority::P3Prefetch,
            DecodeTask::WarmNeighbor {
                key: entry.image_key(),
                nav_gen,
                viewport_px,
                send_tier1,
            },
        );
    }
}

fn fit_within_bounds(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if src_w == 0 || src_h == 0 || max_w == 0 || max_h == 0 {
        return (src_w.max(1), src_h.max(1));
    }
    let scale = (max_w as f32 / src_w as f32)
        .min(max_h as f32 / src_h as f32)
        .min(1.0);
    (
        (src_w as f32 * scale).round().max(1.0) as u32,
        (src_h as f32 * scale).round().max(1.0) as u32,
    )
}

fn key_for_path(path: &Path) -> ImageKey {
    match fs::metadata(path) {
        Ok(meta) => ImageKey::from_path_and_meta(path.to_path_buf(), meta.modified().ok(), meta.len()),
        Err(_) => ImageKey::from_path_only(path.to_path_buf()),
    }
}
