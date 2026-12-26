<p align="center">
  <img src="assets/logo.svg" alt="Lumen logo" width="160" height="160" />
</p>

<h1 align="center">Lumen</h1>

<p align="center">
  Ultra-fast, GPU-accelerated Linux image viewer built in <strong>Rust (Edition 2024)</strong> with <strong>GPUI 0.3</strong> for GNOME on Wayland (optional X11).
</p>

<p align="center">
  <strong>License:</strong> GPL-3.0-or-later &middot; <strong>App ID:</strong> <code>io.github.lumen.Lumen</code>
</p>

---

## Highlights

- **Fast-start architecture:** Launches the `P0Critical` decode job before initializing GPUI/Wayland/`wgpu`, deferring directory scan, `inotify`, prefetching, and portal D-Bus off the critical path.
- **Pure-Rust SIMD codecs & ICC color management:**
  - JPEG (`zune-jpeg`), PNG/APNG (`zune-png` + `png`), WebP (`image-webp`), GIF (`gif`), BMP/ICO/TIFF/QOI/TGA (`image`).
  - Vector SVG/SVGZ (`resvg 0.51`) with crisp zoom-bucket re-rasterization and straight-alpha conversion.
  - JPEG XL (`jxl-oxide`), AVIF (`avif-parse` + `rav1d` zero-`nasm` + `yuv`, optional `avif-asm`), Camera RAW (`rawler`: fast embedded JPEG preview + auto/on-demand full demosaic).
  - Switchable ICC CMS backends: `cms-moxcms` (default), `cms-qcms`, `cms-lcms2`.
- **Two-tier GPU atlas-aware rendering (128 MiB budget):**
  - Tier-1 viewport-scaled BGRA8 frames via `fast_image_resize` (`Lanczos3` / `CatmullRom`).
  - Tier-2 `512×512` inverse-transformed tiling for > 16 MP / > 4096 px rasters and SVGs, plus optional pixel grid above 400% zoom (`G`).
  - Explicit `Window::drop_image(...)` eviction across Tier-1, Tier-2 tiles, and filmstrip thumbnails.
- **Power-user workflow:**
  - Direction-aware speculative prefetch (`N-2..N+4`) + bounded 384 MiB LRU cache with ephemeral > 192 MiB guard.
  - Virtualized 120 Hz filmstrip (`B`) backed by the Freedesktop shared thumbnail cache (`~/.cache/thumbnails/{normal,large}`).
  - Compare Mode (`C`): Side-by-Side & A|B Split Slider with synced pan/zoom and dual atlas/cache pinning.
  - Collapsible EXIF + live GPU-painted RGB/Luminance histogram (`I`, Linear/Log).
  - Pixel Color Picker (`P`): floating `11×11` loupe with `#RRGGBB`, `rgb(...)`, and `hsl(...)`.
  - Non-destructive Quick Crop & Copy Export (`Ctrl+E`) with aspect presets and PNG/JPEG/WebP quality control.
- **Native Ubuntu / GNOME integration:**
  - Live `org.freedesktop.portal.Settings` sync (`color-scheme` & `accent-color`) via `zbus 6` (zero `tokio`).
  - XDG Trash 1.0 + instant Undo (`Ctrl+Z` / toast button).
  - Mutter-safe adaptive Wayland/X11 clipboard bridge (`image/png`, `text/uri-list` / `x-special/gnome-copied-files`, text) and `org.freedesktop.FileManager1.ShowItems`.
  - External drag-and-drop (`ExternalPaths`).
  - Four original themes: **Carbon Dark**, **Slate Dark**, **Pure Light**, **Paper Light**.

---

## Keyboard Shortcuts

| Shortcut | Action |
| :--- | :--- |
| `Left` / `Right` | Previous / Next image (updates image B in Compare Mode) |
| `Home` / `End` | First / Last image |
| `Scroll` / `+` / `-` | Cursor-centered zoom (5%–3200%) |
| `0` / `1` / `Double-click` | Fit to window / 100% (1:1 native pixels) / Toggle |
| `Drag` | Pan when zoomed in |
| `R` / `Shift+R` | Rotate 90° CW / CCW (non-destructive) |
| `H` / `V` | Flip horizontally / vertically |
| `B` | Toggle virtualized filmstrip |
| `C` | Toggle Compare Mode (`Tab`: layout, `S`: swap A↔B) |
| `I` | Toggle EXIF + live GPU histogram inspector |
| `P` | Toggle Pixel Color Picker (`Click`: copy hex, `Shift+Click`: copy RGB) |
| `Ctrl+E` | Toggle non-destructive Quick Crop (`Enter`: export copy) |
| `G` | Toggle pixel grid overlay (at zoom ≥ 400%) |
| `Space` / `,` / `.` | Play/pause & step animated GIF/APNG/WebP/JXL frames |
| `Shift+D` | Trigger full RAW demosaic from embedded preview |
| `T` | Cycle UI theme (`Carbon Dark` → `Slate Dark` → `Pure Light` → `Paper Light`) |
| `F` / `F11` | Toggle fullscreen |
| `Delete` / `Ctrl+Z` | Move to XDG Trash / Undo restore |
| `Ctrl+C` | Copy hex (in Picker) or full transformed PNG to clipboard |
| `Ctrl+Shift+C` | Copy file URI to clipboard |
| `Ctrl+Shift+R` | Reveal in file manager |
| `Esc` / `Ctrl+W` | Exit active mode / fullscreen / close window |

---

## Build & Install

```bash
# Release build (Wayland + moxcms + full codec matrix, zero nasm required)
cargo build --release

# Install binary, .desktop, AppStream metainfo, and SVG icons to ~/.local
./scripts/install.sh

# Optionally register Lumen as the default viewer for supported image MIME types
./scripts/install.sh --set-default

# Uninstall
./scripts/uninstall.sh
```

Feature flag examples:

```bash
# X11 backend instead of Wayland
cargo build --release --no-default-features --features x11,cms-moxcms,formats-full

# Alternative ICC CMS engines
cargo check -p lumen-app --no-default-features --features wayland,cms-qcms
cargo check -p lumen-app --no-default-features --features wayland,cms-lcms2
```

---

## Benchmarks vs GNOME Loupe

Run the reproducible benchmark script (generates deterministic fixtures in `target/bench-fixtures/`):

```bash
./scripts/benchmark_vs_loupe.sh --quick
cargo bench -p lumen-decode
```

Measured on **16-core Linux (Wayland)**, release build (`2026-12-26`):

| Fixture | Resolution | Min (ms) | Median (ms) | VmRSS (MiB) | PSS (MiB) |
| :--- | :--- | ---: | ---: | ---: | ---: |
| `bench_12mp.jpg` | 4000×3000 | 23.34 | 30.48 | 26.3 | 23.9 |
| `bench_24mp.jpg` | 6000×4000 | 29.51 | 32.38 | 44.8 | 42.4 |
| `bench_12mp.png` | 4000×3000 | 57.78 | 58.78 | 73.9 | 71.5 |
| `bench_12mp.webp` | 4000×3000 | 130.27 | 130.75 | 77.8 | 75.3 |

- **Arrow-key scrubbing (hot LRU cache):** `0.0001 ms/image` (`75.0%` hit rate across 10 × 12 MP JPEGs, `332.98 ms` total cold-to-warm, cache `124.8 MiB / 384 MiB`, `192.0 MiB VmRSS / 189.6 MiB PSS`).
- **Cold startup (first presented Wayland frame with 12 MP JPEG):** `138.43 ms` median, `150.8 MiB VmRSS / 145.3 MiB PSS` (includes Vulkan/`wgpu` device initialization + reduced-IDCT Tier-1 decode, with folder scan, prefetch, and portal D-Bus deferred post-first-frame).
- **24 MP steady-state memory (live Wayland, inside `target/bench-fixtures/`):**
  - **Lumen:** `271.2 MiB VmRSS / 265.6 MiB PSS` (with sibling fixtures prefetched post-first-frame; `44.8 MiB VmRSS / 42.4 MiB PSS` headless decode).
  - **GNOME Loupe:** `226.1 MiB VmRSS / 213.5 MiB PSS`.

---

## Architecture

See [SPEC.md](SPEC.md) for the complete architectural specification, thread model, cancellation protocol, and workspace boundary rules.
