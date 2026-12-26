mod cli;
mod orchestrator;

use std::time::Instant;

use gpui::{
    App, AppContext, Bounds, QuitMode, TitlebarOptions, WindowBackgroundAppearance, WindowBounds,
    WindowDecorations, WindowOptions, px, size,
};
use gpui_platform::application;
use lumen_interop::load_theme_slug;
use lumen_ui::{BackendEvent, LumenViewer, ThemeKind, UiCommand};

use crate::cli::CliArgs;
use crate::orchestrator::Orchestrator;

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

    let initial_theme = args
        .theme
        .or_else(|| load_theme_slug().and_then(|s| ThemeKind::from_slug(&s)))
        .unwrap_or(ThemeKind::CarbonDark);

    let (cmd_tx, cmd_rx) = flume::unbounded::<UiCommand>();
    let (event_tx, event_rx) = flume::unbounded::<BackendEvent>();

    // Fire P0 decode IMMEDIATELY before initializing GPUI/Wayland/wgpu!
    let _orchestrator = Orchestrator::start(args.target, (1280, 800), event_tx, cmd_rx);

    let bench_exit = args.bench_exit_after_first_frame;

    application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx: &mut App| {
            let bounds = Bounds::centered(None, size(px(1280.0), px(800.0)), cx);
            let cmd_tx_win = cmd_tx.clone();
            let event_rx_win = event_rx.clone();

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
                        println!("startup_ms={ms:.2}");
                        window.remove_window();
                    }) as Box<dyn FnOnce(&mut gpui::Window, &mut App) + 'static>
                });
                cx.new(|cx| {
                    let v = LumenViewer::new(cmd_tx_win, initial_theme, on_first_frame, cx);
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
