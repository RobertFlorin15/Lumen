use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use lumen_core::{LumenError, TrashReceipt};
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};

/// Percent-encoding set compatible with FreeDesktop Trash Spec `Path=` entries.
/// Keeps unreserved RFC 3986 characters and `/` unencoded.
const TRASH_PATH_ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

/// FreeDesktop Trash Spec 1.0 implementation with per-mount `.Trash-$UID` support
/// and atomic `.trashinfo` creation for instant Undo restore.
#[derive(Debug, Default, Clone, Copy)]
pub struct XdgTrash;

impl XdgTrash {
    pub fn new() -> Self {
        Self
    }

    pub fn move_to_trash(&self, path: &Path) -> Result<TrashReceipt, LumenError> {
        let abs_path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            fs::canonicalize(path).map_err(|e| LumenError::io(path, e))?
        };
        if !abs_path.exists() {
            return Err(LumenError::Trash(format!(
                "file does not exist: '{}'",
                abs_path.display()
            )));
        }

        let (trash_dir, rel_base) = resolve_trash_location(&abs_path)?;
        self.move_to_trash_in_dir(&abs_path, &trash_dir, rel_base.as_deref())
    }

    /// Moves `path` into an explicit Trash root directory (also used for isolated unit tests).
    pub fn move_to_trash_in_dir(
        &self,
        path: &Path,
        trash_dir: &Path,
        base_for_relative: Option<&Path>,
    ) -> Result<TrashReceipt, LumenError> {
        let info_dir = trash_dir.join("info");
        let files_dir = trash_dir.join("files");
        fs::create_dir_all(&info_dir).map_err(|e| LumenError::io(&info_dir, e))?;
        fs::create_dir_all(&files_dir).map_err(|e| LumenError::io(&files_dir, e))?;

        let file_name = path
            .file_name()
            .ok_or_else(|| LumenError::Trash("path has no filename".into()))?;
        let stem = Path::new(file_name)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| file_name.to_string_lossy().into_owned());
        let ext = Path::new(file_name)
            .extension()
            .map(|e| e.to_string_lossy().into_owned());

        let stored_path_str = match base_for_relative {
            Some(base) => path
                .strip_prefix(base)
                .unwrap_or(path)
                .as_os_str()
                .as_bytes(),
            None => path.as_os_str().as_bytes(),
        };
        let encoded_path = percent_encode_bytes(stored_path_str);
        let deletion_date = format_local_iso8601();
        let trashinfo_body = format!(
            "[Trash Info]\nPath={encoded_path}\nDeletionDate={deletion_date}\n"
        );

        let mut attempt = 1u32;
        loop {
            let candidate_name = if attempt == 1 {
                file_name.to_string_lossy().into_owned()
            } else {
                match &ext {
                    Some(e) => format!("{stem}.{attempt}.{e}"),
                    None => format!("{stem}.{attempt}"),
                }
            };

            let info_path = info_dir.join(format!("{candidate_name}.trashinfo"));
            let dst_file = files_dir.join(&candidate_name);

            if dst_file.exists() {
                attempt += 1;
                if attempt > 10_000 {
                    return Err(LumenError::Trash("too many trash filename collisions".into()));
                }
                continue;
            }

            // Atomically reserve the `.trashinfo` slot before renaming the file.
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&info_path)
            {
                Ok(mut f) => {
                    if let Err(e) = f.write_all(trashinfo_body.as_bytes()) {
                        let _ = fs::remove_file(&info_path);
                        return Err(LumenError::io(&info_path, e));
                    }
                    drop(f);
                    if let Err(e) = fs::rename(path, &dst_file) {
                        let _ = fs::remove_file(&info_path);
                        return Err(LumenError::Trash(format!(
                            "failed to move '{}' to '{}': {e}",
                            path.display(),
                            dst_file.display()
                        )));
                    }
                    return Ok(TrashReceipt {
                        original_path: path.to_path_buf(),
                        trashed_file_path: dst_file,
                        trashinfo_path: info_path,
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    attempt += 1;
                }
                Err(e) => return Err(LumenError::io(&info_path, e)),
            }
        }
    }

    /// Restores a previously trashed file back to its original path atomically.
    pub fn restore_from_trash(&self, receipt: &TrashReceipt) -> Result<PathBuf, LumenError> {
        if !receipt.trashed_file_path.exists() {
            return Err(LumenError::Trash(format!(
                "trashed file no longer exists: '{}'",
                receipt.trashed_file_path.display()
            )));
        }
        if receipt.original_path.exists() {
            return Err(LumenError::Trash(format!(
                "destination already exists: '{}'",
                receipt.original_path.display()
            )));
        }
        if let Some(parent) = receipt.original_path.parent()
            && !parent.exists()
        {
            fs::create_dir_all(parent).map_err(|e| LumenError::io(parent, e))?;
        }
        fs::rename(&receipt.trashed_file_path, &receipt.original_path).map_err(|e| {
            LumenError::Trash(format!(
                "failed to restore '{}': {e}",
                receipt.original_path.display()
            ))
        })?;
        let _ = fs::remove_file(&receipt.trashinfo_path);
        Ok(receipt.original_path.clone())
    }
}

/// Resolves the FreeDesktop Trash root directory and optional relative base path.
fn resolve_trash_location(file_path: &Path) -> Result<(PathBuf, Option<PathBuf>), LumenError> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| LumenError::Trash("HOME environment variable is not set".into()))?;
    let xdg_data_home = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share"));
    let home_trash = xdg_data_home.join("Trash");

    let file_dev = fs::symlink_metadata(file_path)
        .map_err(|e| LumenError::io(file_path, e))?
        .dev();
    let home_dev = fs::metadata(&home).map(|m| m.dev()).unwrap_or(file_dev);

    if file_dev == home_dev {
        return Ok((home_trash, None));
    }

    // Different mount point: walk up to find `$topdir` where `st_dev` changes.
    let mut topdir = file_path.parent().unwrap_or_else(|| Path::new("/")).to_path_buf();
    while let Some(parent) = topdir.parent() {
        let Ok(pm) = fs::metadata(parent) else {
            break;
        };
        if pm.dev() != file_dev {
            break;
        }
        topdir = parent.to_path_buf();
    }

    let uid = unsafe { libc::geteuid() };

    // Spec Method 1: `$topdir/.Trash/$uid` if `$topdir/.Trash` is a real directory with sticky bit.
    let shared_trash = topdir.join(".Trash");
    if let Ok(meta) = fs::symlink_metadata(&shared_trash)
        && meta.file_type().is_dir()
        && !meta.file_type().is_symlink()
        && (meta.mode() & 0o1000) != 0
    {
        let user_shared = shared_trash.join(uid.to_string());
        if fs::create_dir_all(&user_shared).is_ok() {
            return Ok((user_shared, Some(topdir)));
        }
    }

    // Spec Method 2: `$topdir/.Trash-$uid`.
    let per_user_trash = topdir.join(format!(".Trash-{uid}"));
    if fs::create_dir_all(&per_user_trash).is_ok() {
        return Ok((per_user_trash, Some(topdir)));
    }

    // Safe fallback if the mount is read-only/unusable for trash directories.
    Ok((home_trash, None))
}

fn percent_encode_bytes(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        utf8_percent_encode(s, TRASH_PATH_ENCODE_SET).to_string()
    } else {
        let mut out = String::with_capacity(bytes.len() * 2);
        for &b in bytes {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/') {
                out.push(b as char);
            } else {
                use std::fmt::Write;
                let _ = write!(&mut out, "%{b:02X}");
            }
        }
        out
    }
}

fn format_local_iso8601() -> String {
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ok = unsafe { !libc::localtime_r(&now, &mut tm).is_null() };
    if !ok {
        return "1970-01-01T00:00:00".into();
    }
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("lumen_trash_{label}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn trash_writes_percent_encoded_trashinfo_handles_collisions_and_restores() {
        let root = unique_temp_dir("basic");
        let trash_dir = root.join("Trash");
        let file1 = root.join("my photo #1 (2026).jpg");
        fs::write(&file1, b"hello").unwrap();

        let trash = XdgTrash::new();
        let r1 = trash.move_to_trash_in_dir(&file1, &trash_dir, None).unwrap();
        assert!(!file1.exists());
        assert!(r1.trashed_file_path.exists());
        let info1 = fs::read_to_string(&r1.trashinfo_path).unwrap();
        assert!(info1.starts_with("[Trash Info]\nPath="));
        assert!(info1.contains("my%20photo%20%231"));
        assert!(info1.contains("DeletionDate="));

        // Recreate with same name to verify collision suffixing.
        fs::write(&file1, b"world").unwrap();
        let r2 = trash.move_to_trash_in_dir(&file1, &trash_dir, None).unwrap();
        assert_ne!(r1.trashed_file_path, r2.trashed_file_path);
        assert!(r2.trashed_file_path.to_string_lossy().contains(".2.jpg"));

        // Undo restore r2.
        let restored = trash.restore_from_trash(&r2).unwrap();
        assert_eq!(restored, file1);
        assert_eq!(fs::read(&file1).unwrap(), b"world");
        assert!(!r2.trashinfo_path.exists());

        let _ = fs::remove_dir_all(&root);
    }
}
