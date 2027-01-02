<p align="center">
  <img src="assets/icons/io.github.lumen.Lumen.svg" alt="Lumen logo" width="96" />
</p>

<h1 align="center">Lumen</h1>

**Lumen** (*Latin: light*) is an ultra-fast, GPU-accelerated Linux image viewer written in **Rust** with **GPUI** (`0.3`), combining pure-Rust SIMD decoding and responsive, keyboard-first ergonomics with native **Ubuntu / GNOME (Wayland & X11)** desktop integration.

![Rust](https://img.shields.io/badge/Rust-2024%20edition-orange?logo=rust)
![GPUI](https://img.shields.io/badge/UI-GPUI%200.3%20(GPU)-blueviolet)
![Platform](https://img.shields.io/badge/Platform-Ubuntu%20%2F%20GNOME%20(Wayland%20%26%20X11)-E95420?logo=ubuntu)
![License](https://img.shields.io/badge/License-GPL--3.0--or--later-blue)

<p align="center">
  <img src="assets/screenshots/viewer-dark.png" alt="Lumen Viewer (Carbon Dark theme with slim bars and Filmstrip)" width="100%" />
</p>

## Screenshots

| Compare Mode — Split Slider (`C`) | EXIF Inspector & Live GPU Histogram (`I`) |
| :---: | :---: |
| ![Lumen Compare Mode](assets/screenshots/compare-split.png) | ![Lumen EXIF Inspector and Histogram](assets/screenshots/inspector-histogram.png) |

| Grid Overview & Photo Culling (`Ctrl+G`) | Light Theme (`pure-light`) with GNOME System Accent |
| :---: | :---: |
| ![Lumen Grid Overview](assets/screenshots/grid-overview.png) | ![Lumen Light Theme](assets/screenshots/light-theme.png) |

> Screenshots captured on Ubuntu 26.04.1 LTS (GNOME) with Lumen `0.4.0`. The purple accent color is pulled live from the desktop via the Freedesktop XDG Desktop Portal.

## Benchmarks: Lumen 0.1.0 vs GNOME Image Viewer (Loupe 50.0)

All measurements were collected on the same machine with release builds (`cargo build --release`).

**Test environment**
- **OS / Kernel:** Ubuntu 26.04.1 LTS · Linux `7.0.0-56-generic` (`wayland`)
- **CPU / RAM:** 13th Gen Intel Core i5-13450HX (16 threads) · `14.8 GiB` RAM
- **GPUs:** Intel Raptor Lake-S UHD Graphics · NVIDIA GeForce RTX 5050 Max-Q / Mobile
- **Apps:** `lumen 0.1.0` vs `GNOME loupe 50.0` (package `50.0-0ubuntu2`)

### 1. Cold Startup Latency (Launch → First Presented Wayland Frame)

Measured natively on Wayland opening a 12 MP JPEG (`bench_12mp.jpg`), recording time to the first presented frame with Vulkan/`wgpu` direct initialization (no discarded EGL probe) and reduced-IDCT Tier-1 decode:

| Build / Run | Median (ms) | VmRSS (MiB) | PSS (MiB) | Notes |
| :--- | ---: | ---: | ---: | :--- |
| **Lumen 0.1.0** (baseline) | **84.00** | **64.7** | **61.3** | Folder scan, prefetch, and portal D-Bus deferred post-first-frame |
| **Lumen 0.1.0** (post-HEIF quick check) | 86.31 | 72.5 | 64.2 | Lazy `dlopen("libheif.so.1")` — zero startup regression |

### 2. Live Steady-State Memory (24 MP, Native Wayland)

Both applications were launched natively on Wayland against a 24 MP fixture inside `target/bench-fixtures/`:

| Application | VmRSS (MiB) | PSS (MiB) | Comparison |
| :--- | ---: | ---: | :--- |
| **Lumen 0.1.0** | **98.8** | **95.3** | **2.3× less VmRSS · 2.2× less PSS** |
| GNOME Loupe 50.0 | 225.7 | 212.2 | baseline |

**Takeaways**
- Lumen's steady-state footprint includes sibling fixtures prefetched post-first-frame inside `target/bench-fixtures/`, yet still uses **2.3× less VmRSS** (`98.8 MiB` vs `225.7 MiB`) and **2.2× less PSS** (`95.3 MiB` vs `212.2 MiB`) than GNOME Loupe 50.0.
- Directory scanning, `inotify` watching, speculative prefetching, and portal D-Bus queries are all deferred until after the first Wayland frame is presented (`UiCommand::FirstFramePresented`).

### 3. Headless Decode + Tier-1 Viewport & LRU Scrubbing

Direct headless benchmarks generating deterministic fixtures in `target/bench-fixtures/` (**5-run median**):

| Fixture | Resolution | Min (ms) | Median (ms) | VmRSS (MiB) | PSS (MiB) |
| :--- | :--- | ---: | ---: | ---: | ---: |
| `bench_12mp.jpg` | 4000×3000 | 24.75 | 32.75 | 26.5 | 24.1 |
| `bench_24mp.jpg` | 6000×4000 | 30.14 | 31.94 | 44.9 | 42.6 |
| `bench_12mp.png` | 4000×3000 | 42.99 | 44.79 | 39.5 | 37.1 |
| `bench_12mp.webp` | 4000×3000 | 109.52 | 110.54 | 35.4 | 32.9 |

**Arrow-key scrubbing & LRU prefetch cache (`10 × 12 MP JPEGs`):**
- **Hot lookup latency:** **`0.0002 ms/image`** (`75.0%` hit rate)
- **Cold-to-warm total:** `339.12 ms`
- **Cache usage / process memory:** `124.8 MiB / 384 MiB` cache used · `192.4 MiB` VmRSS / `190.0 MiB` PSS

### 4. Binary & Dependency Footprint

| Metric | Lumen 0.1.0 | GNOME Loupe 50.0 |
| :--- | ---: | ---: |
| ELF binary size on disk | 41.26 MiB (self-contained Rust + `wgpu` + GPUI) | 6.10 MiB (dynamically linked) |
| Shared library deps (`ldd`) | **6** | 134 |

Loupe has a smaller executable file because its UI, image, and desktop stack are spread across 134 system shared libraries. Lumen bundles its Rust stack and pure-Rust codecs into a single self-contained binary with only 6 dynamic links, loading `libheif.so.1` lazily via `dlopen` solely when opening HEIC/HEIF files.

### Reproducing Benchmarks

```bash
# Quick end-to-end benchmark vs GNOME Loupe (generates fixtures in target/bench-fixtures/)
./scripts/benchmark_vs_loupe.sh --quick

# Criterion decode microbenchmarks
cargo bench -p lumen-decode
```

## Features

- **Fast-Start Architecture:** Launches the `P0Critical` decode job before initializing GPUI/Wayland/`wgpu`, pre-selects the active GPU with `VK_LOADER_DRIVERS_SELECT`, skips the discarded EGL probe when hardware Vulkan is available, and defers directory scanning, `inotify`, prefetching, and portal D-Bus until after Frame #1 is presented.
- **Pure-Rust SIMD Codecs & ICC Color Management:**
  - JPEG (`zune-jpeg` with reduced IDCT `1/8` / `1/4` / `1/2`), PNG/APNG (`zune-png` + `png`), WebP (`image-webp`), GIF (`gif`), multi-page TIFF (`tiff`), Radiance HDR & OpenEXR (ACES filmic tone-mapping), BMP/ICO/QOI/TGA (`image`).
  - Vector SVG/SVGZ (`resvg 0.51`) with crisp zoom-bucket re-rasterization, straight-alpha conversion, and lazy system fontdb loading (skipped on text-free SVGs).
  - JPEG XL (`jxl-oxide`), AVIF (`avif-parse` + `rav1d` zero-`nasm` + `yuv`, optional `avif-asm`), and Camera RAW (`rawler`: fast embedded JPEG preview + auto/on-demand full demosaic).
  - HEIC/HEIF via lazy runtime `dlopen("libheif.so.1")` with ISOBMFF brand sniffing, ICC profile extraction, and alpha support — zero startup cost when viewing other formats.
  - Switchable ICC CMS backends: `cms-moxcms` (default, chunked 64 KiB transforms), `cms-qcms`, and `cms-lcms2`.
- **Two-Tier GPU Atlas Rendering (128 MiB Budget):**
  - Tier-1 viewport-scaled BGRA8 frames via `fast_image_resize` (`Lanczos3` / `CatmullRom`, `SuperSampling` for ≥3× downscale, alpha-aware fast path).
  - Tier-2 `512×512` inverse-transformed tiling for > 16 MP / > 4096 px rasters and SVGs, plus an optional pixel grid overlay at zoom ≥ 400% (`G`).
  - Explicit `Window::drop_image(...)` eviction across Tier-1 frames, Tier-2 tiles, and filmstrip thumbnails with zero-copy `Arc<Vec<u8>>` sharing.
- **Themes & Live Desktop Accent:** 4 built-in themes (`Carbon Dark`, `Slate Dark`, `Pure Light`, `Paper Light`) with live `color-scheme` and system accent color synchronization via `org.freedesktop.portal.Settings`.
- **Power-User Workflow:** Direction-aware speculative prefetch (`N-2..N+4`) backed by a bounded 384 MiB LRU cache (ephemeral > 192 MiB guard), virtualized 120 Hz filmstrip (`B`) and full-window **Grid Overview (`Ctrl+G`)** reading the Freedesktop shared thumbnail cache (`~/.cache/thumbnails/{normal,large}`), **Command Palette (`Ctrl+Shift+P`)**, **Quick Jump (`Ctrl+K`)**, **Shortcuts Cheat Sheet (`?` / `F1`)**, configurable **Slideshow (`F5`)**, live 6-way sorting (`Ctrl+Shift+O`), animated playback controls (`Space` / `,` / `.`), configurable transparency backdrop styles, and non-destructive rotate/flip.
- **Native Ubuntu / GNOME Integration:**
  - **Wayland Touchpad Gestures:** Two-finger pinch-to-zoom, smooth 2D panning when zoomed in, horizontal two-finger swipe prev/next in fit mode, and `Ctrl`+scroll zoom.
  - **Desktop Portals & Interop:** Native **FileChooser** (`Ctrl+O` Open / `Ctrl+Shift+S` Save As), **Wallpaper Portal** (`Ctrl+Shift+W`), **Print Portal** (`Ctrl+P`, pure-Rust PDF 1.4 generator), **Open With…** (`Shift+Enter`), XDG Trash 1.0 + instant Undo (`Ctrl+Z` / toast button), `org.freedesktop.FileManager1.ShowItems`, Mutter-safe adaptive Wayland/X11 clipboard bridge (`image/png`, `text/uri-list` / `x-special/gnome-copied-files`, text), and multi-file external drag-and-drop (`ExternalPaths`).
  - **Zero-`tokio` D-Bus:** Built on `zbus 6` with `file://` URI decoding, multi-file CLI (`lumen a.jpg b.jpg --compare`), Flatpak `desktop-used-apps` sync, and `32` registered image MIME types (including `image/heic`, `image/heif`, `image/vnd.radiance`, and `image/x-exr`).

## Inspection, Comparison & Export Tools

Lumen ships built-in inspection and export workflows without leaving the viewer:

### Compare Mode (`C`)
- Toggle between **Side-by-Side** and **A|B Split Slider** layouts (`Tab`), and swap images **A ↔ B** (`S`).
- Synchronized pan and zoom across both images with dual GPU atlas and LRU cache pinning.
- Arrow-key navigation seamlessly updates image **B** for rapid culling and before/after comparisons.

### EXIF Inspector & Live GPU Histogram (`I`)
- Collapsible inspector panel displaying extended EXIF metadata (exposure bias, metering, flash, WB, software, copyright, **GPS with OpenStreetMap link**, and collapsible raw tag browser) alongside a live, GPU-painted **RGB / Luminance histogram**.
- Switch between **Linear** and **Logarithmic** scales with zero UI-thread stalling.

### Pixel Color Picker (`P`)
- Floating `11×11` pixel loupe centered under the cursor with live color readouts in `#RRGGBB`, `rgb(...)`, and `hsl(...)`.
- Click to copy hex to the clipboard, or `Shift+Click` to copy `rgb(...)`.

### Screenshot Markup (`A`), Quick Crop (`Ctrl+E`) & Lossless Save (`Ctrl+S`)
- Non-destructive **Screenshot Markup** mode (`A`) with **Arrow**, **Rect**, **Line**, **Highlight**, **Blur/Pixelate** redaction, and **Text** badges — undo/redo (`Ctrl+Z` / `Ctrl+Shift+Z`) and baked straight into `Ctrl+C` PNG clipboard copy and exported files.
- **Permanent Save (`Ctrl+S`)**: losslessly patches JPEG EXIF Orientation (`0x0112`) without re-encoding DCT data (or exports a clean non-destructive copy for other formats / crops / markup).
- **Photo Culling & Triage**: persistent XDG `user.xdg.tags` flags (`M` Pick, `X` Reject, `U` Unflag) and star ratings (`Alt+0`…`Alt+5`), live Grid filter (`All / Picked / Rejected / Rated`), and batch `Trash Rejected` / `Copy Picked`.

### Smart Local Tools (`v0.4.0`)
- **Offline QR Code Detection**: pure-Rust `rqrr` detector running post-first-frame on `P2Metadata` workers; shows a non-intrusive floating **QR Pill** with one-click `Copy`, `Open` (for `http(s)` links), and `×` dismiss. Toggle via `auto_detect_qr` in `config.toml`.
- **Lazy Local OCR (`Ctrl+T`)**: runs offline `tesseract` (preferring `eng+ron`, then `eng`) only when invoked and copies extracted text directly to the clipboard — zero startup cost and actionable install hint if `tesseract-ocr` is absent.
- **Burst Similarity Finder (`Ctrl+Shift+D`)**: computes 64-bit perceptual `dHash` across the current folder on a background thread (`lumen-similar`) and opens **Compare Mode** automatically against the closest shot (Hamming distance `≤ 12`).

### Non-Destructive Quick Crop (`Ctrl+E`) & Native Print (`Ctrl+P`)
- Non-destructive **Quick Crop** overlay with aspect presets and copy export in **PNG**, **JPEG**, or **WebP** with configurable quality (`Enter` to export copy).
- Native **GNOME Print Portal** integration (`Ctrl+P` or `⋯` → Print…) backed by a pure-Rust **PDF 1.4 generator** running off the UI thread.

## Architecture

```text
lumen-app ──▶ lumen-ui ────────┐
          ├──▶ lumen-decode ───┼──▶ lumen-core (pure traits & domain types)
          └──▶ lumen-interop ──┘
```

`lumen-ui` stays strictly pure GPUI with zero codec, filesystem, D-Bus, or OS dependencies (`gpui`, `lumen-core`, `image` with `default-features = false`, `smallvec`, and `flume` only). See [SPEC.md](SPEC.md) for the complete architectural specification, thread model, cancellation protocol, and workspace boundary rules.

## Building & Running

```bash
# Default (Wayland + moxcms + full codec matrix, zero nasm required)
cargo build --release
cargo run --release -p lumen-app -- ~/Pictures/sample.jpg

# Open multiple selected files directly into Compare Mode
cargo run --release -p lumen-app -- --compare ~/Pictures/a.jpg ~/Pictures/b.jpg

# Forward to an already-running Lumen window (single-instance IPC)
lumen --reuse ~/Pictures/next.jpg

# Build a Debian/Ubuntu .deb package in target/
./scripts/build-deb.sh --build

# Install binary, .desktop (absolute Exec path), AppStream metainfo, and SVG icons to ~/.local
./scripts/install.sh

# Register Lumen as the default viewer for 32 supported image MIME types
./scripts/install.sh --set-default

# Uninstall
./scripts/uninstall.sh
```

Optional backends and CMS engines:

```bash
# X11 backend instead of Wayland
cargo build --release --no-default-features --features x11,cms-moxcms,formats-full

# Alternative ICC CMS engines
cargo check -p lumen-app --no-default-features --features wayland,cms-qcms
cargo check -p lumen-app --no-default-features --features wayland,cms-lcms2
```

A Flatpak manifest is also provided at [`packaging/flatpak/io.github.lumen.Lumen.yml`](packaging/flatpak/io.github.lumen.Lumen.yml).

## Configuration

Optional zero-dependency TOML config at `~/.config/lumen/config.toml`:

```toml
theme_mode = "auto" # "auto" | "carbon-dark" | "slate-dark" | "pure-light" | "paper-light"
sort_order = "name-asc" # "name-asc" | "name-desc" | "modified-desc" | "modified-asc" | "size-desc" | "size-asc"
show_filmstrip = false
slideshow_interval_secs = 4
checkerboard_style = "default" # "default" | "subtle" | "high-contrast" | "solid"
ram_budget_mib = 384
gpu_budget_mib = 128
single_instance = false
auto_detect_qr = true
```

## Keybindings

| Action | Shortcut |
| :--- | :--- |
| Open File… / Save As… | `Ctrl+O`, `Ctrl+Shift+S` |
| Open With… | `Shift+Enter` |
| Command Palette / Quick Jump / Help | `Ctrl+Shift+P`, `Ctrl+K`, `?` / `F1` |
| Grid Overview / Filmstrip | `Ctrl+G`, `B` |
| Cycle Sort Order | `Ctrl+Shift+O` |
| Slideshow (auto-advance) | `F5` |
| Previous / Next image (updates B in Compare) | `Left` / `Right` |
| First / Last image | `Home` / `End` |
| Cursor-centered zoom (5%–3200%) | `Scroll`, `Pinch`, `Ctrl+Scroll`, `+`, `-` |
| Fit to window / 100% (1:1 pixels) / Toggle | `0`, `1`, `Double-click` |
| Pan (zoomed) / Prev-Next swipe (fit mode) | `Drag`, 2-finger scroll / swipe |
| Rotate 90° CW / CCW (non-destructive) | `R`, `Shift+R` |
| Flip horizontally / vertically | `H`, `V` |
| Toggle Compare Mode (layout / swap A↔B) | `C` (`Tab` / `S`) |
| Toggle EXIF + live GPU histogram | `I` |
| Toggle Pixel Color Picker (copy hex / RGB) | `P` (`Click` / `Shift+Click`) |
| Screenshot Markup (Arrow/Rect/Blur/Text) | `A` |
| Save (lossless JPEG rotate / copy) | `Ctrl+S` |
| Photo Culling (Pick / Reject / Unflag / Stars) | `M`, `X`, `U`, `Alt+0`…`Alt+5` |
| Non-destructive Quick Crop / Export copy | `Ctrl+E` (`Enter`) |
| Toggle pixel grid overlay (at zoom ≥ 400%) | `G` |
| Play / pause & step animated frames | `Space`, `,`, `.` |
| Full RAW demosaic from embedded preview | `Shift+D` |
| Cycle UI theme | `T` |
| Toggle fullscreen | `F`, `F11` |
| Set as Wallpaper | `Ctrl+Shift+W` |
| Move to XDG Trash / Undo restore | `Delete`, `Ctrl+Z` |
| Print image (GNOME Print Portal) | `Ctrl+P` |
| Copy hex (Picker), image (PNG), or file URI | `Ctrl+C`, `Ctrl+Shift+C` |
| Copy text via local OCR | `Ctrl+T` |
| Find similar burst shots (Compare) | `Ctrl+Shift+D` |
| Reveal in file manager | `Ctrl+Shift+R` |
| Exit active mode / fullscreen / Close window | `Esc`, `Ctrl+W` |

## Testing

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p lumen-decode --no-default-features --all-targets -- -D warnings
cargo clippy -p lumen-decode --features formats-full --all-targets -- -D warnings
cargo test --workspace
```

## License

Lumen is licensed under the **GNU General Public License v3.0 or later (`GPL-3.0-or-later`)**. See [LICENSE](LICENSE) for the full license text.

## Trademarks & Disclaimer

Lumen is an independent open-source project built with **GPUI** (`Apache-2.0`). It is not affiliated with, sponsored by, or endorsed by **Zed Industries, Inc.** or **The GNOME Project**. References to GNOME Image Viewer (Loupe) are solely for factual interoperability and benchmark comparison.
