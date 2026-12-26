use std::path::PathBuf;

use lexopt::prelude::*;
use lumen_ui::ThemeKind;

#[derive(Debug, Default)]
pub struct CliArgs {
    pub target: Option<PathBuf>,
    pub theme: Option<ThemeKind>,
    pub bench_exit_after_first_frame: bool,
    pub bench_decode: Option<PathBuf>,
    pub bench_scrub: Option<PathBuf>,
    pub show_help: bool,
    pub show_version: bool,
}

impl CliArgs {
    pub fn parse() -> Result<Self, String> {
        let mut args = Self::default();
        let mut parser = lexopt::Parser::from_env();

        while let Some(arg) = parser.next().map_err(|e| e.to_string())? {
            match arg {
                Short('h') | Long("help") => {
                    args.show_help = true;
                    return Ok(args);
                }
                Short('V') | Long("version") => {
                    args.show_version = true;
                    return Ok(args);
                }
                Long("theme") => {
                    let val = parser
                        .value()
                        .map_err(|e| e.to_string())?
                        .string()
                        .map_err(|e| e.to_string())?;
                    args.theme = Some(ThemeKind::from_slug(&val).ok_or_else(|| {
                        format!(
                            "unknown theme '{val}' (expected carbon-dark, slate-dark, pure-light, paper-light)"
                        )
                    })?);
                }
                Long("bench-exit-after-first-frame") => {
                    args.bench_exit_after_first_frame = true;
                }
                Long("bench-decode") => {
                    let val = parser.value().map_err(|e| e.to_string())?;
                    args.bench_decode = Some(PathBuf::from(val));
                }
                Long("bench-scrub") => {
                    let val = parser.value().map_err(|e| e.to_string())?;
                    args.bench_scrub = Some(PathBuf::from(val));
                }
                Value(val) => {
                    if args.target.is_none() {
                        args.target = Some(PathBuf::from(val));
                    }
                }
                other => {
                    return Err(format!("unexpected argument: {other:?}"));
                }
            }
        }

        Ok(args)
    }

    pub fn help_text() -> &'static str {
        "\
Lumen — ultra-fast GPU-accelerated Linux image viewer

USAGE:
    lumen [OPTIONS] [PATH]

ARGS:
    [PATH]                          Image file or directory to open

OPTIONS:
    --theme <THEME>                 carbon-dark | slate-dark | pure-light | paper-light
    --bench-exit-after-first-frame  Print startup latency (ms) after first frame and exit
    --bench-decode <PATH>           Headless decode + Tier-1 viewport benchmark (5 runs)
    --bench-scrub <DIR>             Headless arrow-key scrub + cache hit benchmark
    -h, --help                      Print help information
    -V, --version                   Print version information
"
    }
}
