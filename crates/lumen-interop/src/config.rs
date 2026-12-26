use std::fs;
use std::path::PathBuf;

use lumen_core::{CheckerboardStyle, LumenConfig, SortOrder};

fn config_path() -> Option<PathBuf> {
    let cfg_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(cfg_home.join("lumen").join("config.toml"))
}

/// Parses a minimal flat TOML configuration into `LumenConfig`, ignoring comments & unknown keys.
pub fn parse_config(input: &str) -> LumenConfig {
    let mut cfg = LumenConfig::default();

    for raw in input.lines() {
        let line = strip_inline_comment(raw).trim();
        if line.is_empty() || line.starts_with('[') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        match key {
            "theme_mode" => {
                if let Some(s) = unquote_toml_string(val) {
                    cfg.theme_mode = s;
                }
            }
            "sort_order" => {
                if let Some(s) = unquote_toml_string(val)
                    && let Some(order) = SortOrder::from_slug(&s)
                {
                    cfg.sort_order = order;
                }
            }
            "show_filmstrip" => {
                if let Ok(b) = val.parse::<bool>() {
                    cfg.show_filmstrip = b;
                }
            }
            "slideshow_interval_secs" => {
                if let Ok(n) = val.parse::<u32>() {
                    cfg.slideshow_interval_secs = n;
                }
            }
            "checkerboard_style" => {
                if let Some(s) = unquote_toml_string(val)
                    && let Some(style) = CheckerboardStyle::from_slug(&s)
                {
                    cfg.checkerboard_style = style;
                }
            }
            "ram_budget_mib" => {
                if let Ok(n) = val.parse::<usize>() {
                    cfg.ram_budget_mib = n;
                }
            }
            "gpu_budget_mib" => {
                if let Ok(n) = val.parse::<usize>() {
                    cfg.gpu_budget_mib = n;
                }
            }
            "single_instance" => {
                if let Ok(b) = val.parse::<bool>() {
                    cfg.single_instance = b;
                }
            }
            "auto_detect_qr" => {
                if let Ok(b) = val.parse::<bool>() {
                    cfg.auto_detect_qr = b;
                }
            }
            _ => {}
        }
    }

    cfg.clamp();
    cfg
}

/// Serializes `LumenConfig` into clean, human-readable TOML.
pub fn serialize_config(cfg: &LumenConfig) -> String {
    format!(
        "\
# Lumen configuration (~/.config/lumen/config.toml)
theme_mode = \"{}\" # \"auto\" | \"carbon-dark\" | \"slate-dark\" | \"pure-light\" | \"paper-light\"
sort_order = \"{}\" # \"name-asc\" | \"name-desc\" | \"modified-desc\" | \"modified-asc\" | \"size-desc\" | \"size-asc\"
show_filmstrip = {}
slideshow_interval_secs = {}
checkerboard_style = \"{}\" # \"default\" | \"subtle\" | \"high-contrast\" | \"solid\"
ram_budget_mib = {}
gpu_budget_mib = {}
single_instance = {}
auto_detect_qr = {}
",
        escape_toml_string(&cfg.theme_mode),
        cfg.sort_order.slug(),
        cfg.show_filmstrip,
        cfg.slideshow_interval_secs,
        cfg.checkerboard_style.slug(),
        cfg.ram_budget_mib,
        cfg.gpu_budget_mib,
        cfg.single_instance,
        cfg.auto_detect_qr,
    )
}

fn strip_inline_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn unquote_toml_string(val: &str) -> Option<String> {
    if let Some(inner) = val.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return Some(inner.replace("\\\"", "\"").replace("\\\\", "\\"));
    }
    if let Some(inner) = val.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return Some(inner.to_string());
    }
    None
}

fn escape_toml_string(val: &str) -> String {
    val.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Loads `~/.config/lumen/config.toml`, falling back to defaults if absent or unreadable.
pub fn load_config() -> LumenConfig {
    let Some(path) = config_path() else {
        return LumenConfig::default();
    };
    let Ok(contents) = fs::read_to_string(path) else {
        return LumenConfig::default();
    };
    parse_config(&contents)
}

/// Writes `~/.config/lumen/config.toml` atomically via a temporary sibling file.
pub fn save_config(cfg: &LumenConfig) {
    let Some(path) = config_path() else {
        return;
    };
    if let Some(parent) = path.parent()
        && fs::create_dir_all(parent).is_err()
    {
        return;
    }
    let tmp = path.with_extension("toml.tmp");
    let body = serialize_config(cfg);
    if fs::write(&tmp, body).is_ok() {
        let _ = fs::rename(&tmp, &path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_config_with_comments_unknown_keys_and_clamping() {
        let cfg = LumenConfig {
            theme_mode: "slate-dark".into(),
            sort_order: SortOrder::ModifiedDesc,
            show_filmstrip: true,
            slideshow_interval_secs: 7,
            checkerboard_style: CheckerboardStyle::HighContrast,
            ram_budget_mib: 512,
            gpu_budget_mib: 256,
            single_instance: true,
            auto_detect_qr: false,
        };
        let toml = serialize_config(&cfg);
        let parsed = parse_config(&toml);
        assert_eq!(parsed, cfg);

        let noisy = "\
# leading comment
unknown_key = \"ignored\"
slideshow_interval_secs = 999 # clamped
ram_budget_mib = 8 # clamped
gpu_budget_mib = 9999 # clamped
sort_order = 'largest'
checkerboard_style = \"solid\"
";
        let p2 = parse_config(noisy);
        assert_eq!(p2.slideshow_interval_secs, 60);
        assert_eq!(p2.ram_budget_mib, 64);
        assert_eq!(p2.gpu_budget_mib, 1024);
        assert_eq!(p2.sort_order, SortOrder::SizeDesc);
        assert_eq!(p2.checkerboard_style, CheckerboardStyle::Solid);
        assert_eq!(p2.theme_mode, "auto");
        assert!(!p2.single_instance);
        assert!(p2.auto_detect_qr);
    }
}
