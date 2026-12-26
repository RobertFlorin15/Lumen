use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use flume::{Receiver, Sender};
use lumen_core::{
    DecodeRequest, DesktopInterop, FolderEntry, FolderEvent, FolderSource, GenerationTracker,
    ImageCache, ImageDecoder, ImageKey, LruImageCache, LumenError, PrefetchPlanner, SortOrder,
    TransformState, WatchHandle,
};
use lumen_decode::LumenDecoder;
use lumen_interop::{LinuxDesktopInterop, LinuxFolderSource, save_theme_slug};
use lumen_ui::{BackendEvent, UiCommand};
use parking_lot::{Condvar, Mutex};

/// Scheduling priority for `DecodePool` jobs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum JobPriority {
    P3Prefetch = 0,
    #[allow(dead_code)] // Reserved for Phase 3 EXIF + histogram extraction jobs.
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
            .then_with(|| other.seq.cmp(&self.seq)) // FIFO within the same priority
    }
}

struct QueueState {
    heap: BinaryHeap<PrioritizedJob>,
    seq: u64,
    shutdown: bool,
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
            .map(|n| (n.get() / 2).max(2))
            .unwrap_or(2)
            .min(8);

        let state = Arc::new((
            Mutex::new(QueueState {
                heap: BinaryHeap::new(),
                seq: 0,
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
                    loop {
                        let task = {
                            let (lock, cvar) = &*shared;
                            let mut guard = lock.lock();
                            loop {
                                if guard.shutdown {
                                    return;
                                }
                                if let Some(job) = guard.heap.pop() {
                                    break job.task;
                                }
                                cvar.wait(&mut guard);
                            }
                        };
                        Self::execute_task(&decoder, &cache, &generations, &event_tx, task);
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

                // Reuse precomputed initial_frame when identity transform matches target size.
                let frame = if transform.is_identity()
                    && let Some(init) = &asset.initial_frame
                    && init.width >= viewport_px.0.saturating_mul(9) / 10
                    && init.height >= viewport_px.1.saturating_mul(9) / 10
                {
                    init.clone()
                } else {
                    match asset.source.render_viewport_frame(
                        viewport_px.0,
                        viewport_px.1,
                        transform,
                        high_quality,
                    ) {
                        Ok(f) => f,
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
                });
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

/// Fast-start backend coordinator tying together `DecodePool`, `LruImageCache`,
/// `LinuxFolderSource` (`inotify`), and `LinuxDesktopInterop` (XDG Trash 1.0 + Undo).
pub struct Orchestrator {
    generations: Arc<GenerationTracker>,
    _pool: Arc<DecodePool>,
    _coord_handle: Option<thread::JoinHandle<()>>,
}

impl Orchestrator {
    pub fn start(
        initial_target: Option<PathBuf>,
        initial_viewport_px: (u32, u32),
        event_tx: Sender<BackendEvent>,
        cmd_rx: Receiver<UiCommand>,
    ) -> Self {
        let cache = Arc::new(LruImageCache::with_default_budget());
        let generations = Arc::new(GenerationTracker::new());
        let initial_nav = generations.next_nav(); // 1
        let pool = Arc::new(DecodePool::start(
            Arc::clone(&cache),
            Arc::clone(&generations),
            event_tx.clone(),
        ));

        // Canonicalize target once on startup.
        let resolved_target = initial_target.map(|p| fs::canonicalize(&p).unwrap_or(p));
        let (target_dir, initial_file) = match &resolved_target {
            Some(path) if path.is_dir() => (Some(path.clone()), None),
            Some(path) if path.is_file() => (
                path.parent().map(Path::to_path_buf),
                Some(path.clone()),
            ),
            Some(path) => (path.parent().map(Path::to_path_buf), Some(path.clone())),
            None => (None, None),
        };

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
                    initial_viewport_px,
                    initial_nav,
                    pool_for_coord,
                    cache,
                    gen_for_coord,
                    event_tx,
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

enum CoordMsg {
    Ui(UiCommand),
    FsChanged,
}

#[allow(clippy::too_many_arguments)]
fn run_coordinator(
    target_dir: Option<PathBuf>,
    initial_file: Option<PathBuf>,
    initial_viewport_px: (u32, u32),
    initial_nav: u64,
    pool: Arc<DecodePool>,
    cache: Arc<LruImageCache>,
    generations: Arc<GenerationTracker>,
    event_tx: Sender<BackendEvent>,
    cmd_rx: Receiver<UiCommand>,
) {
    let folder_source = LinuxFolderSource::new();
    let interop = LinuxDesktopInterop::new();
    let (fs_tx, fs_rx) = flume::unbounded::<()>();

    let mut entries: Vec<FolderEntry> = Vec::new();
    let mut active_index: Option<usize> = None;
    let mut last_dir = 1_i32;
    let mut active_viewport = initial_viewport_px;
    let mut _watch_handle: Option<WatchHandle> = None;

    if let Some(ref dir) = target_dir {
        if let Ok(list) = folder_source.list_directory(dir, SortOrder::NaturalNameAsc) {
            active_index = match &initial_file {
                Some(f) => list.iter().position(|e| &e.path == f),
                None => (!list.is_empty()).then_some(0),
            };
            entries = list;
            let _ = event_tx.send(BackendEvent::FolderLoaded {
                entries: entries.clone(),
                active_index,
            });

            // If a directory (not a file) was opened, load its first image now.
            if initial_file.is_none()
                && let Some(idx) = active_index
                && let Some(entry) = entries.get(idx)
            {
                pool.submit(
                    JobPriority::P0Critical,
                    DecodeTask::LoadActive {
                        key: entry.image_key(),
                        nav_gen: initial_nav,
                        viewport_px: active_viewport,
                        transform: TransformState::default(),
                        high_quality: true,
                    },
                );
            }

            if let Some(idx) = active_index {
                schedule_prefetch(&pool, &entries, idx, initial_nav, last_dir, active_viewport);
            }
        }

        let fs_tx_cb = fs_tx.clone();
        _watch_handle = folder_source
            .watch_directory(
                dir,
                Box::new(move |FolderEvent::Changed| {
                    let _ = fs_tx_cb.send(());
                }),
            )
            .ok();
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
            CoordMsg::Ui(UiCommand::Navigate {
                index,
                nav_gen,
                viewport_px,
                transform,
            }) => {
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
                    cache.set_pinned([key.clone()]);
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
            CoordMsg::Ui(UiCommand::TrashCurrent { path }) => {
                let filename = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                match interop.move_to_trash(&path) {
                    Ok(receipt) => {
                        cache.invalidate(&key_for_path(&path));
                        let _ = event_tx.send(BackendEvent::Trashed { receipt, filename });

                        if let Some(ref dir) = target_dir
                            && let Ok(list) =
                                folder_source.list_directory(dir, SortOrder::NaturalNameAsc)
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
                        if let Some(ref dir) = target_dir
                            && let Ok(list) =
                                folder_source.list_directory(dir, SortOrder::NaturalNameAsc)
                        {
                            active_index = list.iter().position(|e| e.path == restored_path);
                            entries = list;
                            let _ = event_tx.send(BackendEvent::FolderUpdated {
                                entries: entries.clone(),
                                active_index,
                            });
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
                    }
                    Err(e) => {
                        let _ = event_tx.send(BackendEvent::ToastError(e.to_string()));
                    }
                }
            }
            CoordMsg::Ui(UiCommand::ThemeChanged(kind)) => {
                save_theme_slug(kind.slug());
            }
            CoordMsg::FsChanged => {
                let Some(ref dir) = target_dir else {
                    continue;
                };
                let prev_path = active_index
                    .and_then(|i| entries.get(i))
                    .map(|e| e.path.clone());
                if let Ok(list) = folder_source.list_directory(dir, SortOrder::NaturalNameAsc) {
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
        // Pre-warm Tier-1 frames directly into the GPU atlas for the 2 closest neighbors.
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

fn key_for_path(path: &Path) -> ImageKey {
    match fs::metadata(path) {
        Ok(meta) => ImageKey::from_path_and_meta(path.to_path_buf(), meta.modified().ok(), meta.len()),
        Err(_) => ImageKey::from_path_only(path.to_path_buf()),
    }
}
