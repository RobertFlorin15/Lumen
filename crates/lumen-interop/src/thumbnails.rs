use std::fs::{self, OpenOptions};
use std::io::BufWriter;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use lumen_core::{DecodedFrame, ImageKey, LumenError, PixelFormat, ThumbnailSize};
use md5::{Digest, Md5};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_encode};

/// Matches GLib `g_filename_to_uri` / Freedesktop Thumbnail Managing Standard rules:
/// keep RFC 3986 unreserved characters (`-`, `_`, `.`, `~`) and `/` unescaped.
const URI_PATH_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'/')
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Freedesktop Thumbnail Managing Standard (`0.9.0`) shared cache stored at
/// `$XDG_CACHE_HOME/thumbnails/{normal,large}/<md5>.png`.
#[derive(Debug, Clone)]
pub struct FreedesktopThumbnailCache {
    base_dir: PathBuf,
}

impl Default for FreedesktopThumbnailCache {
    fn default() -> Self {
        Self::new()
    }
}

impl FreedesktopThumbnailCache {
    pub fn new() -> Self {
        let base = std::env::var_os("XDG_CACHE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join(".cache"))
            })
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        Self::with_base_dir(base.join("thumbnails"))
    }

    pub fn with_base_dir(base_dir: PathBuf) -> Self {
        Self { base_dir }
    }

    /// Formats a canonical `file://` URI matching the Freedesktop Thumbnail spec.
    pub fn canonical_file_uri(path: &Path) -> String {
        let abs = if path.is_absolute() {
            path.to_path_buf()
        } else {
            fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
        };
        let encoded = percent_encode(abs.as_os_str().as_bytes(), URI_PATH_ENCODE_SET);
        format!("file://{encoded}")
    }

    /// Computes `<md5(uri)>.png` in lowercase hexadecimal.
    pub fn thumbnail_filename(uri: &str) -> String {
        let digest = Md5::digest(uri.as_bytes());
        let mut out = String::with_capacity(36);
        for b in digest {
            use std::fmt::Write;
            let _ = write!(&mut out, "{b:02x}");
        }
        out.push_str(".png");
        out
    }

    fn thumb_path(&self, key: &ImageKey, size: ThumbnailSize) -> (String, PathBuf) {
        let uri = Self::canonical_file_uri(&key.path);
        let filename = Self::thumbnail_filename(&uri);
        let path = self.base_dir.join(size.subdir_name()).join(filename);
        (uri, path)
    }

    fn key_mtime_secs(key: &ImageKey) -> Option<u64> {
        key.modified
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
    }

    /// Reads and validates a cached thumbnail against `Thumb::MTime` and `Thumb::Size`.
    pub fn read(&self, key: &ImageKey, size: ThumbnailSize) -> Option<DecodedFrame> {
        let (_uri, path) = self.thumb_path(key, size);
        let file = fs::File::open(&path).ok()?;
        let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
        decoder.set_transformations(
            png::Transformations::EXPAND
                | png::Transformations::STRIP_16
                | png::Transformations::ALPHA,
        );
        let mut reader = decoder.read_info().ok()?;

        // Validate Freedesktop metadata chunks before accepting the cached bitmap.
        let mut thumb_mtime: Option<u64> = None;
        let mut thumb_size: Option<u64> = None;
        for chunk in &reader.info().uncompressed_latin1_text {
            match chunk.keyword.as_str() {
                "Thumb::MTime" => thumb_mtime = chunk.text.trim().parse::<u64>().ok(),
                "Thumb::Size" => thumb_size = chunk.text.trim().parse::<u64>().ok(),
                _ => {}
            }
        }
        if let Some(expected_mtime) = Self::key_mtime_secs(key)
            && thumb_mtime != Some(expected_mtime)
        {
            return None;
        }
        if let Some(cached_size) = thumb_size
            && key.byte_len > 0
            && cached_size != key.byte_len
        {
            return None;
        }

        let buf_len = reader.output_buffer_size()?;
        let mut buf = vec![0u8; buf_len];
        let output = reader.next_frame(&mut buf).ok()?;
        let w = output.width;
        let h = output.height;
        let raw = &buf[..output.buffer_size()];
        if raw.len() != (w as usize).checked_mul(h as usize)?.checked_mul(4)? {
            return None;
        }

        let mut bgra = raw.to_vec();
        for px in bgra.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }

        Some(DecodedFrame {
            width: w,
            height: h,
            format: PixelFormat::Bgra8,
            pixels: Arc::from(bgra),
            delay: None,
        })
    }

    /// Atomically writes a thumbnail PNG with `0o700` dir and `0o600` file permissions.
    pub fn write(
        &self,
        key: &ImageKey,
        size: ThumbnailSize,
        frame: &DecodedFrame,
    ) -> Result<(), LumenError> {
        if frame.width == 0 || frame.height == 0 {
            return Err(LumenError::Interop("cannot cache zero-sized thumbnail".into()));
        }
        let expected = (frame.width as usize)
            .saturating_mul(frame.height as usize)
            .saturating_mul(4);
        if frame.pixels.len() != expected {
            return Err(LumenError::Interop("thumbnail buffer size mismatch".into()));
        }

        let (uri, final_path) = self.thumb_path(key, size);
        let dir = final_path
            .parent()
            .ok_or_else(|| LumenError::Interop("invalid thumbnail cache path".into()))?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|e| LumenError::io(dir, e))?;

        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let file_stem = final_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("thumb");
        let tmp_path = dir.join(format!(".{file_stem}.{pid}.{seq}.tmp"));

        let mut rgba = frame.pixels.to_vec();
        if frame.format == PixelFormat::Bgra8 {
            for px in rgba.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
        }

        let write_result = (|| -> Result<(), LumenError> {
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp_path)
                .map_err(|e| LumenError::io(&tmp_path, e))?;

            let writer = BufWriter::new(file);
            let mut encoder = png::Encoder::new(writer, frame.width, frame.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_compression(png::Compression::Fast);
            encoder
                .add_text_chunk("Thumb::URI".into(), uri)
                .map_err(|e| LumenError::Interop(format!("thumbnail text chunk failed: {e}")))?;
            if let Some(mtime) = Self::key_mtime_secs(key) {
                encoder
                    .add_text_chunk("Thumb::MTime".into(), mtime.to_string())
                    .map_err(|e| LumenError::Interop(format!("thumbnail mtime chunk failed: {e}")))?;
            }
            if key.byte_len > 0 {
                encoder
                    .add_text_chunk("Thumb::Size".into(), key.byte_len.to_string())
                    .map_err(|e| LumenError::Interop(format!("thumbnail size chunk failed: {e}")))?;
            }
            let _ = encoder.add_text_chunk("Software".into(), "Lumen".into());

            let mut png_writer = encoder
                .write_header()
                .map_err(|e| LumenError::Interop(format!("thumbnail PNG header failed: {e}")))?;
            png_writer
                .write_image_data(&rgba)
                .map_err(|e| LumenError::Interop(format!("thumbnail PNG write failed: {e}")))?;
            png_writer
                .finish()
                .map_err(|e| LumenError::Interop(format!("thumbnail PNG finish failed: {e}")))?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        fs::rename(&tmp_path, &final_path).map_err(|e| {
            let _ = fs::remove_file(&tmp_path);
            LumenError::io(&final_path, e)
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("lumen_thumb_cache_{label}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn matches_freedesktop_md5_and_uri_encoding() {
        let uri = "file:///home/jens/pers/bilder/nd01.png";
        assert_eq!(
            FreedesktopThumbnailCache::thumbnail_filename(uri),
            "9bc179da61e16062bc92b40329b70ad1.png"
        );
        assert_eq!(
            FreedesktopThumbnailCache::canonical_file_uri(Path::new("/tmp/my photo_1.png")),
            "file:///tmp/my%20photo_1.png"
        );
    }

    #[test]
    fn roundtrip_and_staleness_validation() {
        let dir = unique_temp_dir("roundtrip");
        let cache = FreedesktopThumbnailCache::with_base_dir(dir.clone());
        let modified = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let key = ImageKey::from_path_and_meta(
            PathBuf::from("/tmp/sample photo.png"),
            Some(modified),
            4096,
        );
        let frame = DecodedFrame {
            width: 8,
            height: 4,
            format: PixelFormat::Bgra8,
            pixels: Arc::from([10u8, 20, 30, 255].repeat(8 * 4)),
            delay: None,
        };

        cache.write(&key, ThumbnailSize::Normal, &frame).unwrap();
        let loaded = cache.read(&key, ThumbnailSize::Normal).unwrap();
        assert_eq!((loaded.width, loaded.height), (8, 4));
        assert_eq!(loaded.format, PixelFormat::Bgra8);
        assert_eq!(&loaded.pixels[0..4], &[10, 20, 30, 255]);

        // Stale mtime invalidates cache hit.
        let stale_mtime = ImageKey::from_path_and_meta(
            key.path.clone(),
            Some(modified + Duration::from_secs(5)),
            4096,
        );
        assert!(cache.read(&stale_mtime, ThumbnailSize::Normal).is_none());

        // Stale byte_len invalidates cache hit.
        let stale_size = ImageKey::from_path_and_meta(key.path.clone(), Some(modified), 9999);
        assert!(cache.read(&stale_size, ThumbnailSize::Normal).is_none());

        let _ = fs::remove_dir_all(&dir);
    }
}
