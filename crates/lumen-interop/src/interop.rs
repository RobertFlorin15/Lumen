use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use lumen_core::{
    ClipboardPayload, DecodedFrame, DesktopInterop, ImageKey, LumenError, PortalAppearance,
    PrintOutcome, ThumbnailSize, TrashReceipt, WatchHandle,
};

use crate::clipboard::LinuxClipboard;
use crate::portal;
use crate::print;
use crate::thumbnails::FreedesktopThumbnailCache;
use crate::trash::XdgTrash;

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
}
