use std::path::Path;

use lumen_core::{CullFlag, LumenError, PhotoTriage};

const XDG_TAGS_ATTR: &str = "user.xdg.tags";
const PICK_TAG: &str = "lumen:pick";
const REJECT_TAG: &str = "lumen:reject";
const STAR_PREFIX: &str = "lumen:star:";

/// Parses `PhotoTriage` from a comma-separated `user.xdg.tags` attribute string.
pub fn parse_triage_from_xdg_tags(raw: &str) -> PhotoTriage {
    let mut triage = PhotoTriage::default();
    for tok in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if tok == PICK_TAG {
            triage.flag = CullFlag::Picked;
        } else if tok == REJECT_TAG {
            triage.flag = CullFlag::Rejected;
        } else if let Some(rest) = tok.strip_prefix(STAR_PREFIX)
            && let Ok(n) = rest.parse::<u8>()
            && (1..=5).contains(&n)
        {
            triage.rating = n;
        }
    }
    triage
}

/// Merges `triage` tokens into an existing `user.xdg.tags` string while preserving all unrelated tags.
pub fn merge_triage_into_xdg_tags(existing: Option<&str>, triage: PhotoTriage) -> String {
    let mut kept: Vec<String> = existing
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && *s != PICK_TAG
                && *s != REJECT_TAG
                && !s.starts_with(STAR_PREFIX)
        })
        .map(str::to_string)
        .collect();

    match triage.flag {
        CullFlag::Picked => kept.push(PICK_TAG.to_string()),
        CullFlag::Rejected => kept.push(REJECT_TAG.to_string()),
        CullFlag::Unflagged => {}
    }
    if (1..=5).contains(&triage.rating) {
        kept.push(format!("{STAR_PREFIX}{}", triage.rating));
    }
    kept.join(",")
}

#[cfg(unix)]
pub fn read_photo_triage(path: &Path) -> PhotoTriage {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return PhotoTriage::default();
    };
    let Ok(c_name) = CString::new(XDG_TAGS_ATTR) else {
        return PhotoTriage::default();
    };

    // SAFETY: valid NUL-terminated C strings passed to libc::getxattr; buffer size checked.
    let len = unsafe { libc::getxattr(c_path.as_ptr(), c_name.as_ptr(), std::ptr::null_mut(), 0) };
    if len <= 0 || len > 16 * 1024 {
        return PhotoTriage::default();
    }
    let mut buf = vec![0u8; len as usize];
    let read = unsafe {
        libc::getxattr(
            c_path.as_ptr(),
            c_name.as_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    if read <= 0 {
        return PhotoTriage::default();
    }
    buf.truncate(read as usize);
    let raw = String::from_utf8_lossy(&buf);
    parse_triage_from_xdg_tags(&raw)
}

#[cfg(not(unix))]
pub fn read_photo_triage(_path: &Path) -> PhotoTriage {
    PhotoTriage::default()
}

#[cfg(unix)]
fn read_raw_xdg_tags(c_path: &std::ffi::CStr, c_name: &std::ffi::CStr) -> Option<String> {
    let len = unsafe { libc::getxattr(c_path.as_ptr(), c_name.as_ptr(), std::ptr::null_mut(), 0) };
    if len <= 0 || len > 16 * 1024 {
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    let read = unsafe {
        libc::getxattr(
            c_path.as_ptr(),
            c_name.as_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    if read <= 0 {
        return None;
    }
    buf.truncate(read as usize);
    Some(String::from_utf8_lossy(&buf).into_owned())
}

#[cfg(unix)]
pub fn write_photo_triage(path: &Path, triage: PhotoTriage) -> Result<(), LumenError> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| LumenError::Interop("invalid path for xattr".into()))?;
    let c_name = CString::new(XDG_TAGS_ATTR)
        .map_err(|_| LumenError::Interop("invalid xattr name".into()))?;

    let existing = read_raw_xdg_tags(&c_path, &c_name);
    let merged = merge_triage_into_xdg_tags(existing.as_deref(), triage);

    if merged.is_empty() {
        let rc = unsafe { libc::removexattr(c_path.as_ptr(), c_name.as_ptr()) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            let raw = err.raw_os_error().unwrap_or(0);
            if raw != libc::ENODATA && raw != libc::ENOTSUP && raw != libc::EOPNOTSUPP {
                return Err(LumenError::Interop(format!("failed to clear tags: {err}")));
            }
        }
        return Ok(());
    }

    let bytes = merged.as_bytes();
    let rc = unsafe {
        libc::setxattr(
            c_path.as_ptr(),
            c_name.as_ptr(),
            bytes.as_ptr().cast(),
            bytes.len(),
            0,
        )
    };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        let raw = err.raw_os_error().unwrap_or(0);
        if raw == libc::ENOTSUP || raw == libc::EOPNOTSUPP {
            return Err(LumenError::Interop(
                "filesystem does not support extended attributes (user.xdg.tags)".into(),
            ));
        }
        return Err(LumenError::Interop(format!("failed to save tags: {err}")));
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn write_photo_triage(_path: &Path, _triage: PhotoTriage) -> Result<(), LumenError> {
    Err(LumenError::Interop(
        "extended attributes are only supported on Unix".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_merges_xdg_tags_preserving_unrelated_tags() {
        let merged = merge_triage_into_xdg_tags(
            Some("vacation,lumen:reject,lumen:star:2,raw"),
            PhotoTriage {
                flag: CullFlag::Picked,
                rating: 5,
            },
        );
        assert_eq!(merged, "vacation,raw,lumen:pick,lumen:star:5");
        let parsed = parse_triage_from_xdg_tags(&merged);
        assert_eq!(parsed.flag, CullFlag::Picked);
        assert_eq!(parsed.rating, 5);

        let cleared = merge_triage_into_xdg_tags(Some(&merged), PhotoTriage::default());
        assert_eq!(cleared, "vacation,raw");
    }

    #[test]
    fn xattr_roundtrip_handles_supported_or_enotsup_gracefully() {
        let tmp = std::env::temp_dir().join(format!("lumen_triage_test_{}.jpg", std::process::id()));
        std::fs::write(&tmp, b"x").unwrap();
        let desired = PhotoTriage {
            flag: CullFlag::Picked,
            rating: 4,
        };
        if write_photo_triage(&tmp, desired).is_ok() {
            assert_eq!(read_photo_triage(&tmp), desired);
            let _ = write_photo_triage(&tmp, PhotoTriage::default());
            assert_eq!(read_photo_triage(&tmp), PhotoTriage::default());
        }
        let _ = std::fs::remove_file(&tmp);
    }
}
