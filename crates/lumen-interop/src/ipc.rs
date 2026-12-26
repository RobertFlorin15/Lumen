use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use lumen_core::LumenError;
use percent_encoding::{AsciiSet, CONTROLS, percent_decode, percent_encode};

const IPC_ENCODE_SET: &AsciiSet = &CONTROLS.add(b' ').add(b'\t').add(b'%').add(b'\n').add(b'\r');
const IPC_IO_TIMEOUT: Duration = Duration::from_millis(200);

/// Request forwarded from a secondary `lumen --reuse` invocation to the primary instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpcRequest {
    pub paths: Vec<PathBuf>,
    pub start_compare: bool,
}

/// Returns the per-user Unix domain socket path for single-instance hand-off.
pub fn ipc_socket_path() -> PathBuf {
    if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(runtime_dir).join("lumen.sock");
    }
    // SAFETY: `getuid` has no preconditions and always succeeds.
    let uid = unsafe { libc::getuid() };
    std::env::temp_dir().join(format!("lumen-{uid}.sock"))
}

/// Serializes an `IpcRequest` as a single newline-terminated tab-separated record.
pub fn encode_ipc_request(req: &IpcRequest) -> String {
    let mut line = String::from(if req.start_compare { "OPEN\t1" } else { "OPEN\t0" });
    for path in &req.paths {
        let raw = path.as_os_str().as_bytes();
        let encoded = percent_encode(raw, IPC_ENCODE_SET).to_string();
        line.push('\t');
        line.push_str(&encoded);
    }
    line.push('\n');
    line
}

/// Parses a single IPC record produced by `encode_ipc_request`.
pub fn decode_ipc_request(line: &str) -> Option<IpcRequest> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    let mut parts = trimmed.split('\t');
    if parts.next()? != "OPEN" {
        return None;
    }
    let start_compare = match parts.next()? {
        "1" => true,
        "0" => false,
        _ => return None,
    };
    let mut paths = Vec::new();
    for part in parts {
        if part.is_empty() {
            continue;
        }
        let decoded = percent_decode(part.as_bytes()).collect::<Vec<u8>>();
        paths.push(PathBuf::from(OsString::from_vec(decoded)));
    }
    if paths.is_empty() {
        return None;
    }
    Some(IpcRequest {
        paths,
        start_compare,
    })
}

/// Attempts to forward `req` to an already-running primary instance at the default socket path.
pub fn try_send_to_running_instance(req: &IpcRequest) -> bool {
    try_send_to_socket(&ipc_socket_path(), req)
}

/// Attempts to forward `req` to the Unix domain socket at `socket_path` with a 200 ms timeout.
pub fn try_send_to_socket(socket_path: &Path, req: &IpcRequest) -> bool {
    let Ok(mut stream) = UnixStream::connect(socket_path) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(IPC_IO_TIMEOUT));
    let _ = stream.set_read_timeout(Some(IPC_IO_TIMEOUT));
    let payload = encode_ipc_request(req);
    if stream.write_all(payload.as_bytes()).is_err() {
        return false;
    }
    let _ = stream.flush();
    let mut ack = [0u8; 2];
    let _ = std::io::Read::read(&mut stream, &mut ack);
    true
}

/// RAII handle owning the single-instance Unix socket and its background listener thread.
pub struct IpcServerGuard {
    socket_path: PathBuf,
    stop: Arc<AtomicBool>,
    owns_socket: bool,
    thread: Option<thread::JoinHandle<()>>,
}

impl Drop for IpcServerGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if self.owns_socket {
            // Wake the blocking `accept()` loop cleanly.
            let _ = UnixStream::connect(&self.socket_path);
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        if self.owns_socket {
            let _ = fs::remove_file(&self.socket_path);
        }
    }
}

/// Starts the single-instance Unix domain socket listener at the default socket path.
pub fn start_ipc_listener(
    on_request: Box<dyn Fn(IpcRequest) + Send + Sync>,
) -> Result<IpcServerGuard, LumenError> {
    start_ipc_listener_at(ipc_socket_path(), on_request)
}

/// Starts the single-instance Unix domain socket listener at `socket_path`.
pub fn start_ipc_listener_at(
    socket_path: PathBuf,
    on_request: Box<dyn Fn(IpcRequest) + Send + Sync>,
) -> Result<IpcServerGuard, LumenError> {
    if socket_path.exists() {
        if UnixStream::connect(&socket_path).is_ok() {
            return Err(LumenError::Interop(
                "another Lumen IPC listener is already active".into(),
            ));
        }
        let _ = fs::remove_file(&socket_path);
    }

    if let Some(parent) = socket_path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    let listener = UnixListener::bind(&socket_path)
        .map_err(|e| LumenError::Interop(format!("failed to bind IPC socket: {e}")))?;
    let _ = fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600));

    let stop = Arc::new(AtomicBool::new(false));
    let stop_worker = Arc::clone(&stop);

    let handle = thread::Builder::new()
        .name("lumen-ipc".to_string())
        .spawn(move || {
            for incoming in listener.incoming() {
                if stop_worker.load(Ordering::Acquire) {
                    break;
                }
                let mut stream = match incoming {
                    Ok(s) => s,
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => break,
                };
                if stop_worker.load(Ordering::Acquire) {
                    break;
                }
                let _ = stream.set_read_timeout(Some(IPC_IO_TIMEOUT));
                let _ = stream.set_write_timeout(Some(IPC_IO_TIMEOUT));
                let mut line = String::new();
                if BufReader::new(&stream).read_line(&mut line).is_ok()
                    && let Some(req) = decode_ipc_request(&line)
                {
                    on_request(req);
                    let _ = stream.write_all(b"OK");
                }
            }
        })
        .map_err(|e| {
            let _ = fs::remove_file(&socket_path);
            LumenError::Interop(format!("failed to spawn IPC thread: {e}"))
        })?;

    Ok(IpcServerGuard {
        socket_path,
        stop,
        owns_socket: true,
        thread: Some(handle),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn ipc_codec_roundtrips_unicode_spaces_tabs_and_compare_flag() {
        let req = IpcRequest {
            paths: vec![
                PathBuf::from("/tmp/my photo 1.jpg"),
                PathBuf::from("/tmp/poză\t2%.png"),
            ],
            start_compare: true,
        };
        let encoded = encode_ipc_request(&req);
        assert!(encoded.ends_with('\n'));
        assert_eq!(decode_ipc_request(&encoded), Some(req));

        let single = IpcRequest {
            paths: vec![PathBuf::from("/home/user/a.webp")],
            start_compare: false,
        };
        assert_eq!(decode_ipc_request(&encode_ipc_request(&single)), Some(single));

        assert_eq!(decode_ipc_request(""), None);
        assert_eq!(decode_ipc_request("BAD\t0\t/tmp/a.jpg\n"), None);
        assert_eq!(decode_ipc_request("OPEN\t2\t/tmp/a.jpg\n"), None);
        assert_eq!(decode_ipc_request("OPEN\t0\t\n"), None);
    }

    #[test]
    fn ipc_listener_roundtrips_and_recovers_stale_socket() {
        let sock = std::env::temp_dir().join(format!(
            "lumen-ipc-test-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // Create a stale regular file at the socket path first.
        fs::write(&sock, b"stale").unwrap();

        let (tx, rx) = mpsc::channel();
        let guard = start_ipc_listener_at(
            sock.clone(),
            Box::new(move |req| {
                let _ = tx.send(req);
            }),
        )
        .expect("listener should remove stale socket and bind");

        let req = IpcRequest {
            paths: vec![
                PathBuf::from("/tmp/alpha image.png"),
                PathBuf::from("/tmp/beta.jpg"),
            ],
            start_compare: true,
        };
        assert!(try_send_to_socket(&sock, &req));
        let received = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(received, req);

        drop(guard);
        assert!(!sock.exists(), "socket file should be removed on drop");
    }
}
