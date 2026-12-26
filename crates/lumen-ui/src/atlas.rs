use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use gpui::{RenderImage, Window};
use image::{Delay, Frame as ImageFrame, RgbaImage};
use lumen_core::{
    ColorSpaceInfo, DecodedFrame, ImageFormat, ImageKey, PixelFormat, TileCoord, TransformState,
};
use smallvec::SmallVec;

/// Default GPU sprite atlas budget managed explicitly by `GpuAtlasRegistry` (128 MiB).
pub const DEFAULT_ATLAS_BUDGET_BYTES: usize = 128 * 1024 * 1024;
const MAX_WARM_ENTRIES: usize = 6;
const MAX_TILE_ENTRIES: usize = 64;
const MAX_THUMB_ENTRIES: usize = 256;

/// Wraps a `DecodedFrame` into a GPUI `Arc<RenderImage>` in native BGRA8 layout.
pub fn frame_to_render_image(frame: &DecodedFrame) -> Option<Arc<RenderImage>> {
    let img_frame = decoded_to_image_frame(frame)?;
    let mut frames: SmallVec<[ImageFrame; 1]> = SmallVec::new();
    frames.push(img_frame);
    Some(Arc::new(RenderImage::new(frames)))
}

/// Moves a `DecodedFrame` into a GPUI `Arc<RenderImage>` without copying when uniquely owned.
pub fn into_render_image(frame: DecodedFrame) -> Option<Arc<RenderImage>> {
    let img_frame = into_image_frame(frame)?;
    let mut frames: SmallVec<[ImageFrame; 1]> = SmallVec::new();
    frames.push(img_frame);
    Some(Arc::new(RenderImage::new(frames)))
}

/// Wraps multiple animation frames into a single multi-frame `Arc<RenderImage>` so
/// `window.drop_image(...)` releases all frames atomically.
pub fn frames_to_render_image(frames: &[DecodedFrame]) -> Option<(Arc<RenderImage>, Vec<Duration>)> {
    if frames.is_empty() {
        return None;
    }
    let mut packed: SmallVec<[ImageFrame; 1]> = SmallVec::with_capacity(frames.len());
    let mut delays = Vec::with_capacity(frames.len());
    for f in frames {
        let img_frame = decoded_to_image_frame(f)?;
        delays.push(f.delay.unwrap_or(Duration::from_millis(100)));
        packed.push(img_frame);
    }
    Some((Arc::new(RenderImage::new(packed)), delays))
}

/// Moves multiple animation frames into a single multi-frame `Arc<RenderImage>` without copying
/// uniquely owned buffers.
pub fn into_frames_render_image(
    frames: Vec<DecodedFrame>,
) -> Option<(Arc<RenderImage>, Vec<Duration>)> {
    if frames.is_empty() {
        return None;
    }
    let mut packed: SmallVec<[ImageFrame; 1]> = SmallVec::with_capacity(frames.len());
    let mut delays = Vec::with_capacity(frames.len());
    for f in frames {
        let delay = f.delay.unwrap_or(Duration::from_millis(100));
        let img_frame = into_image_frame(f)?;
        delays.push(delay);
        packed.push(img_frame);
    }
    Some((Arc::new(RenderImage::new(packed)), delays))
}

fn into_image_frame(frame: DecodedFrame) -> Option<ImageFrame> {
    if frame.width == 0 || frame.height == 0 {
        return None;
    }
    let expected = (frame.width as usize)
        .checked_mul(frame.height as usize)?
        .checked_mul(4)?;
    if frame.pixels.len() != expected {
        return None;
    }

    let mut bytes = Arc::try_unwrap(frame.pixels).unwrap_or_else(|arc| (*arc).clone());
    if frame.format == PixelFormat::Rgba8 {
        for px in bytes.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
    }

    let buffer = RgbaImage::from_raw(frame.width, frame.height, bytes)?;
    let delay = Delay::from_saturating_duration(frame.delay.unwrap_or(Duration::from_millis(100)));
    Some(ImageFrame::from_parts(buffer, 0, 0, delay))
}

fn decoded_to_image_frame(frame: &DecodedFrame) -> Option<ImageFrame> {
    if frame.width == 0 || frame.height == 0 {
        return None;
    }
    let expected = (frame.width as usize)
        .checked_mul(frame.height as usize)?
        .checked_mul(4)?;
    if frame.pixels.len() != expected {
        return None;
    }

    let mut bytes = (*frame.pixels).clone();
    if frame.format == PixelFormat::Rgba8 {
        for px in bytes.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
    }

    let buffer = RgbaImage::from_raw(frame.width, frame.height, bytes)?;
    let delay = Delay::from_saturating_duration(frame.delay.unwrap_or(Duration::from_millis(100)));
    Some(ImageFrame::from_parts(buffer, 0, 0, delay))
}

/// Identifies a cached Tier-1 frame uploaded into the GPUI sprite atlas.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AtlasSlotKey {
    pub key: ImageKey,
    pub transform: TransformState,
}

/// Identifies a cached Tier-2 tile uploaded into the GPUI sprite atlas.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TileSlotKey {
    pub key: ImageKey,
    pub transform: TransformState,
    pub coord: TileCoord,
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
    pub is_vector: bool,
    pub is_raw_preview: bool,
    pub color_space: ColorSpaceInfo,
    pub anim_delays: Vec<Duration>,
    pub byte_len: usize,
    pub(crate) last_used: u64,
}

/// Metadata + resident GPU handle for a Tier-2 tile.
#[derive(Clone)]
pub struct TileAtlasEntry {
    pub image: Arc<RenderImage>,
    pub width: u32,
    pub height: u32,
    pub byte_len: usize,
    pub(crate) last_used: u64,
}

/// Metadata + resident GPU handle for a filmstrip thumbnail.
#[derive(Clone)]
pub struct ThumbAtlasEntry {
    pub image: Arc<RenderImage>,
    pub width: u32,
    pub height: u32,
    pub byte_len: usize,
    pub(crate) last_used: u64,
}

/// Unified GPU texture-atlas residency tracker enforcing a strict 128 MiB budget across
/// Tier-1 frames, Tier-2 tiles, and filmstrip thumbnails with explicit `Window::drop_image(...)`.
pub struct GpuAtlasRegistry {
    budget_bytes: usize,
    used_bytes: usize,
    tick: u64,
    entries: HashMap<AtlasSlotKey, AtlasEntry>,
    pinned: Option<AtlasSlotKey>,
    pinned_compare: Option<AtlasSlotKey>,
    tiles: HashMap<TileSlotKey, TileAtlasEntry>,
    visible_tiles: HashSet<TileSlotKey>,
    thumbnails: HashMap<ImageKey, ThumbAtlasEntry>,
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
            pinned_compare: None,
            tiles: HashMap::new(),
            visible_tiles: HashSet::new(),
            thumbnails: HashMap::new(),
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

    pub fn pin_compare(&mut self, slot: Option<AtlasSlotKey>) {
        self.pinned_compare = slot;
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

    pub fn set_visible_tiles(&mut self, visible: HashSet<TileSlotKey>) {
        self.visible_tiles = visible;
    }

    pub fn insert_tile(&mut self, slot: TileSlotKey, mut entry: TileAtlasEntry) {
        if let Some(prev) = self.tiles.remove(&slot) {
            self.used_bytes = self.used_bytes.saturating_sub(prev.byte_len);
            self.pending_drops.push(prev.image);
        }
        self.tick += 1;
        entry.last_used = self.tick;
        self.used_bytes = self.used_bytes.saturating_add(entry.byte_len);
        self.tiles.insert(slot, entry);
        self.evict_over_budget();
    }

    pub fn get_tile(&mut self, slot: &TileSlotKey) -> Option<&TileAtlasEntry> {
        self.tick += 1;
        let t = self.tick;
        let entry = self.tiles.get_mut(slot)?;
        entry.last_used = t;
        Some(entry)
    }

    pub fn has_tile(&self, slot: &TileSlotKey) -> bool {
        self.tiles.contains_key(slot)
    }

    /// Drops all tiles that do not match the active `(key, transform, zoom_bucket_hundredths)`.
    pub fn retain_tiles_for(
        &mut self,
        key: &ImageKey,
        transform: TransformState,
        zoom_bucket_hundredths: u32,
    ) {
        let to_remove: Vec<TileSlotKey> = self
            .tiles
            .keys()
            .filter(|s| {
                &s.key != key
                    || s.transform != transform
                    || s.coord.zoom_bucket_hundredths != zoom_bucket_hundredths
            })
            .cloned()
            .collect();
        for slot in to_remove {
            self.visible_tiles.remove(&slot);
            if let Some(removed) = self.tiles.remove(&slot) {
                self.used_bytes = self.used_bytes.saturating_sub(removed.byte_len);
                self.pending_drops.push(removed.image);
            }
        }
    }

    pub fn clear_tiles(&mut self) {
        self.visible_tiles.clear();
        for (_, removed) in self.tiles.drain() {
            self.used_bytes = self.used_bytes.saturating_sub(removed.byte_len);
            self.pending_drops.push(removed.image);
        }
    }

    pub fn insert_thumbnail(&mut self, key: ImageKey, mut entry: ThumbAtlasEntry) {
        if let Some(prev) = self.thumbnails.remove(&key) {
            self.used_bytes = self.used_bytes.saturating_sub(prev.byte_len);
            self.pending_drops.push(prev.image);
        }
        self.tick += 1;
        entry.last_used = self.tick;
        self.used_bytes = self.used_bytes.saturating_add(entry.byte_len);
        self.thumbnails.insert(key, entry);
        self.evict_over_budget();
    }

    pub fn get_thumbnail(&mut self, key: &ImageKey) -> Option<&ThumbAtlasEntry> {
        self.tick += 1;
        let t = self.tick;
        let entry = self.thumbnails.get_mut(key)?;
        entry.last_used = t;
        Some(entry)
    }

    pub fn has_thumbnail(&self, key: &ImageKey) -> bool {
        self.thumbnails.contains_key(key)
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
            if self.pinned_compare.as_ref() == Some(&slot) {
                self.pinned_compare = None;
            }
            if let Some(removed) = self.entries.remove(&slot) {
                self.used_bytes = self.used_bytes.saturating_sub(removed.byte_len);
                self.pending_drops.push(removed.image);
            }
        }
        let tile_remove: Vec<TileSlotKey> = self
            .tiles
            .keys()
            .filter(|s| &s.key == key)
            .cloned()
            .collect();
        for slot in tile_remove {
            self.visible_tiles.remove(&slot);
            if let Some(removed) = self.tiles.remove(&slot) {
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
            if self.pinned_compare.as_ref() == Some(&slot) {
                self.pinned_compare = None;
            }
            if let Some(removed) = self.entries.remove(&slot) {
                self.used_bytes = self.used_bytes.saturating_sub(removed.byte_len);
                self.pending_drops.push(removed.image);
            }
        }
        let tile_remove: Vec<TileSlotKey> = self
            .tiles
            .keys()
            .filter(|s| s.key.path == path)
            .cloned()
            .collect();
        for slot in tile_remove {
            self.visible_tiles.remove(&slot);
            if let Some(removed) = self.tiles.remove(&slot) {
                self.used_bytes = self.used_bytes.saturating_sub(removed.byte_len);
                self.pending_drops.push(removed.image);
            }
        }
        let thumb_remove: Vec<ImageKey> = self
            .thumbnails
            .keys()
            .filter(|k| k.path == path)
            .cloned()
            .collect();
        for k in thumb_remove {
            if let Some(removed) = self.thumbnails.remove(&k) {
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
        // Per-tier count caps first.
        while self.entries.len() > MAX_WARM_ENTRIES {
            if !self.evict_one_tier1() {
                break;
            }
        }
        while self.tiles.len() > MAX_TILE_ENTRIES {
            if !self.evict_one_tile(false) {
                break;
            }
        }
        while self.thumbnails.len() > MAX_THUMB_ENTRIES {
            if !self.evict_one_thumb() {
                break;
            }
        }

        // Global VRAM byte budget: evict non-visible tiles -> thumbnails -> warm Tier-1 -> visible tiles.
        while self.used_bytes > self.budget_bytes {
            if self.evict_one_tile(false) {
                continue;
            }
            if self.evict_one_thumb() {
                continue;
            }
            if self.evict_one_tier1() {
                continue;
            }
            if self.evict_one_tile(true) {
                continue;
            }
            break;
        }
    }

    fn evict_one_tier1(&mut self) -> bool {
        let victim = self
            .entries
            .iter()
            .filter(|(k, _)| {
                self.pinned.as_ref() != Some(*k) && self.pinned_compare.as_ref() != Some(*k)
            })
            .min_by_key(|(_, v)| v.last_used)
            .map(|(k, _)| k.clone());
        if let Some(k) = victim
            && let Some(removed) = self.entries.remove(&k)
        {
            self.used_bytes = self.used_bytes.saturating_sub(removed.byte_len);
            self.pending_drops.push(removed.image);
            return true;
        }
        false
    }

    fn evict_one_tile(&mut self, allow_visible: bool) -> bool {
        let victim = self
            .tiles
            .iter()
            .filter(|(k, _)| allow_visible || !self.visible_tiles.contains(*k))
            .min_by_key(|(_, v)| v.last_used)
            .map(|(k, _)| k.clone());
        if let Some(k) = victim
            && let Some(removed) = self.tiles.remove(&k)
        {
            self.visible_tiles.remove(&k);
            self.used_bytes = self.used_bytes.saturating_sub(removed.byte_len);
            self.pending_drops.push(removed.image);
            return true;
        }
        false
    }

    fn evict_one_thumb(&mut self) -> bool {
        let victim = self
            .thumbnails
            .iter()
            .min_by_key(|(_, v)| v.last_used)
            .map(|(k, _)| k.clone());
        if let Some(k) = victim
            && let Some(removed) = self.thumbnails.remove(&k)
        {
            self.used_bytes = self.used_bytes.saturating_sub(removed.byte_len);
            self.pending_drops.push(removed.image);
            return true;
        }
        false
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
            pixels: Arc::new([10, 20, 30, 255].repeat((w * h) as usize)),
            delay: Some(Duration::from_millis(50)),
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
    fn multi_frame_animation_packs_atomically() {
        let f1 = make_frame(2, 2, PixelFormat::Bgra8);
        let mut f2 = make_frame(2, 2, PixelFormat::Bgra8);
        f2.delay = Some(Duration::from_millis(120));
        let (ri, delays) = frames_to_render_image(&[f1, f2]).unwrap();
        assert_eq!(ri.frame_count(), 2);
        assert_eq!(delays, vec![Duration::from_millis(50), Duration::from_millis(120)]);
    }

    #[test]
    fn atlas_registry_evicts_lru_across_tiers() {
        let mut reg = GpuAtlasRegistry::new(100);
        let mk_t1 = |name: &str, bytes: usize| {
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
                is_vector: false,
                is_raw_preview: false,
                color_space: ColorSpaceInfo::SRgb,
                anim_delays: Vec::new(),
                byte_len: bytes,
                last_used: 0,
            };
            (slot, entry)
        };

        let (s1, e1) = mk_t1("a.png", 40);
        reg.insert(s1.clone(), e1, true);

        let k_thumb = ImageKey::from_path_only(PathBuf::from("thumb.png"));
        let thumb_img = frame_to_render_image(&make_frame(2, 2, PixelFormat::Bgra8)).unwrap();
        reg.insert_thumbnail(
            k_thumb.clone(),
            ThumbAtlasEntry {
                image: thumb_img.clone(),
                width: 2,
                height: 2,
                byte_len: 35,
                last_used: 0,
            },
        );

        let tile_slot = TileSlotKey {
            key: ImageKey::from_path_only(PathBuf::from("a.png")),
            transform: TransformState::default(),
            coord: TileCoord {
                col: 0,
                row: 0,
                zoom_bucket_hundredths: 100,
            },
        };
        reg.insert_tile(
            tile_slot.clone(),
            TileAtlasEntry {
                image: thumb_img,
                width: 2,
                height: 2,
                byte_len: 40,
                last_used: 0,
            },
        );

        // Total would be 115 > 100; non-visible tile is evicted first.
        assert!(!reg.has_tile(&tile_slot));
        assert!(reg.get(&s1).is_some());
        assert!(reg.has_thumbnail(&k_thumb));
        assert_eq!(reg.pending_drop_count(), 1);
    }

    #[test]
    fn dual_compare_pin_protects_both_images() {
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
                is_vector: false,
                is_raw_preview: false,
                color_space: ColorSpaceInfo::SRgb,
                anim_delays: Vec::new(),
                byte_len: bytes,
                last_used: 0,
            };
            (slot, entry)
        };
        let (sa, ea) = mk("a.png", 40);
        let (sb, eb) = mk("b.png", 40);
        let (sc, ec) = mk("c.png", 40);
        reg.insert(sa.clone(), ea, true);
        reg.insert(sb.clone(), eb, false);
        reg.pin_compare(Some(sb.clone()));
        reg.insert(sc.clone(), ec, false);

        assert!(reg.get(&sa).is_some());
        assert!(reg.get(&sb).is_some());
        assert!(reg.get(&sc).is_none());
    }
}
