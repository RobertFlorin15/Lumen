use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use lumen_core::{
    ClipboardPayload, DecodedFrame, DesktopInterop, ExternalAppEntry, ImageFormat, ImageKey,
    LumenError, PhotoTriage, PortalAppearance, PrintOutcome, ThumbnailSize, TrashReceipt,
    WallpaperOutcome, WatchHandle,
};

use crate::chooser;
use crate::clipboard::LinuxClipboard;
use crate::ocr;
use crate::open_with;
use crate::portal;
use crate::print;
use crate::thumbnails::FreedesktopThumbnailCache;
use crate::trash::XdgTrash;
use crate::triage;
use crate::wallpaper;

/// Native Linux / Ubuntu / GNOME implementation of `DesktopInterop`.
///
/// Ships XDG Trash 1.0 + Undo, Freedesktop shared thumbnail caching, adaptive Wayland/X11
/// clipboard bridging, and FileManager1 reveal. Phase 4 plugs in live portal appearance sync.
#[derive(Debug, Default, Clone)]
pub struct LinuxDesktopInterop {
    trash: XdgTrash,
    thumbnails: FreedesktopThumbnailCache,
    clipboard: LinuxClipboard,
}

impl LinuxDesktopInterop {
    pub fn new() -> Self {
        Self {
            trash: XdgTrash::new(),
            thumbnails: FreedesktopThumbnailCache::new(),
            clipboard: LinuxClipboard::new(),
        }
    }
}

impl DesktopInterop for LinuxDesktopInterop {
    fn move_to_trash(&self, path: &Path) -> Result<TrashReceipt, LumenError> {
        self.trash.move_to_trash(path)
    }

    fn restore_from_trash(&self, receipt: &TrashReceipt) -> Result<PathBuf, LumenError> {
        self.trash.restore_from_trash(receipt)
    }

    fn read_cached_thumbnail(&self, key: &ImageKey, size: ThumbnailSize) -> Option<DecodedFrame> {
        self.thumbnails.read(key, size)
    }

    fn write_cached_thumbnail(
        &self,
        key: &ImageKey,
        size: ThumbnailSize,
        frame: &DecodedFrame,
    ) -> Result<(), LumenError> {
        self.thumbnails.write(key, size, frame)
    }

    fn read_portal_appearance(&self) -> PortalAppearance {
        portal::read_portal_appearance()
    }

    fn subscribe_portal_appearance(
        &self,
        on_change: Box<dyn Fn(PortalAppearance) + Send + Sync>,
    ) -> Result<WatchHandle, LumenError> {
        portal::subscribe_portal_appearance(on_change)
    }

    fn copy_to_clipboard(&self, payload: ClipboardPayload) -> Result<(), LumenError> {
        self.clipboard.copy(payload)
    }

    fn reveal_in_file_manager(&self, path: &Path) -> Result<(), LumenError> {
        let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let uri = FreedesktopThumbnailCache::canonical_file_uri(&abs);
        let arg_items = format!("['{uri}']");
        let dbus_ok = Command::new("gdbus")
            .args([
                "call",
                "--session",
                "--dest",
                "org.freedesktop.FileManager1",
                "--object-path",
                "/org/freedesktop/FileManager1",
                "--method",
                "org.freedesktop.FileManager1.ShowItems",
                &arg_items,
                "",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if dbus_ok {
            return Ok(());
        }

        let parent = abs.parent().unwrap_or(&abs);
        Command::new("xdg-open")
            .arg(parent)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| LumenError::Interop(format!("failed to open file manager: {e}")))?;
        Ok(())
    }

    fn print_image_jpeg(
        &self,
        title: &str,
        jpeg_bytes: &[u8],
        width: u32,
        height: u32,
    ) -> Result<PrintOutcome, LumenError> {
        print::print_image_via_portal(title, jpeg_bytes, width, height)
    }

    fn open_file_dialog(
        &self,
        title: &str,
        initial_dir: Option<&Path>,
    ) -> Result<Vec<PathBuf>, LumenError> {
        chooser::open_files_via_portal(title, initial_dir)
    }

    fn save_file_dialog(
        &self,
        title: &str,
        suggested_name: &str,
        initial_dir: Option<&Path>,
    ) -> Result<Option<PathBuf>, LumenError> {
        chooser::save_file_via_portal(title, suggested_name, initial_dir)
    }

    fn set_wallpaper(&self, path: &Path) -> Result<WallpaperOutcome, LumenError> {
        wallpaper::set_wallpaper_via_portal(path)
    }

    fn list_open_with_apps(&self, format: ImageFormat) -> Vec<ExternalAppEntry> {
        open_with::list_open_with_apps(format)
    }

    fn launch_with_app(&self, exec_line: &str, path: &Path) -> Result<(), LumenError> {
        open_with::launch_desktop_exec(exec_line, path)
    }

    fn open_external_url(&self, url: &str) -> Result<(), LumenError> {
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return Err(LumenError::Interop("only http(s) URLs may be opened".into()));
        }
        Command::new("xdg-open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| LumenError::Interop(format!("failed to open URL: {e}")))?;
        Ok(())
    }

    fn read_photo_triage(&self, path: &Path) -> PhotoTriage {
        triage::read_photo_triage(path)
    }

    fn write_photo_triage(&self, path: &Path, state: PhotoTriage) -> Result<(), LumenError> {
        triage::write_photo_triage(path, state)
    }

    fn run_local_ocr(&self, png_bytes: &[u8]) -> Result<String, LumenError> {
        ocr::run_tesseract_ocr(png_bytes)
    }
}
