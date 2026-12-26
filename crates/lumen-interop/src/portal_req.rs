use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::Poll;

use futures_core::Stream;
use lumen_core::LumenError;
use percent_encoding::percent_decode_str;
use zbus::{Connection, OwnedVariant, Variant};

pub(crate) const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
pub(crate) const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
pub(crate) const REQUEST_IFACE: &str = "org.freedesktop.portal.Request";

static TOKEN_SEQ: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_handle_token(prefix: &str) -> String {
    let seq = TOKEN_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}_{}_{seq}", std::process::id())
}

pub(crate) fn next_temp_seq() -> u64 {
    TOKEN_SEQ.fetch_add(1, Ordering::Relaxed)
}

pub(crate) fn request_object_path(conn: &Connection, token: &str) -> Result<String, LumenError> {
    let unique = conn
        .unique_name()
        .ok_or_else(|| LumenError::Interop("D-Bus connection has no unique name".into()))?;
    let cleaned = unique.as_str().trim_start_matches(':').replace('.', "_");
    Ok(format!(
        "/org/freedesktop/portal/desktop/request/{cleaned}/{token}"
    ))
}

pub(crate) async fn await_portal_response(
    stream: &mut (impl Stream<Item = zbus::Message> + Unpin),
    label: &str,
) -> Result<(u32, HashMap<String, OwnedVariant>), LumenError> {
    let msg = std::future::poll_fn(|cx| match Pin::new(&mut *stream).poll_next(cx) {
        Poll::Ready(Some(m)) => Poll::Ready(Some(m)),
        Poll::Ready(None) => Poll::Ready(None),
        Poll::Pending => Poll::Pending,
    })
    .await
    .ok_or_else(|| LumenError::Interop(format!("{label} request stream closed early")))?;

    msg.body()
        .deserialize::<(u32, HashMap<String, OwnedVariant>)>()
        .map_err(|e| LumenError::Interop(format!("invalid {label} response: {e}")))
}

/// Decodes a `file://` URI (supporting `localhost` host and UTF-8 percent encoding) into a `PathBuf`.
pub(crate) fn parse_file_uri(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let path_part = if let Some(after_host) = rest.strip_prefix("localhost/") {
        format!("/{after_host}")
    } else if rest.starts_with('/') {
        rest.to_string()
    } else {
        return None;
    };
    let decoded: Vec<u8> = percent_decode_str(&path_part).collect();
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(PathBuf::from(OsString::from_vec(decoded)))
    }
    #[cfg(not(unix))]
    {
        Some(PathBuf::from(String::from_utf8_lossy(&decoded).into_owned()))
    }
}

/// Encodes a directory path as NUL-terminated bytes (`ay`) as expected by `FileChooser` `current_folder`.
pub(crate) fn path_to_nul_bytes(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let mut bytes = path.as_os_str().as_bytes().to_vec();
        bytes.push(0);
        bytes
    }
    #[cfg(not(unix))]
    {
        let mut bytes = path.to_string_lossy().as_bytes().to_vec();
        bytes.push(0);
        bytes
    }
}

/// Extracts `uris` (`as`) from a portal Response dictionary, tolerating nested `Variant` wrappers.
pub(crate) fn extract_response_uris(results: &HashMap<String, OwnedVariant>) -> Vec<String> {
    let Some(raw) = results.get("uris") else {
        return Vec::new();
    };
    let unwrapped_owned = raw.downcast_ref::<Variant<'_>>().ok();
    let unwrapped: &Variant<'_> = match unwrapped_owned.as_ref() {
        Some(v) => v,
        None => raw,
    };
    if let Variant::Array(arr) = unwrapped {
        return arr
            .iter()
            .filter_map(|item| {
                item.downcast_ref::<String>()
                    .ok()
                    .or_else(|| item.downcast_ref::<&str>().ok().map(str::to_string))
            })
            .collect();
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_file_uri_handles_spaces_utf8_localhost_and_rejects_http() {
        assert_eq!(
            parse_file_uri("file:///home/user/my%20photo.jpg"),
            Some(PathBuf::from("/home/user/my photo.jpg"))
        );
        assert_eq!(
            parse_file_uri("file://localhost/tmp/poz%C4%83.webp"),
            Some(PathBuf::from("/tmp/poză.webp"))
        );
        assert_eq!(parse_file_uri("https://example.com/a.jpg"), None);
        assert_eq!(parse_file_uri("file://remote/share/a.jpg"), None);
    }

    #[test]
    fn path_to_nul_bytes_terminates_with_zero() {
        let bytes = path_to_nul_bytes(Path::new("/tmp/pics"));
        assert_eq!(bytes, b"/tmp/pics\0");
    }
}
