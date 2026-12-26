use std::fs;
use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use lumen_core::{
    FolderEntry, FolderEvent, FolderSource, ImageFormat, LumenError, SortOrder, WatchHandle,
    natural_cmp,
};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

const WATCH_DEBOUNCE: Duration = Duration::from_millis(75);

/// Sorts a slice of `FolderEntry` items in-place according to `sort`.
pub fn sort_entries(entries: &mut [FolderEntry], sort: SortOrder) {
    match sort {
        SortOrder::NaturalNameAsc => {
            entries.sort_by(|a, b| natural_cmp(&a.file_name, &b.file_name));
        }
        SortOrder::NaturalNameDesc => {
            entries.sort_by(|a, b| natural_cmp(&b.file_name, &a.file_name));
        }
        SortOrder::ModifiedDesc => {
            entries.sort_by(|a, b| {
                b.modified
                    .cmp(&a.modified)
                    .then_with(|| natural_cmp(&a.file_name, &b.file_name))
            });
        }
        SortOrder::ModifiedAsc => {
            entries.sort_by(|a, b| {
                a.modified
                    .cmp(&b.modified)
                    .then_with(|| natural_cmp(&a.file_name, &b.file_name))
            });
        }
        SortOrder::SizeDesc => {
            entries.sort_by(|a, b| {
                b.byte_len
                    .cmp(&a.byte_len)
                    .then_with(|| natural_cmp(&a.file_name, &b.file_name))
            });
        }
        SortOrder::SizeAsc => {
            entries.sort_by(|a, b| {
                a.byte_len
                    .cmp(&b.byte_len)
                    .then_with(|| natural_cmp(&a.file_name, &b.file_name))
            });
        }
    }
}

/// Linux directory enumerator and debounced `inotify` watcher.
#[derive(Debug, Default, Clone, Copy)]
pub struct LinuxFolderSource;

impl LinuxFolderSource {
    pub fn new() -> Self {
        Self
    }
}

struct WatcherGuard {
    _watcher: RecommendedWatcher,
    stop_tx: mpsc::Sender<()>,
}

impl Drop for WatcherGuard {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(());
    }
}

impl FolderSource for LinuxFolderSource {
    fn list_directory(&self, dir: &Path, sort: SortOrder) -> Result<Vec<FolderEntry>, LumenError> {
        let read_dir = fs::read_dir(dir).map_err(|e| LumenError::io(dir, e))?;
        let mut entries = Vec::new();

        for item in read_dir.flatten() {
            let file_name_os = item.file_name();
            let Some(file_name) = file_name_os.to_str() else {
                continue;
            };
            if file_name.starts_with('.') {
                continue;
            }
            let path = item.path();
            let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                continue;
            };
            if !ImageFormat::is_supported_extension(ext) {
                continue;
            }
            let Ok(meta) = item.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            entries.push(FolderEntry {
                path,
                file_name: file_name.to_string(),
                modified: meta.modified().ok(),
                byte_len: meta.len(),
            });
        }

        sort_entries(&mut entries, sort);

        Ok(entries)
    }

    fn watch_directory(
        &self,
        dir: &Path,
        on_event: Box<dyn Fn(FolderEvent) + Send + Sync>,
    ) -> Result<WatchHandle, LumenError> {
        let (event_tx, event_rx) = mpsc::channel::<()>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();

        let mut watcher =
            notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
                if let Ok(ev) = res {
                    match ev.kind {
                        EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(_) => {
                            let _ = event_tx.send(());
                        }
                        _ => {}
                    }
                }
            })
            .map_err(|e| LumenError::Interop(format!("failed to create directory watcher: {e}")))?;

        watcher
            .watch(dir, RecursiveMode::NonRecursive)
            .map_err(|e| LumenError::Interop(format!("failed to watch '{}': {e}", dir.display())))?;

        thread::Builder::new()
            .name("lumen-fs-watch".into())
            .spawn(move || {
                let mut pending_deadline: Option<Instant> = None;
                loop {
                    if stop_rx.try_recv().is_ok() {
                        break;
                    }
                    let timeout = pending_deadline
                        .map(|d| d.saturating_duration_since(Instant::now()))
                        .unwrap_or(Duration::from_millis(200));

                    match event_rx.recv_timeout(timeout) {
                        Ok(()) => {
                            pending_deadline = Some(Instant::now() + WATCH_DEBOUNCE);
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if let Some(deadline) = pending_deadline
                                && Instant::now() >= deadline
                            {
                                pending_deadline = None;
                                on_event(FolderEvent::Changed);
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .map_err(|e| LumenError::Interop(format!("failed to spawn watch thread: {e}")))?;

        Ok(WatchHandle::new(WatcherGuard {
            _watcher: watcher,
            stop_tx,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::SystemTime;

    fn unique_temp_dir(label: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("lumen_test_{label}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn list_directory_filters_and_sorts_naturally() {
        let dir = unique_temp_dir("folder_sort");
        for name in ["img10.jpg", "img2.png", "IMG1.jpg", ".hidden.jpg", "notes.txt"] {
            fs::write(dir.join(name), b"x").unwrap();
        }
        let entries = LinuxFolderSource::new()
            .list_directory(&dir, SortOrder::NaturalNameAsc)
            .unwrap();
        let names: Vec<_> = entries.into_iter().map(|e| e.file_name).collect();
        assert_eq!(names, vec!["IMG1.jpg", "img2.png", "img10.jpg"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn watch_directory_emits_debounced_event() {
        let dir = unique_temp_dir("folder_watch");
        let counter = Arc::new(AtomicUsize::new(0));
        let counter_cb = Arc::clone(&counter);
        let _handle = LinuxFolderSource::new()
            .watch_directory(
                &dir,
                Box::new(move |_| {
                    counter_cb.fetch_add(1, Ordering::SeqCst);
                }),
            )
            .unwrap();

        fs::write(dir.join("new.jpg"), b"abc").unwrap();
        let start = Instant::now();
        while counter.load(Ordering::SeqCst) == 0 && start.elapsed() < Duration::from_secs(2) {
            thread::sleep(Duration::from_millis(25));
        }
        assert!(counter.load(Ordering::SeqCst) >= 1);
        let _ = fs::remove_dir_all(&dir);
    }
}
