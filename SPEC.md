# Lumen — Architectural Specification

> **Lumen** (*Latin: light*) is an ultra-fast, GPU-accelerated Linux image viewer built in **Rust (Edition 2024)** with **GPUI `0.3`**, targeting **Ubuntu 26.04 LTS / GNOME (Wayland default, optional X11)** as a daily-driver replacement for **GNOME Loupe**.
>
> **License:** `GPL-3.0-or-later`
> **Repository:** `https://github.com/RobertFlorin15/Lumen`
> **Desktop Application ID:** `io.github.lumen.Lumen`

---

## 1. Performance Targets (SLOs)

| Metric | Lumen Target | Mechanism |
| :--- | :--- | :--- |
| **Cold startup (first presented frame)** | **< 60 ms** | Priority-0 decode launched *before* GPUI window creation; zero subprocess/sandbox spawn; directory scan, `inotify`, prefetch, and portal D-Bus deferred post-first-frame |
| **Pan / Zoom / Transitions** | **120 Hz+ (≤ 8.33 ms/frame)** | GPU-driven camera math; zero disk I/O or pixel loops on the GPUI main thread; fixed `512×512` tile grid at zoom > 100% |
| **Arrow-key scrubbing** | **< 1 frame (< 8.3 ms) cache hit** | Direction-aware speculative prefetch (`N-2..N+4`), 384 MiB RAM LRU cache, pre-warmed Tier-1 neighbor frames, atomic generation cancellation |
| **Memory footprint** | **≤ 384 MiB RAM cache + ≤ 128 MiB GPU atlas** | Strict byte-accurate LRU eviction + ephemeral guard for > 192 MiB decoded images + explicit `window.drop_image(...)` |

---

## 2. Cargo Workspace Architecture & Separation of Concerns

**Hard boundary rule:** `lumen-ui` depends **strictly** on `gpui` (`default-features = false`), `lumen-core`, `image` (`default-features = false`, solely for `image::Frame` wrapping required by `gpui::RenderImage`), `smallvec`, and `flume`. It has **zero** dependencies on `std::fs`, `gpui_platform`, image decoders, `zbus`/D-Bus, `notify`, or OS platform backends. Platform windowing (`wayland`/`x11`) lives exclusively in `lumen-app`.

```text
Lumen/
├── Cargo.toml                  # Workspace root (resolver = "3", edition = "2024")
├── LICENSE                     # GPL-3.0-or-later
├── SPEC.md                     # This specification
├── crates/
│   ├── lumen-core/             # Pure Rust: domain types, camera math, LRU cache, prefetcher, core traits
│   ├── lumen-decode/           # SIMD decoders, EXIF orientation, ICC CMS, fast_image_resize, TileSource
│   ├── lumen-interop/          # FolderSource + inotify, XDG Trash 1.0, Thumbnails, Portal, Clipboard
│   ├── lumen-ui/               # Pure GPUI 0.3: CSD chrome, 4 themes, 120Hz viewport, Atlas Registry, HUD
│   └── lumen-app/              # Binary `lumen`: CLI (`lexopt`), priority decode pool, GPUI Wayland/X11 root
├── benches/                    # Criterion decode benchmarks & Loupe comparison harness (Phase 4)
├── assets/                     # `.desktop`, AppStream metainfo, SVG icon (Phase 4)
└── scripts/                    # Installer & reproducible benchmark scripts (Phase 4)
```

### Dependency Graph

```text
lumen-app ──┬──► lumen-ui      ──► lumen-core
            ├──► lumen-decode  ──► lumen-core
            ├──► lumen-interop ──► lumen-core
            └──► lumen-core
```

### Key Crates & Feature Flags

| Crate | Version | Purpose |
| :--- | :--- | :--- |
| `gpui` | `0.3` | GPU-accelerated UI (`RenderImage`, `canvas`, `Window::paint_image`, `Window::drop_image`) |
| `gpui_platform` | `0.3` | Linux Wayland / X11 + `wgpu` backend (isolated in `lumen-app`) |
| `zune-jpeg` | `0.5` | Fast pure-Rust SIMD JPEG decoder (direct BGRA8 output + IDCT downscale) |
| `zune-png` | `0.5` | Fast pure-Rust SIMD PNG / APNG decoder |
| `image-webp` | `0.2` | Pure-Rust WebP decoder & encoder |
| `gif` | `0.14` | Animated GIF decoder (Phase 2) |
| `resvg` | `0.51` | Pure-Rust vector SVG re-rasterization at any zoom (Phase 2) |
| `jxl-oxide` | `0.12` | Pure-Rust JPEG XL decoder (Phase 2) |
| `avif-parse` + `rav1d` + `yuv` | `2.1` / `1.1` / `0.8` | Pure-Rust AVIF decoder (`default-features = false`, zero `nasm`; optional `avif-asm` feature) (Phase 2) |
| `rawler` | `0.8` | Camera RAW embedded JPEG preview + full demosaic (Phase 2) |
| `fast_image_resize` | `6.2` | SIMD `Lanczos3` / `CatmullRom` viewport scaling & thumbnailing |
| `kamadak-exif` | `0.6` | Pure-Rust EXIF orientation & metadata parser |
| `moxcms` / `qcms` / `lcms2` | `0.9` / `0.3` / `6.3` | ICC color management (`cms-moxcms` default for SIMD speed; `cms-qcms`, `cms-lcms2` optional) |
| `image` | `0.25` | `default-features = false`: fallback codecs (BMP/ICO/TIFF/QOI/TGA/GIF) + `Frame` wrapping + PNG/JPEG export |
| `notify` | `9` | Live directory watching (`inotify` on Linux) |
| `zbus` | `6` | D-Bus portal integration without `tokio` overhead (Phase 4) |
| `flume` | `0.12` | Lock-free async/sync channels between worker pools and GPUI |
| `lexopt` | `0.3` | Zero-overhead CLI parsing |
| `parking_lot` | `0.12` | Fast low-contention synchronization |
| `thiserror` | `2` | Ergonomic error types |
| `smallvec` | `1` | Matches `gpui 0.3` `RenderImage` requirement |

Feature flags on `lumen-app`:

```toml
[features]
default = ["wayland", "cms-moxcms"]
wayland = ["gpui_platform/wayland", "lumen-interop/wayland"]
x11 = ["gpui_platform/x11", "lumen-interop/x11"]

cms-moxcms = ["lumen-decode/cms-moxcms"]
cms-qcms = ["lumen-decode/cms-qcms"]
cms-lcms2 = ["lumen-decode/cms-lcms2"]

# Phase 2 extended codecs
formats-full = ["lumen-decode/svg", "lumen-decode/jxl", "lumen-decode/avif", "lumen-decode/raw"]
```

---

## 3. Cold-Startup Timeline (< 60 ms)

1. **`0–3 ms` — Speculative Launch:** `lumen` parses CLI args with `lexopt`, reads the tiny cached theme slug (`~/.cache/lumen/theme.state`), and **immediately** enqueues a `P0Critical` decode job for the target file on `DecodePool` *before* initializing GPUI or scanning any directory.
2. **`3–25 ms` — Parallel Window & Decode:** `gpui_platform::application()` connects to Wayland, initializes `wgpu`/Vulkan, and opens the CSD window. Simultaneously, a worker decodes the target image directly into **BGRA8**, applies EXIF orientation, and SIMD-downscales the Tier-1 viewport frame via `fast_image_resize`.
3. **`25–45 ms` — First Present:** The Tier-1 `DecodedFrame` arrives via `flume` async channel (zero polling), wraps into `Arc<RenderImage>`, and presents on the first `wl_surface.commit`.
4. **`> 50 ms` — Deferred Work:** Only after first paint (or concurrently off the critical path): full folder listing & natural sort, `inotify` watcher registration, direction-aware speculative prefetch (`N-2..N+4`), EXIF/histogram extraction, and GNOME portal appearance subscription.

---

## 4. Thread Model, Cancellation & Speculative Prefetch

- **Thread 1 — GPUI Main Thread (120 Hz, ≤ 8.33 ms/frame):** Event handling, `ViewportCamera` physics, CSD chrome, HUD, `GpuAtlasRegistry`, painting. Never performs disk I/O, image decoding, resizing, histogram loops, or D-Bus calls.
- **Pool A — `DecodePool` (`max(2, CPUs/2)` threads):** Priority heap ordered by `JobPriority`:
  1. `P0Critical` — Active image Tier-1 viewport frame.
  2. `P1Interactive` — Visible Tier-2 tiles, re-rendered frames on resize/transform, SVG zoom tiles, RAW full demosaic.
  3. `P2Metadata` — EXIF metadata & RGB/luminance histogram.
  4. `P3Prefetch` — Speculative neighbors (`N-2..N+4`).
- **Pool B — `ThumbPool` (2 low-priority threads, Phase 2):** Completely isolated from `DecodePool` so scrolling a 5,000-photo filmstrip never starves active image decoding.
- **Interop Coordinator Thread:** Handles folder scan, `inotify` debounced deltas (75 ms), XDG Trash/Undo, theme persistence, and portal events (Phase 4).

### Generation-Based Cancellation

Two atomic counters inside `GenerationTracker`:
- `nav_gen: AtomicU64` — incremented on every image navigation (`Left`, `Right`, `Home`, `End`, filmstrip click).
- `tile_gen: AtomicU64` — incremented whenever zoom/pan invalidates visible Tier-2 tiles.

Workers check `CancellationToken::is_cancelled()` at four checkpoints: dequeue, post-file-read, post-decode (before orientation/ICC/resize), and pre-send to UI. Rapid key-repeat scrubbing abandons intermediate jobs in microseconds.

### Bounded-RAM LRU Cache (384 MiB) & Large-Image Guard

- Byte-accurate tracking across `TileSource::estimated_bytes()`.
- Active image `N` (and compare image `B` in Phase 3) are pinned.
- **50–100 MP Guard:** A 100 MP RGBA/BGRA buffer occupies ~400 MiB. If an asset exceeds `budget / 2` (192 MiB), it is treated as **ephemeral**: kept resident only while pinned/active (temporarily evicting cold neighbors) and freed immediately upon navigation away.

### Direction-Aware Prefetch Planner

- Moving forward (`direction >= 0`): `N+1, N-1, N+2, N+3, N-2, N+4`.
- Moving backward (`direction < 0`): `N-1, N+1, N-2, N+2, N+3, N+4`.
- Immediate neighbors (`N+1`, `N-1`) also emit `NeighborWarmed` Tier-1 frames directly to `lumen-ui`'s atlas registry for sub-frame (< 8.3 ms) arrow-key swaps.

---

## 5. Two-Tier GPUI `0.3` Texture Atlas-Aware Rendering Pipeline

GPUI `0.3` stores `RenderImage` frames (in **BGRA8** layout) inside a GPU sprite atlas managed by `wgpu`. Omitting an image from a frame does not automatically evict it from the atlas.

### Tier 1 — Viewport-Scaled Frame
- Used whenever `zoom ≤ 100%` and kept painted underneath as an instant fallback while Tier-2 tiles stream in at `zoom > 100%`.
- Sized to `ceil(displayed_logical_size * scale_factor)`, capped at `min(effective_native_size, 4096)` on the long edge.
- Produced off-thread by `fast_image_resize` (`Lanczos3` high-quality, `CatmullRom` interactive).
- Typical GPU footprint: 8–16 MiB (max ~33 MiB on 4K HiDPI).

### Tier 2 — 1:1 Region Tiling (`zoom > 100%` on `> 16 MP` or `max(w, h) > 4096`)
- Fixed `512×512` BGRA8 tile grid (1 MiB/tile) with 1-tile overscan.
- Panning at 120 Hz simply translates already-uploaded tiles via `window.paint_image(...)` with **zero** CPU work and **zero** GPU re-upload. Only newly entering edge tiles are sliced and uploaded asynchronously.
- Vector SVGs (`resvg`, Phase 2) retain `Arc<usvg::Tree>` and re-rasterize visible tiles at discrete zoom buckets (`1.5×, 2×, 3×, 4×, 6×, 8×, 12×, 16×`).
- Optional pixel-grid overlay above `400%` zoom is painted directly with `window.paint_quad(...)` (zero VRAM overhead).

### `GpuAtlasRegistry` (≤ 128 MiB VRAM Budget)
- Tracks all resident `Arc<RenderImage>` instances with exact byte weight (`w * h * 4`).
- Pins the active frame and keeps a small warm neighbor pool for instant scrubbing.
- Queues evicted `Arc<RenderImage>` entries and calls explicit `window.drop_image(...)` on every paint pass, eliminating atlas leaks.

---

## 6. Core Rust Traits (`crates/lumen-core/src/traits.rs`)

- **`TileSource`:** `native_size`, `tile_size`, `render_viewport_frame`, `render_tile`, `sample_region`, `estimated_bytes`, `animation_frames`.
- **`ImageDecoder`:** `supports_extension`, `probe`, `decode`, `extract_exif`, `compute_histogram`, `export_crop`.
- **`ImageCache`:** `get`, `insert`, `pin`, `unpin`, `invalidate`, `stats`.
- **`FolderSource`:** `list_directory`, `watch_directory`.
- **`DesktopInterop`:** `move_to_trash`, `restore_from_trash`, `read_cached_thumbnail`, `write_cached_thumbnail`, `read_portal_appearance`, `subscribe_portal_appearance`, `copy_to_clipboard`, `reveal_in_file_manager`.

---

## 7. Themes & Native Ubuntu / GNOME Integration

### Original Themes
All UI styling uses four original semantic themes:
1. **`Carbon Dark`** — deep neutral charcoal canvas (`#0E0F12`), elevated HUD (`#17191E`).
2. **`Slate Dark`** — cool blue-slate canvas (`#161920`), elevated HUD (`#1F242E`).
3. **`Pure Light`** — crisp daylight canvas (`#FAFAFB`), elevated HUD (`#FFFFFF`).
4. **`Paper Light`** — warm editorial canvas (`#F4F1EA`), elevated HUD (`#FAF8F3`).

In Phase 4, `org.freedesktop.portal.Settings` (`org.freedesktop.appearance`: `color-scheme` and `accent-color`) syncs live with GNOME Settings without requiring a restart.

### GNOME Mutter Wayland Clipboard Strategy (Phase 3)
GNOME Mutter does not expose `wlr-data-control` or `ext-data-control`. Therefore:
- Text (`#RRGGBB`, `rgb(...)`, paths) uses GPUI's native `wl_data_device` clipboard bound to the focused window.
- Images (`image/png`) and file URIs (`text/uri-list`, `x-special/gnome-copied-files`) use an adaptive Wayland/X11 bridge that avoids data-control assumptions on Mutter.

### XDG Trash 1.0 Specification (Phase 1)
- Compares `stat().st_dev` against `$HOME`.
- Same mount → `$XDG_DATA_HOME/Trash` (default `~/.local/share/Trash`) with absolute percent-encoded `Path=`.
- Other mount → walks parents to mount root `$topdir`, uses `$topdir/.Trash/$UID` (only when `$topdir/.Trash` is a real non-symlink directory with sticky bit `0o1000`) or `$topdir/.Trash-$UID` with relative percent-encoded `Path=`.
- Atomic `.trashinfo` creation (`O_CREAT | O_EXCL`) with collision suffixing (`stem.2.ext`), followed by `rename(src, files/<name>)` and instant Undo restore (`Ctrl+Z` / toast button).

---

## 8. Phased Roadmap

1. **Phase 1 — MVP Ultra-Fast Viewer *(completed)*:**
   Workspace bootstrap, GPL-3.0 license, `SPEC.md`, SIMD JPEG/PNG/WebP + fallback decoding, EXIF orientation, `fast_image_resize` Tier-1 BGRA8 frames, 384 MiB LRU cache + direction-aware prefetch + generation cancellation, `inotify` folder watcher, XDG Trash 1.0 + Undo toast, pure GPUI `0.3` frameless CSD window with 4 themes, 120 Hz zoom/pan, keyboard-first navigation.
2. **Phase 2 — Filmstrip, Shared Thumbnails, Tier-2 Tiling, ICC & Extended Codecs *(completed)*:**
   `512×512` tiling for > 16 MP / > 4096 px, transform-aware inverse tile slicing, pixel-grid overlay above 400%, ICC conversion (`moxcms`/`qcms`/`lcms2`), `gif`/APNG/animated WebP playback, `resvg` vector zooming, `jxl-oxide`, pure-Rust `avif-parse` + `rav1d` + `yuv`, `rawler` RAW preview + full demosaic, Freedesktop shared thumbnail cache (`~/.cache/thumbnails/{normal,large}`), isolated 2-thread `ThumbPool`, virtualized 120 Hz filmstrip (`B`).
3. **Phase 3 — Power-User Features *(completed)*:**
   Compare mode (`C`, Side-by-Side & A|B split slider with synced pan/zoom and dual atlas/cache pinning), collapsible EXIF + live GPU-painted RGB/Luminance histogram (`I`, Linear/Log), Pixel Color Picker (`P`, 11×11 loupe + `#RRGGBB`/`rgb(...)`/`hsl(...)`), non-destructive quick crop & export copy (`Ctrl+E`), adaptive Wayland/X11 clipboard + FileManager1 reveal + external drag-and-drop.
4. **Phase 4 — Polish, Portal Sync, Packaging & Benchmarks vs GNOME Loupe *(completed)*:**
   Live `org.freedesktop.portal.Settings` sync via `zbus 6` (zero `tokio`), vectorized user logo & GNOME HIG SVG app/symbolic icons, `io.github.lumen.Lumen.desktop` + AppStream metainfo + `xdg-mime` installer/uninstaller, Criterion decode benchmarks, headless `--bench-decode` / `--bench-scrub` modes, and reproducible benchmark harness vs `/usr/bin/loupe`.
5. **Phase 5 — `v0.2` Daily-Driver GNOME & Rapid Navigation *(completed)*:**
   Native `org.freedesktop.portal.FileChooser` (`OpenFile` multi-select / `SaveFile`) and `org.freedesktop.portal.Wallpaper` portals via shared `portal_req`, pure-Rust `.desktop` `Open With…` scanner/launcher, persistent zero-dep `~/.config/lumen/config.toml`, multi-file CLI (`lumen [PATH...]`) with `--compare`, live 6-mode `SortOrder`, virtualized 120 Hz Grid Overview (`Ctrl+G`), Command Palette (`Ctrl+Shift+P`), Quick Jump (`Ctrl+K`), Shortcuts Cheat Sheet (`?` / `F1`), configurable Slideshow (`F5`), and selectable transparency checkerboard styles.
6. **Phase 6 — `v0.3` Screenshot Markup & Pro Photography *(completed)*:**
   Non-destructive Screenshot Markup (`A`: Arrow, Rect, Line, Highlight, Blur/Pixelate, Text with built-in 5×7 bitmap export renderer and clipboard bake-in), lossless JPEG EXIF Orientation patch (`Ctrl+S`), extended EXIF + GPS OpenStreetMap link + raw tag viewer, XDG `user.xdg.tags` photo culling (`M`/`X`/`U`/`Alt+0..5` + Grid filter & batch trash/copy), animation playback speed & frame export, multi-page TIFF manual stepping, and Radiance HDR / OpenEXR ACES filmic tone-mapping.
7. **Phase 7 — `v0.4` Smart Local Tools, Fast Single-Instance IPC & Packaging *(completed)*:**
   Pure-Rust QR detection (`rqrr`, gated behind `qr` feature, deferred post-first-frame on `P2Metadata`) with floating Copy/Open pill, lazy offline `tesseract` OCR (`Ctrl+T`), perceptual 64-bit `dHash` burst similarity finder (`Ctrl+Shift+D` on dedicated `lumen-similar` thread), per-user Unix domain socket IPC (`$XDG_RUNTIME_DIR/lumen.sock`, `--reuse` / `single_instance` config, disabled in `--bench-*`), `.deb` packaging script (`scripts/build-deb.sh`), Flatpak manifest (`packaging/flatpak/io.github.lumen.Lumen.yml`), and GitHub Actions CI (`.github/workflows/ci.yml`).
