use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;
use std::sync::OnceLock;

use lumen_core::{CancellationToken, ColorSpaceInfo, LumenError};

use crate::cms::apply_icc_if_needed;

const HEIF_COLORSPACE_RGB: c_int = 1;
const HEIF_CHROMA_INTERLEAVED_RGB: c_int = 10;
const HEIF_CHROMA_INTERLEAVED_RGBA: c_int = 11;
const HEIF_CHANNEL_INTERLEAVED: c_int = 10;

#[repr(C)]
#[derive(Copy, Clone)]
struct HeifError {
    code: u32,
    subcode: u32,
    message: *const c_char,
}

impl HeifError {
    fn is_ok(self) -> bool {
        self.code == 0
    }

    fn into_message(self) -> String {
        if self.message.is_null() {
            return format!("libheif error code={} subcode={}", self.code, self.subcode);
        }
        // SAFETY: libheif returns static/owned C strings valid for the error message.
        unsafe { CStr::from_ptr(self.message) }
            .to_string_lossy()
            .into_owned()
    }
}

#[repr(C)]
struct HeifContextOpaque {
    _private: [u8; 0],
}
#[repr(C)]
struct HeifImageHandleOpaque {
    _private: [u8; 0],
}
#[repr(C)]
struct HeifImageOpaque {
    _private: [u8; 0],
}

type FnHeifInit = unsafe extern "C" fn(*mut c_void) -> HeifError;
type FnHeifGetVersion = unsafe extern "C" fn() -> *const c_char;
type FnHeifContextAlloc = unsafe extern "C" fn() -> *mut HeifContextOpaque;
type FnHeifContextFree = unsafe extern "C" fn(*mut HeifContextOpaque);
type FnHeifContextReadFromMemoryNoCopy = unsafe extern "C" fn(
    *mut HeifContextOpaque,
    *const c_void,
    usize,
    *const c_void,
) -> HeifError;
type FnHeifContextGetPrimaryImageHandle =
    unsafe extern "C" fn(*mut HeifContextOpaque, *mut *mut HeifImageHandleOpaque) -> HeifError;
type FnHeifImageHandleRelease = unsafe extern "C" fn(*const HeifImageHandleOpaque);
type FnHeifImageHandleHasAlphaChannel = unsafe extern "C" fn(*const HeifImageHandleOpaque) -> c_int;
type FnHeifImageHandleGetRawColorProfileSize =
    unsafe extern "C" fn(*const HeifImageHandleOpaque) -> usize;
type FnHeifImageHandleGetRawColorProfile =
    unsafe extern "C" fn(*const HeifImageHandleOpaque, *mut c_void) -> HeifError;
type FnHeifDecodeImage = unsafe extern "C" fn(
    *const HeifImageHandleOpaque,
    *mut *mut HeifImageOpaque,
    c_int,
    c_int,
    *const c_void,
) -> HeifError;
type FnHeifImageGetWidth = unsafe extern "C" fn(*const HeifImageOpaque, c_int) -> c_int;
type FnHeifImageGetHeight = unsafe extern "C" fn(*const HeifImageOpaque, c_int) -> c_int;
type FnHeifImageGetPlaneReadonly =
    unsafe extern "C" fn(*const HeifImageOpaque, c_int, *mut c_int) -> *const u8;
type FnHeifImageRelease = unsafe extern "C" fn(*const HeifImageOpaque);

struct LibHeif {
    _handle: usize,
    get_version: FnHeifGetVersion,
    context_alloc: FnHeifContextAlloc,
    context_free: FnHeifContextFree,
    read_from_memory_no_copy: FnHeifContextReadFromMemoryNoCopy,
    get_primary_image_handle: FnHeifContextGetPrimaryImageHandle,
    image_handle_release: FnHeifImageHandleRelease,
    has_alpha_channel: FnHeifImageHandleHasAlphaChannel,
    get_raw_color_profile_size: FnHeifImageHandleGetRawColorProfileSize,
    get_raw_color_profile: FnHeifImageHandleGetRawColorProfile,
    decode_image: FnHeifDecodeImage,
    image_get_width: FnHeifImageGetWidth,
    image_get_height: FnHeifImageGetHeight,
    image_get_plane_readonly: FnHeifImageGetPlaneReadonly,
    image_release: FnHeifImageRelease,
}

// SAFETY: libheif C API handles initialized via `heif_init` are thread-safe to invoke across threads
// when each decode uses its own context/handle/image objects.
unsafe impl Send for LibHeif {}
unsafe impl Sync for LibHeif {}

unsafe fn load_sym<T: Copy>(handle: *mut c_void, name: &CStr) -> Result<T, String> {
    // SAFETY: caller provides a valid dlopen handle and null-terminated symbol name.
    let ptr = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if ptr.is_null() {
        return Err(format!("missing symbol '{}' in libheif.so.1", name.to_string_lossy()));
    }
    // SAFETY: caller matches the exact C function pointer signature `T`.
    Ok(unsafe { std::mem::transmute_copy(&ptr) })
}

static LIBHEIF: OnceLock<Result<LibHeif, String>> = OnceLock::new();

fn libheif() -> Result<&'static LibHeif, LumenError> {
    let loaded = LIBHEIF.get_or_init(|| {
        // SAFETY: `libheif.so.1` is a standard system library; RTLD_LAZY|RTLD_LOCAL isolates symbols.
        let handle = unsafe { libc::dlopen(c"libheif.so.1".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        if handle.is_null() {
            return Err(
                "libheif.so.1 not available (install libheif1 + libheif-plugin-libde265)".into(),
            );
        }

        // SAFETY: all symbol names and function pointer signatures match libheif 1.x stable C ABI.
        unsafe {
            let init: FnHeifInit = load_sym(handle, c"heif_init")?;
            let err = init(ptr::null_mut());
            if !err.is_ok() {
                return Err(format!("heif_init failed: {}", err.into_message()));
            }
            Ok(LibHeif {
                _handle: handle as usize,
                get_version: load_sym(handle, c"heif_get_version")?,
                context_alloc: load_sym(handle, c"heif_context_alloc")?,
                context_free: load_sym(handle, c"heif_context_free")?,
                read_from_memory_no_copy: load_sym(
                    handle,
                    c"heif_context_read_from_memory_without_copy",
                )?,
                get_primary_image_handle: load_sym(
                    handle,
                    c"heif_context_get_primary_image_handle",
                )?,
                image_handle_release: load_sym(handle, c"heif_image_handle_release")?,
                has_alpha_channel: load_sym(handle, c"heif_image_handle_has_alpha_channel")?,
                get_raw_color_profile_size: load_sym(
                    handle,
                    c"heif_image_handle_get_raw_color_profile_size",
                )?,
                get_raw_color_profile: load_sym(handle, c"heif_image_handle_get_raw_color_profile")?,
                decode_image: load_sym(handle, c"heif_decode_image")?,
                image_get_width: load_sym(handle, c"heif_image_get_width")?,
                image_get_height: load_sym(handle, c"heif_image_get_height")?,
                image_get_plane_readonly: load_sym(handle, c"heif_image_get_plane_readonly")?,
                image_release: load_sym(handle, c"heif_image_release")?,
            })
        }
    });

    loaded
        .as_ref()
        .map_err(|msg| LumenError::UnsupportedFormat(msg.clone()))
}

struct ContextGuard<'a> {
    api: &'a LibHeif,
    ptr: *mut HeifContextOpaque,
}
impl Drop for ContextGuard<'_> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: pointer allocated by `heif_context_alloc`.
            unsafe { (self.api.context_free)(self.ptr) };
        }
    }
}

struct HandleGuard<'a> {
    api: &'a LibHeif,
    ptr: *mut HeifImageHandleOpaque,
}
impl Drop for HandleGuard<'_> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: pointer returned by `heif_context_get_primary_image_handle`.
            unsafe { (self.api.image_handle_release)(self.ptr) };
        }
    }
}

struct ImageGuard<'a> {
    api: &'a LibHeif,
    ptr: *mut HeifImageOpaque,
}
impl Drop for ImageGuard<'_> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: pointer returned by `heif_decode_image`.
            unsafe { (self.api.image_release)(self.ptr) };
        }
    }
}

/// Returns the loaded `libheif` version string if `libheif.so.1` is available on the system.
pub fn heif_version_string() -> Option<String> {
    let api = libheif().ok()?;
    // SAFETY: `heif_get_version` returns a static null-terminated ASCII string.
    let ptr = unsafe { (api.get_version)() };
    if ptr.is_null() {
        return None;
    }
    Some(unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned())
}

/// Decodes a HEIC/HEIF image via lazily loaded `libheif.so.1` into tightly packed BGRA8.
///
/// `libheif` automatically applies ISOBMFF `irot`/`imir` orientation transforms during decode.
pub fn decode_heif_bgra(
    bytes: &[u8],
    apply_icc: bool,
    cancel: &CancellationToken,
) -> Result<(u32, u32, Vec<u8>, bool, ColorSpaceInfo), LumenError> {
    if cancel.is_cancelled() {
        return Err(LumenError::Cancelled);
    }
    let api = libheif()?;

    // SAFETY: context/handle/image pointers are owned exclusively by RAII drop guards, and
    // `bytes` remains alive and immutable for the entire duration of `ContextGuard`.
    let ctx_ptr = unsafe { (api.context_alloc)() };
    if ctx_ptr.is_null() {
        return Err(LumenError::Decode("heif_context_alloc returned null".into()));
    }
    let ctx = ContextGuard { api, ptr: ctx_ptr };

    let err = unsafe {
        (api.read_from_memory_no_copy)(ctx.ptr, bytes.as_ptr().cast(), bytes.len(), ptr::null())
    };
    if !err.is_ok() {
        return Err(LumenError::Decode(format!(
            "HEIF read failed: {}",
            err.into_message()
        )));
    }

    let mut handle_ptr: *mut HeifImageHandleOpaque = ptr::null_mut();
    let err = unsafe { (api.get_primary_image_handle)(ctx.ptr, &mut handle_ptr) };
    if !err.is_ok() || handle_ptr.is_null() {
        return Err(LumenError::Decode(format!(
            "HEIF primary handle failed: {}",
            err.into_message()
        )));
    }
    let handle = HandleGuard {
        api,
        ptr: handle_ptr,
    };

    if cancel.is_cancelled() {
        return Err(LumenError::Cancelled);
    }

    let handle_has_alpha = unsafe { (api.has_alpha_channel)(handle.ptr) } != 0;
    let icc_size = unsafe { (api.get_raw_color_profile_size)(handle.ptr) };
    let icc_profile = if icc_size > 0 && icc_size < 16 * 1024 * 1024 {
        let mut buf = vec![0u8; icc_size];
        let icc_err = unsafe { (api.get_raw_color_profile)(handle.ptr, buf.as_mut_ptr().cast()) };
        icc_err.is_ok().then_some(buf)
    } else {
        None
    };

    let chroma = if handle_has_alpha {
        HEIF_CHROMA_INTERLEAVED_RGBA
    } else {
        HEIF_CHROMA_INTERLEAVED_RGB
    };
    let mut img_ptr: *mut HeifImageOpaque = ptr::null_mut();
    let err = unsafe {
        (api.decode_image)(
            handle.ptr,
            &mut img_ptr,
            HEIF_COLORSPACE_RGB,
            chroma,
            ptr::null(),
        )
    };
    if !err.is_ok() || img_ptr.is_null() {
        return Err(LumenError::Decode(format!(
            "HEIF decode failed: {}",
            err.into_message()
        )));
    }
    let img = ImageGuard { api, ptr: img_ptr };

    if cancel.is_cancelled() {
        return Err(LumenError::Cancelled);
    }

    let w_i = unsafe { (api.image_get_width)(img.ptr, HEIF_CHANNEL_INTERLEAVED) };
    let h_i = unsafe { (api.image_get_height)(img.ptr, HEIF_CHANNEL_INTERLEAVED) };
    if w_i <= 0 || h_i <= 0 {
        return Err(LumenError::Decode("HEIF decoded invalid dimensions".into()));
    }
    let width = w_i as u32;
    let height = h_i as u32;

    let mut stride_i: c_int = 0;
    let plane_ptr =
        unsafe { (api.image_get_plane_readonly)(img.ptr, HEIF_CHANNEL_INTERLEAVED, &mut stride_i) };
    if plane_ptr.is_null() || stride_i <= 0 {
        return Err(LumenError::Decode("HEIF interleaved plane missing".into()));
    }
    let stride = stride_i as usize;
    let w_usz = width as usize;
    let h_usz = height as usize;
    let src_bpp = if handle_has_alpha { 4usize } else { 3usize };
    if stride < w_usz * src_bpp {
        return Err(LumenError::Decode("HEIF stride smaller than row width".into()));
    }

    let mut bgra = vec![0u8; w_usz * h_usz * 4];
    for y in 0..h_usz {
        // SAFETY: `plane_ptr` holds at least `h_usz * stride` readable bytes for `ImageGuard`.
        let src_row = unsafe { std::slice::from_raw_parts(plane_ptr.add(y * stride), w_usz * src_bpp) };
        let dst_row = &mut bgra[y * w_usz * 4..(y + 1) * w_usz * 4];
        if handle_has_alpha {
            for (dst, src) in dst_row
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src_row.as_chunks::<4>().0)
            {
                *dst = [src[2], src[1], src[0], src[3]];
            }
        } else {
            for (dst, src) in dst_row
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src_row.as_chunks::<3>().0)
            {
                *dst = [src[2], src[1], src[0], 255];
            }
        }
    }

    let color_space = apply_icc_if_needed(icc_profile.as_deref(), &mut bgra, apply_icc);
    let has_alpha = handle_has_alpha && bgra.as_chunks::<4>().0.iter().any(|p| p[3] < 255);
    Ok((width, height, bgra, has_alpha, color_space))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_core::GenerationTracker;

    #[test]
    fn libheif_loads_and_rejects_corrupt_bytes_gracefully() {
        let Some(ver) = heif_version_string() else {
            return;
        };
        assert!(!ver.is_empty());
        let err = decode_heif_bgra(
            b"\x00\x00\x00\x18ftypheic\x00\x00\x00\x00heic",
            false,
            &GenerationTracker::never_cancelled(),
        );
        assert!(matches!(err, Err(LumenError::Decode(_))));
    }
}
