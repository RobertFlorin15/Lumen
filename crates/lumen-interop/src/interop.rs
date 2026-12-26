use std::path::{Path, PathBuf};

use lumen_core::{
    ClipboardPayload, DecodedFrame, DesktopInterop, ImageKey, LumenError, PortalAppearance,
    ThumbnailSize, TrashReceipt, WatchHandle,
};

use crate::trash::XdgTrash;

/// Native Linux / Ubuntu / GNOME implementation of `DesktopInterop`.
///
/// Phase 1 ships full XDG Trash 1.0 + Undo. Phase 2–4 plug in Freedesktop shared thumbnails,
/// Mutter-safe clipboard bridging, and `org.freedesktop.portal.Settings` live sync.
#[derive(Debug, Default, Clone, Copy)]
pub struct LinuxDesktopInterop {
    trash: XdgTrash,
}

impl LinuxDesktopInterop {
    pub fn new() -> Self {
        Self {
            trash: XdgTrash::new(),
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

    fn read_cached_thumbnail(&self, _key: &ImageKey, _size: ThumbnailSize) -> Option<DecodedFrame> {
        None
    }

    fn write_cached_thumbnail(
        &self,
        _key: &ImageKey,
        _size: ThumbnailSize,
        _frame: &DecodedFrame,
    ) -> Result<(), LumenError> {
        Ok(())
    }

    fn read_portal_appearance(&self) -> PortalAppearance {
        PortalAppearance::default()
    }

    fn subscribe_portal_appearance(
        &self,
        _on_change: Box<dyn Fn(PortalAppearance) + Send + Sync>,
    ) -> Result<WatchHandle, LumenError> {
        Ok(WatchHandle::new(()))
    }

    fn copy_to_clipboard(&self, _payload: ClipboardPayload) -> Result<(), LumenError> {
        Err(LumenError::Interop(
            "clipboard bridge is scheduled for Phase 3".into(),
        ))
    }

    fn reveal_in_file_manager(&self, _path: &Path) -> Result<(), LumenError> {
        Err(LumenError::Interop(
            "reveal in file manager is scheduled for Phase 3".into(),
        ))
    }
}
