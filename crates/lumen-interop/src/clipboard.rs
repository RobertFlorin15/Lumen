use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use lumen_core::{ClipboardPayload, LumenError};

use crate::thumbnails::FreedesktopThumbnailCache;

const HELPER_TIMEOUT: Duration = Duration::from_millis(500);

/// Adaptive Wayland/X11 clipboard bridge that avoids `wlr-data-control` assumptions on
/// GNOME Mutter (falling back to XWayland `xclip` which Mutter bridges seamlessly to Wayland).
#[derive(Debug, Default, Clone, Copy)]
pub struct LinuxClipboard;

impl LinuxClipboard {
    pub fn new() -> Self {
        Self
    }

    pub fn format_uri_list(path: &Path) -> String {
        format!("{}\r\n", FreedesktopThumbnailCache::canonical_file_uri(path))
    }

    pub fn format_gnome_copied_files(path: &Path) -> String {
        format!("copy\n{}", FreedesktopThumbnailCache::canonical_file_uri(path))
    }

    pub fn format_multi_uri_list(paths: &[std::path::PathBuf]) -> String {
        let mut out = String::new();
        for p in paths {
            out.push_str(&FreedesktopThumbnailCache::canonical_file_uri(p));
            out.push_str("\r\n");
        }
        out
    }

    pub fn format_multi_gnome_copied_files(paths: &[std::path::PathBuf]) -> String {
        let mut out = String::from("copy");
        for p in paths {
            out.push('\n');
            out.push_str(&FreedesktopThumbnailCache::canonical_file_uri(p));
        }
        out
    }

    pub fn copy(&self, payload: ClipboardPayload) -> Result<(), LumenError> {
        let has_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        let has_x11 = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty());

        match payload {
            ClipboardPayload::Text(text) => {
                let bytes = text.as_bytes();
                let mut candidates: Vec<(&str, Vec<&str>)> = Vec::new();
                if has_wayland {
                    candidates.push(("wl-copy", vec![]));
                }
                if has_x11 {
                    candidates.push(("xclip", vec!["-selection", "clipboard", "-i"]));
                    candidates.push(("xsel", vec!["--clipboard", "--input"]));
                }
                try_candidates(&candidates, bytes, "text")
            }
            ClipboardPayload::PngBytes(png) => {
                let mut candidates: Vec<(&str, Vec<&str>)> = Vec::new();
                if has_wayland {
                    candidates.push(("wl-copy", vec!["--type", "image/png"]));
                }
                if has_x11 {
                    candidates.push((
                        "xclip",
                        vec!["-selection", "clipboard", "-t", "image/png", "-i"],
                    ));
                }
                try_candidates(&candidates, &png, "image/png")
            }
            ClipboardPayload::FileUri(path) => {
                let uri_list = Self::format_uri_list(&path);
                let gnome_files = Self::format_gnome_copied_files(&path);
                if has_wayland
                    && spawn_clipboard_helper("wl-copy", &["--type", "text/uri-list"], uri_list.as_bytes())
                        .is_ok()
                {
                    return Ok(());
                }
                if has_x11
                    && spawn_clipboard_helper(
                        "xclip",
                        &[
                            "-selection",
                            "clipboard",
                            "-t",
                            "x-special/gnome-copied-files",
                            "-i",
                        ],
                        gnome_files.as_bytes(),
                    )
                    .is_ok()
                {
                    return Ok(());
                }
                Err(LumenError::Interop(
                    "no working clipboard helper found for file URI (install wl-clipboard or xclip)"
                        .into(),
                ))
            }
            ClipboardPayload::FileUris(paths) => {
                if paths.is_empty() {
                    return Ok(());
                }
                let uri_list = Self::format_multi_uri_list(&paths);
                let gnome_files = Self::format_multi_gnome_copied_files(&paths);
                if has_wayland
                    && spawn_clipboard_helper(
                        "wl-copy",
                        &["--type", "text/uri-list"],
                        uri_list.as_bytes(),
                    )
                    .is_ok()
                {
                    return Ok(());
                }
                if has_x11
                    && spawn_clipboard_helper(
                        "xclip",
                        &[
                            "-selection",
                            "clipboard",
                            "-t",
                            "x-special/gnome-copied-files",
                            "-i",
                        ],
                        gnome_files.as_bytes(),
                    )
                    .is_ok()
                {
                    return Ok(());
                }
                Err(LumenError::Interop(
                    "no working clipboard helper found for file URIs (install wl-clipboard or xclip)"
                        .into(),
                ))
            }
        }
    }
}

fn try_candidates(
    candidates: &[(&str, Vec<&str>)],
    bytes: &[u8],
    kind_label: &str,
) -> Result<(), LumenError> {
    if candidates.is_empty() {
        return Err(LumenError::Interop(
            "no Wayland or X11 display detected for clipboard copy".into(),
        ));
    }
    let mut last_err = None;
    for (program, args) in candidates {
        match spawn_clipboard_helper(program, args, bytes) {
            Ok(()) => return Ok(()),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        LumenError::Interop(format!("clipboard copy ({kind_label}) failed"))
    }))
}

/// Spawns a clipboard helper with `stdin` piped and `stdout`/`stderr` redirected to null so
/// background clipboard daemons (`wl-copy`/`xclip`) never block parent pipes.
fn spawn_clipboard_helper(program: &str, args: &[&str], stdin_bytes: &[u8]) -> Result<(), LumenError> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| LumenError::Interop(format!("{program} unavailable: {e}")))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(stdin_bytes)
            .map_err(|e| LumenError::Interop(format!("{program} stdin write failed: {e}")))?;
        drop(stdin);
    }

    let deadline = Instant::now() + HELPER_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                return Err(LumenError::Interop(format!(
                    "{program} exited with status {status}"
                )));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(LumenError::Interop(format!("{program} timed out")));
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                return Err(LumenError::Interop(format!("{program} wait failed: {e}")));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_uri_list_and_gnome_copied_files() {
        let p = Path::new("/tmp/my photo.jpg");
        assert_eq!(
            LinuxClipboard::format_uri_list(p),
            "file:///tmp/my%20photo.jpg\r\n"
        );
        assert_eq!(
            LinuxClipboard::format_gnome_copied_files(p),
            "copy\nfile:///tmp/my%20photo.jpg"
        );
        let multi = vec![
            std::path::PathBuf::from("/tmp/a b.jpg"),
            std::path::PathBuf::from("/tmp/c.png"),
        ];
        assert_eq!(
            LinuxClipboard::format_multi_uri_list(&multi),
            "file:///tmp/a%20b.jpg\r\nfile:///tmp/c.png\r\n"
        );
        assert_eq!(
            LinuxClipboard::format_multi_gnome_copied_files(&multi),
            "copy\nfile:///tmp/a%20b.jpg\nfile:///tmp/c.png"
        );
    }
}
