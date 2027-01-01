mod cli;
mod orchestrator;

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use gpui::{
    App, AppContext, Bounds, QuitMode, TitlebarOptions, WindowBackgroundAppearance, WindowBounds,
    WindowDecorations, WindowOptions, px, size,
};
use gpui_platform::application;
use lumen_core::{
    DecodeRequest, FolderSource, GenerationTracker, ImageCache, ImageDecoder, ImageKey,
    LruImageCache, PrefetchPlanner, SortOrder,
};
use lumen_decode::LumenDecoder;
use lumen_interop::{
    IpcRequest, LinuxFolderSource, load_config, load_theme_slug, try_send_to_running_instance,
};
use lumen_ui::{BackendEvent, LumenAssets, LumenViewer, ThemeKind, UiCommand};

use crate::cli::CliArgs;
use crate::orchestrator::Orchestrator;

fn read_memory_mib() -> (f64, f64) {
    let Ok(text) = fs::read_to_string("/proc/self/smaps_rollup") else {
        return (0.0, 0.0);
    };
    let mut rss_kb = 0.0_f64;
    let mut pss_kb = 0.0_f64;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Rss:") {
            rss_kb = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0.0);
        } else if let Some(rest) = line.strip_prefix("Pss:") {
            pss_kb = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0.0);
        }
    }
    (rss_kb / 1024.0, pss_kb / 1024.0)
}

fn run_bench_decode(path: &Path) -> i32 {
    let decoder = LumenDecoder::new();
    let cancel = GenerationTracker::never_cancelled();
    let mut times_ms = Vec::with_capacity(5);
    let mut dims = (0u32, 0u32);
    let mut last_asset = None;

    for _ in 0..5 {
        let key = match fs::metadata(path) {
            Ok(m) => ImageKey::from_path_and_meta(path.to_path_buf(), m.modified().ok(), m.len()),
            Err(_) => ImageKey::from_path_only(path.to_path_buf()),
        };
        let req = DecodeRequest::fast_viewport(key, (1280, 800));
        let t0 = Instant::now();
        match decoder.decode(&req, &cancel) {
            Ok(asset) => {
                let elapsed = t0.elapsed().as_secs_f64() * 1000.0;
                dims = (asset.info.native_width, asset.info.native_height);
                times_ms.push(elapsed);
                last_asset = Some(asset);
            }
            Err(e) => {
                eprintln!("bench-decode failed: {e}");
                return 1;
            }
        }
    }

    let (rss_mib, pss_mib) = read_memory_mib();
    drop(last_asset);
    times_ms.sort_by(|a, b| a.total_cmp(b));
    let min_ms = times_ms[0];
    let median_ms = times_ms[times_ms.len() / 2];
    println!(
        "file={} dims={}x{} decode_min_ms={min_ms:.2} decode_median_ms={median_ms:.2} rss_mib={rss_mib:.1} pss_mib={pss_mib:.1}",
        path.file_name().unwrap_or_default().to_string_lossy(),
        dims.0,
        dims.1
    );
    0
}

fn run_bench_scrub(dir: &Path) -> i32 {
    let folder = LinuxFolderSource::new();
    let Ok(entries) = folder.list_directory(dir, SortOrder::NaturalNameAsc) else {
        eprintln!("bench-scrub: failed to list '{}'", dir.display());
        return 1;
    };
    if entries.is_empty() {
        eprintln!("bench-scrub: no supported images in '{}'", dir.display());
        return 1;
    }

    let cache = LruImageCache::with_default_budget();
    let decoder = LumenDecoder::new();
    let cancel = GenerationTracker::never_cancelled();
    let total_start = Instant::now();

    for (idx, entry) in entries.iter().enumerate() {
        let key = entry.image_key();
        if cache.get(&key).is_none() {
            let req = DecodeRequest::fast_viewport(key.clone(), (1280, 800));
            if let Ok(asset) = decoder.decode(&req, &cancel) {
                cache.set_pinned([key.clone()]);
                cache.insert(key, Arc::new(asset));
            }
        }
        // Simulate forward speculative prefetch of the next neighbor.
        for pf_idx in PrefetchPlanner::plan(idx, entries.len(), 1).into_iter().take(2) {
            let pf_entry = &entries[pf_idx];
            let pf_key = pf_entry.image_key();
            if cache.get(&pf_key).is_none() {
                let req = DecodeRequest::fast_viewport(pf_key.clone(), (1280, 800));
                if let Ok(asset) = decoder.decode(&req, &cancel) {
                    cache.insert(pf_key, Arc::new(asset));
                }
            }
        }
    }

    // Now measure pure forward arrow-key scrub latency (hot cache).
    let scrub_t0 = Instant::now();
    for entry in &entries {
        let key = entry.image_key();
        let _ = cache.get(&key);
    }
    let scrub_mean_ms = (scrub_t0.elapsed().as_secs_f64() * 1000.0) / entries.len() as f64;
    let total_ms = total_start.elapsed().as_secs_f64() * 1000.0;
    let stats = cache.stats();
    let total_lookups = (stats.hits + stats.misses).max(1);
    let hit_rate = (stats.hits as f64 / total_lookups as f64) * 100.0;
    let (rss_mib, pss_mib) = read_memory_mib();
    println!(
        "scrub_images={} scrub_total_ms={total_ms:.2} scrub_hot_mean_ms={scrub_mean_ms:.4} cache_hit_rate={hit_rate:.1}% used_mib={:.1} rss_mib={rss_mib:.1} pss_mib={pss_mib:.1}",
        entries.len(),
        stats.used_bytes as f64 / (1024.0 * 1024.0)
    );
    0
}

/// Pre-selects only the Vulkan ICD matching the GPU with a connected display (or `boot_vga=1`),
/// avoiding slow probing of idle discrete GPUs (e.g. hybrid Intel + NVIDIA) during cold startup.
/// Also disables `wgpu::Backends::GL`'s discarded EGL vendor probe when hardware Vulkan is ready,
/// cutting ~80 MiB of unused NVIDIA/Mesa/LLVM shared library mappings and ~40–50 ms of startup.
///
/// Must be called strictly on the main thread before spawning any threads.
#[cfg(target_os = "linux")]
fn configure_gpu_fast_path() {
    const OVERRIDE_VARS: &[&str] = &[
        "LUMEN_DISABLE_GPU_FAST_PATH",
        "VK_DRIVER_FILES",
        "VK_ICD_FILENAMES",
        "VK_LOADER_DRIVERS_SELECT",
        "VK_LOADER_DRIVERS_DISABLE",
        "GPUI_DEVICE_ID",
        "DRI_PRIME",
        "__NV_PRIME_RENDER_OFFLOAD",
        "WGPU_ADAPTER_NAME",
        "WGPU_BACKEND",
        "LIBGL_ALWAYS_SOFTWARE",
    ];
    if OVERRIDE_VARS.iter().any(|k| std::env::var_os(k).is_some()) {
        return;
    }

    let Ok(drm_entries) = fs::read_dir("/sys/class/drm") else {
        return;
    };

    let mut cards: Vec<(String, String, bool, bool)> = Vec::new();
    for entry in drm_entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("card") || name.contains('-') {
            continue;
        }
        let card_path = entry.path();
        let Ok(vendor_raw) = fs::read_to_string(card_path.join("device/vendor")) else {
            continue;
        };
        let vendor = vendor_raw.trim().to_ascii_lowercase();
        let is_boot_vga = fs::read_to_string(card_path.join("device/boot_vga"))
            .map(|s| s.trim() == "1")
            .unwrap_or(false);
        let prefix = format!("{name}-");
        let has_connected = fs::read_dir("/sys/class/drm")
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| {
                let conn_name = e.file_name().to_string_lossy().into_owned();
                conn_name.starts_with(&prefix)
                    && fs::read_to_string(e.path().join("status"))
                        .map(|s| s.trim() == "connected")
                        .unwrap_or(false)
            });
        cards.push((name, vendor, is_boot_vga, has_connected));
    }

    if cards.is_empty() {
        return;
    }

    let mut selected_vendors: Vec<String> = cards
        .iter()
        .filter(|(_, _, _, connected)| *connected)
        .map(|(_, v, _, _)| v.clone())
        .collect();
    if selected_vendors.is_empty()
        && let Some((_, v, _, _)) = cards.iter().find(|(_, _, boot, _)| *boot)
    {
        selected_vendors.push(v.clone());
    }
    selected_vendors.sort();
    selected_vendors.dedup();

    let icd_dirs = [Path::new("/usr/share/vulkan/icd.d"), Path::new("/etc/vulkan/icd.d")];
    let mut manifest_names: Vec<String> = Vec::new();
    for dir in icd_dirs {
        if let Ok(read) = fs::read_dir(dir) {
            for ent in read.flatten() {
                let fname = ent.file_name().to_string_lossy().into_owned();
                if fname.ends_with(".json") {
                    manifest_names.push(fname);
                }
            }
        }
    }

    let mut globs: Vec<&'static str> = Vec::new();
    for vendor in &selected_vendors {
        let candidates: &[(&str, &str)] = match vendor.as_str() {
            "0x8086" => &[("intel_icd", "intel_icd*"), ("intel_hasvk_icd", "intel_hasvk_icd*")],
            "0x1002" => &[("radeon_icd", "radeon_icd*"), ("amd_icd", "amd_icd*")],
            "0x10de" => &[("nvidia_icd", "nvidia_icd*"), ("nouveau_icd", "nouveau_icd*")],
            _ => &[],
        };
        for &(prefix, glob) in candidates {
            if manifest_names.iter().any(|m| m.starts_with(prefix)) {
                globs.push(glob);
            }
        }
    }

    if !globs.is_empty() {
        let select = globs.join(",");
        // SAFETY: called once on the main thread before spawning any threads.
        unsafe {
            std::env::set_var("VK_LOADER_DRIVERS_SELECT", &select);
        }

        let egl_override_set = [
            "__EGL_VENDOR_LIBRARY_FILENAMES",
            "__EGL_VENDOR_LIBRARY_DIRS",
            "EGL_DRIVER",
        ]
        .iter()
        .any(|k| std::env::var_os(k).is_some());
        let has_vulkan_loader = [
            "/usr/lib/x86_64-linux-gnu/libvulkan.so.1",
            "/usr/lib/aarch64-linux-gnu/libvulkan.so.1",
            "/usr/lib64/libvulkan.so.1",
            "/usr/lib/libvulkan.so.1",
        ]
        .iter()
        .any(|p| Path::new(p).exists());
        if !egl_override_set && has_vulkan_loader {
            // SAFETY: called once on the main thread before spawning any threads.
            unsafe {
                std::env::set_var("__EGL_VENDOR_LIBRARY_FILENAMES", "/dev/null");
            }
        }
    }
}

fn main() {
    let startup_t0 = Instant::now();
    let args = match CliArgs::parse() {
        Ok(a) => a,
        Err(err) => {
            eprintln!("lumen: {err}\n");
            eprint!("{}", CliArgs::help_text());
            std::process::exit(2);
        }
    };

    if args.show_help {
        print!("{}", CliArgs::help_text());
        return;
    }
    if args.show_version {
        println!("lumen {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if let Some(ref p) = args.bench_decode {
        std::process::exit(run_bench_decode(p));
    }
    if let Some(ref d) = args.bench_scrub {
        std::process::exit(run_bench_scrub(d));
    }

    let config = load_config();
    let bench_mode = args.bench_exit_after_first_frame;
    if !bench_mode
        && (args.reuse_instance || config.single_instance)
        && !args.targets.is_empty()
    {
        let resolved: Vec<_> = args
            .targets
            .iter()
            .map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
            .collect();
        let req = IpcRequest {
            paths: resolved,
            start_compare: args.start_compare,
        };
        if try_send_to_running_instance(&req) {
            return;
        }
    }

    #[cfg(target_os = "linux")]
    configure_gpu_fast_path();

    let cli_theme_locked = args.theme.is_some();
    let initial_theme = args
        .theme
        .or_else(|| {
            if config.theme_mode.eq_ignore_ascii_case("auto") {
                None
            } else {
                ThemeKind::from_slug(&config.theme_mode)
            }
        })
        .or_else(|| load_theme_slug().and_then(|s| ThemeKind::from_slug(&s)))
        .unwrap_or(ThemeKind::CarbonDark);

    let (cmd_tx, cmd_rx) = flume::unbounded::<UiCommand>();
    let (event_tx, event_rx) = flume::unbounded::<BackendEvent>();

    // Fire P0 decode IMMEDIATELY before initializing GPUI/Wayland/wgpu!
    let _orchestrator = Orchestrator::start(
        args.targets,
        config.clone(),
        (1280, 800),
        !bench_mode,
        event_tx,
        cmd_tx.clone(),
        cmd_rx,
    );

    let bench_exit = args.bench_exit_after_first_frame;
    let start_compare = args.start_compare;

    application()
        .with_assets(LumenAssets)
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx: &mut App| {
            let bounds = Bounds::centered(None, size(px(1280.0), px(800.0)), cx);
            let cmd_tx_win = cmd_tx.clone();
            let event_rx_win = event_rx.clone();
            let event_rx_init = event_rx.clone();

            let window_options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Lumen".into()),
                    ..Default::default()
                }),
                focus: true,
                show: true,
                window_background: WindowBackgroundAppearance::Transparent,
                window_decorations: Some(WindowDecorations::Client),
                app_id: Some("io.github.lumen.Lumen".to_string()),
                window_min_size: Some(size(px(480.0), px(360.0))),
                ..Default::default()
            };

            let open_task = cx.open_window(window_options, move |window, cx| {
                let on_first_frame = bench_exit.then(|| {
                    Box::new(move |window: &mut gpui::Window, _cx: &mut App| {
                        let ms = startup_t0.elapsed().as_secs_f64() * 1000.0;
                        let (rss_mib, pss_mib) = read_memory_mib();
                        println!("startup_ms={ms:.2} rss_mib={rss_mib:.1} pss_mib={pss_mib:.1}");
                        window.remove_window();
                    }) as Box<dyn FnOnce(&mut gpui::Window, &mut App) + 'static>
                });
                let config_win = config.clone();
                cx.new(|cx| {
                    let mut v = LumenViewer::new(
                        cmd_tx_win,
                        initial_theme,
                        config_win,
                        start_compare,
                        on_first_frame,
                        cx,
                    );
                    v.set_cli_theme_locked(cli_theme_locked);
                    while let Ok(event) = event_rx_init.try_recv() {
                        v.handle_backend_event(event, window, cx);
                    }
                    v.focus_initial(window, cx);
                    v
                })
            });

            cx.spawn(async move |cx| {
                let Ok(handle) = open_task.await else {
                    eprintln!("lumen: failed to open window");
                    return;
                };
                while let Ok(event) = event_rx_win.recv_async().await {
                    let res = handle.update(cx, |view, window, cx| {
                        view.handle_backend_event(event, window, cx);
                    });
                    if res.is_err() {
                        break;
                    }
                }
            })
            .detach();
        });
}
