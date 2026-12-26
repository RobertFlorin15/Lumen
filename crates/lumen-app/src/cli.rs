use std::ffi::OsString;
use std::path::PathBuf;

use lexopt::prelude::*;
use lumen_ui::ThemeKind;

fn percent_decode_bytes(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_path_arg(raw: OsString) -> PathBuf {
    let Some(s) = raw.to_str() else {
        return PathBuf::from(raw);
    };
    let Some(rest) = s.strip_prefix("file://") else {
        return PathBuf::from(raw);
    };
    let rest = if let Some(after_host) = rest.strip_prefix("localhost/") {
        format!("/{after_host}")
    } else {
        rest.to_string()
    };
    let decoded = percent_decode_bytes(&rest);
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(OsString::from_vec(decoded))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(&decoded).into_owned())
    }
}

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
                        args.target = Some(parse_path_arg(val));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_path_arg_decodes_file_uris_and_keeps_plain_paths() {
        assert_eq!(
            parse_path_arg(OsString::from("/tmp/plain photo.jpg")),
            PathBuf::from("/tmp/plain photo.jpg")
        );
        assert_eq!(
            parse_path_arg(OsString::from("file:///home/user/my%20photo.jpg")),
            PathBuf::from("/home/user/my photo.jpg")
        );
        assert_eq!(
            parse_path_arg(OsString::from("file://localhost/tmp/poza%201.png")),
            PathBuf::from("/tmp/poza 1.png")
        );
        assert_eq!(
            parse_path_arg(OsString::from("file:///tmp/poz%C4%83.webp")),
            PathBuf::from("/tmp/poză.webp")
        );
    }
}
