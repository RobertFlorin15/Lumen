use std::collections::HashMap;
use std::sync::Arc;

use gpui::{RenderImage, Window};
use image::{Frame as ImageFrame, RgbaImage};
use lumen_core::{DecodedFrame, ImageFormat, ImageKey, PixelFormat, TransformState};
use smallvec::SmallVec;

/// Default GPU sprite atlas budget managed explicitly by `GpuAtlasRegistry` (128 MiB).
pub const DEFAULT_ATLAS_BUDGET_BYTES: usize = 128 * 1024 * 1024;
const MAX_WARM_ENTRIES: usize = 6;

/// Wraps a `DecodedFrame` into a GPUI `Arc<RenderImage>` in native BGRA8 layout.
///
/// If the incoming frame is `Rgba8`, R and B are swapped once before uploading.
pub fn frame_to_render_image(frame: &DecodedFrame) -> Option<Arc<RenderImage>> {
    if frame.width == 0 || frame.height == 0 {
        return None;
    }
    let expected = (frame.width as usize).checked_mul(frame.height as usize)?.checked_mul(4)?;
    if frame.pixels.len() != expected {
        return None;
    }

    let mut bytes = frame.pixels.to_vec();
    if frame.format == PixelFormat::Rgba8 {
        for px in bytes.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
    }

    let buffer = RgbaImage::from_raw(frame.width, frame.height, bytes)?;
    let img_frame = ImageFrame::new(buffer);
    let mut frames: SmallVec<[ImageFrame; 1]> = SmallVec::new();
    frames.push(img_frame);
    Some(Arc::new(RenderImage::new(frames)))
}

/// Identifies a cached Tier-1 frame uploaded into the GPUI sprite atlas.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AtlasSlotKey {
    pub key: ImageKey,
    pub transform: TransformState,
}

/// Metadata + resident GPU handle for a Tier-1 frame in `GpuAtlasRegistry`.
#[derive(Clone)]
pub struct AtlasEntry {
    pub image: Arc<RenderImage>,
    pub frame_width: u32,
    pub frame_height: u32,
    pub native_size: (u32, u32),
    pub format: ImageFormat,
    pub has_alpha: bool,
    pub byte_len: usize,
    pub(crate) last_used: u64,
}

/// Explicit GPU texture-atlas residency tracker that enforces a strict VRAM budget
/// and releases evicted frames via `Window::drop_image(...)`.
pub struct GpuAtlasRegistry {
    budget_bytes: usize,
    used_bytes: usize,
    tick: u64,
    entries: HashMap<AtlasSlotKey, AtlasEntry>,
    pinned: Option<AtlasSlotKey>,
    pending_drops: Vec<Arc<RenderImage>>,
}

impl Default for GpuAtlasRegistry {
    fn default() -> Self {
        Self::new(DEFAULT_ATLAS_BUDGET_BYTES)
    }
}

impl GpuAtlasRegistry {
    pub fn new(budget_bytes: usize) -> Self {
        Self {
            budget_bytes,
            used_bytes: 0,
            tick: 0,
            entries: HashMap::new(),
            pinned: None,
            pending_drops: Vec::new(),
        }
    }

    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    pub fn pending_drop_count(&self) -> usize {
        self.pending_drops.len()
    }

    pub fn pin(&mut self, slot: Option<AtlasSlotKey>) {
        self.pinned = slot;
        self.evict_over_budget();
    }

    pub fn insert(&mut self, slot: AtlasSlotKey, mut entry: AtlasEntry, pin: bool) {
        if let Some(prev) = self.entries.remove(&slot) {
            self.used_bytes = self.used_bytes.saturating_sub(prev.byte_len);
            self.pending_drops.push(prev.image);
        }

        self.tick += 1;
        entry.last_used = self.tick;
        self.used_bytes = self.used_bytes.saturating_add(entry.byte_len);
        self.entries.insert(slot.clone(), entry);
        if pin {
            self.pinned = Some(slot);
        }
        self.evict_over_budget();
    }

    pub fn get(&mut self, slot: &AtlasSlotKey) -> Option<&AtlasEntry> {
        self.tick += 1;
        let t = self.tick;
        let entry = self.entries.get_mut(slot)?;
        entry.last_used = t;
        Some(entry)
    }

    /// Finds any cached frame for `key` matching `transform` (used for instant arrow-key swap).
    pub fn get_for_key_and_transform(
        &mut self,
        key: &ImageKey,
        transform: TransformState,
    ) -> Option<AtlasEntry> {
        let slot = AtlasSlotKey {
            key: key.clone(),
            transform,
        };
        self.get(&slot).cloned()
    }

    pub fn remove_key(&mut self, key: &ImageKey) {
        let to_remove: Vec<AtlasSlotKey> = self
            .entries
            .keys()
            .filter(|s| &s.key == key)
            .cloned()
            .collect();
        for slot in to_remove {
            if self.pinned.as_ref() == Some(&slot) {
                self.pinned = None;
            }
            if let Some(removed) = self.entries.remove(&slot) {
                self.used_bytes = self.used_bytes.saturating_sub(removed.byte_len);
                self.pending_drops.push(removed.image);
            }
        }
    }

    pub fn remove_path(&mut self, path: &std::path::Path) {
        let to_remove: Vec<AtlasSlotKey> = self
            .entries
            .keys()
            .filter(|s| s.key.path == path)
            .cloned()
            .collect();
        for slot in to_remove {
            if self.pinned.as_ref() == Some(&slot) {
                self.pinned = None;
            }
            if let Some(removed) = self.entries.remove(&slot) {
                self.used_bytes = self.used_bytes.saturating_sub(removed.byte_len);
                self.pending_drops.push(removed.image);
            }
        }
    }

    /// Drops all evicted `RenderImage` handles from the window's GPU sprite atlas.
    pub fn flush_drops(&mut self, window: &mut Window) {
        for image in self.pending_drops.drain(..) {
            let _ = window.drop_image(image);
        }
    }

    fn evict_over_budget(&mut self) {
        while self.used_bytes > self.budget_bytes || self.entries.len() > MAX_WARM_ENTRIES {
            let victim = self
                .entries
                .iter()
                .filter(|(k, _)| self.pinned.as_ref() != Some(*k))
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone());
            match victim {
                Some(k) => {
                    if let Some(removed) = self.entries.remove(&k) {
                        self.used_bytes = self.used_bytes.saturating_sub(removed.byte_len);
                        self.pending_drops.push(removed.image);
                    }
                }
                None => break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn make_frame(w: u32, h: u32, format: PixelFormat) -> DecodedFrame {
        DecodedFrame {
            width: w,
            height: h,
            format,
            pixels: Arc::from([10, 20, 30, 255].repeat((w * h) as usize)),
            delay: None,
        }
    }

    #[test]
    fn frame_wraps_to_render_image_in_bgra() {
        let f_bgra = make_frame(4, 2, PixelFormat::Bgra8);
        let ri = frame_to_render_image(&f_bgra).unwrap();
        assert_eq!(ri.as_bytes(0).unwrap()[0..4], [10, 20, 30, 255]);

        let f_rgba = make_frame(4, 2, PixelFormat::Rgba8);
        let ri_swapped = frame_to_render_image(&f_rgba).unwrap();
        assert_eq!(ri_swapped.as_bytes(0).unwrap()[0..4], [30, 20, 10, 255]);
    }

    #[test]
    fn atlas_registry_evicts_lru_and_queues_drops() {
        let mut reg = GpuAtlasRegistry::new(100);
        let mk = |name: &str, bytes: usize| {
            let f = make_frame(2, 2, PixelFormat::Bgra8);
            let slot = AtlasSlotKey {
                key: ImageKey::from_path_only(PathBuf::from(name)),
                transform: TransformState::default(),
            };
            let entry = AtlasEntry {
                image: frame_to_render_image(&f).unwrap(),
                frame_width: 2,
                frame_height: 2,
                native_size: (2, 2),
                format: ImageFormat::Png,
                has_alpha: false,
                byte_len: bytes,
                last_used: 0,
            };
            (slot, entry)
        };

        let (s1, e1) = mk("a.png", 40);
        let (s2, e2) = mk("b.png", 40);
        let (s3, e3) = mk("c.png", 40);
        reg.insert(s1.clone(), e1, true);
        reg.insert(s2.clone(), e2, false);
        reg.insert(s3.clone(), e3, false);

        assert!(reg.get(&s1).is_some()); // pinned
        assert!(reg.get(&s2).is_none()); // evicted
        assert!(reg.get(&s3).is_some());
        assert_eq!(reg.pending_drop_count(), 1);
    }
}
