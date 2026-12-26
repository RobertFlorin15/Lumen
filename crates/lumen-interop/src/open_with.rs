use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use lumen_core::{ExternalAppEntry, ImageFormat, LumenError};

use crate::thumbnails::FreedesktopThumbnailCache;

const LUMEN_DESKTOP_ID: &str = "io.github.lumen.Lumen.desktop";

fn application_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    if let Some(dh) = data_home {
        dirs.push(dh.join("applications"));
    }

    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| {
            "/usr/local/share:/usr/share:/var/lib/flatpak/exports/share".to_string()
        });
    for d in data_dirs.split(':') {
        if !d.is_empty() {
            dirs.push(PathBuf::from(d).join("applications"));
        }
    }
    dirs
}

/// Lists installed desktop applications whose `MimeType=` matches `format` (or `image/*`).
pub fn list_open_with_apps(format: ImageFormat) -> Vec<ExternalAppEntry> {
    let target_mimes = format.mime_types();
    let mut seen_ids = HashSet::new();
    let mut apps = Vec::new();

    for dir in application_dirs() {
        let Ok(read_dir) = fs::read_dir(&dir) else {
            continue;
        };
        for item in read_dir.flatten() {
            let path = item.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            let Some(desktop_id) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if desktop_id == LUMEN_DESKTOP_ID {
                continue;
            }
            // Per XDG spec, higher-precedence directories override lower-precedence entries.
            if !seen_ids.insert(desktop_id.to_string()) {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            if let Some(entry) = parse_desktop_entry(desktop_id, &text, target_mimes) {
                apps.push(entry);
            }
        }
    }

    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

fn parse_desktop_entry(
    desktop_id: &str,
    content: &str,
    target_mimes: &[&str],
) -> Option<ExternalAppEntry> {
    let mut in_entry = false;
    let mut entry_type: Option<&str> = None;
    let mut name: Option<&str> = None;
    let mut generic_name: Option<&str> = None;
    let mut exec: Option<&str> = None;
    let mut mime_types: Option<&str> = None;
    let mut no_display = false;
    let mut hidden = false;

    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "Type" => entry_type = Some(val),
            "Name" => name = Some(val),
            "GenericName" => generic_name = Some(val),
            "Exec" => exec = Some(val),
            "MimeType" => mime_types = Some(val),
            "NoDisplay" => no_display = val.eq_ignore_ascii_case("true"),
            "Hidden" => hidden = val.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }

    if entry_type != Some("Application") || no_display || hidden {
        return None;
    }
    let name = name?;
    let exec = exec?;
    if name.is_empty() || exec.is_empty() {
        return None;
    }
    let mimes_raw = mime_types?;
    let matches = mimes_raw.split(';').any(|m| {
        let m = m.trim();
        !m.is_empty() && (m == "image/*" || target_mimes.contains(&m))
    });
    if !matches {
        return None;
    }

    Some(ExternalAppEntry {
        desktop_id: desktop_id.to_string(),
        name: name.to_string(),
        generic_name: generic_name.filter(|s| !s.is_empty()).map(str::to_string),
        exec: exec.to_string(),
    })
}

/// Tokenizes a `.desktop` `Exec=` line and substitutes file/URI field codes per XDG spec.
pub fn expand_desktop_exec(exec_line: &str, path: &Path) -> Vec<String> {
    let raw_tokens = split_exec_tokens(exec_line);
    let path_str = path.to_string_lossy().into_owned();
    let abs = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let uri = FreedesktopThumbnailCache::canonical_file_uri(&abs);

    let mut out = Vec::with_capacity(raw_tokens.len() + 1);
    let mut inserted_file = false;

    for token in raw_tokens {
        match token.as_str() {
            "%f" | "%F" => {
                out.push(path_str.clone());
                inserted_file = true;
            }
            "%u" | "%U" => {
                out.push(uri.clone());
                inserted_file = true;
            }
            "%i" | "%c" | "%k" => {}
            other if other.starts_with('%') && other.len() == 2 => {}
            other => {
                if other.contains("%f") || other.contains("%F") {
                    out.push(other.replace("%f", &path_str).replace("%F", &path_str));
                    inserted_file = true;
                } else if other.contains("%u") || other.contains("%U") {
                    out.push(other.replace("%u", &uri).replace("%U", &uri));
                    inserted_file = true;
                } else {
                    out.push(other.replace("%%", "%"));
                }
            }
        }
    }

    if !inserted_file {
        out.push(path_str);
    }
    out
}

fn split_exec_tokens(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            }
            '"' => {
                in_quote = !in_quote;
            }
            c if c.is_whitespace() && !in_quote => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

/// Spawns an external application detached with the given `.desktop` `Exec=` line.
pub fn launch_desktop_exec(exec_line: &str, path: &Path) -> Result<(), LumenError> {
    let argv = expand_desktop_exec(exec_line, path);
    let Some((prog, args)) = argv.split_first() else {
        return Err(LumenError::Interop("empty desktop Exec command".into()));
    };
    Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| LumenError::Interop(format!("failed to launch '{prog}': {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_matching_desktop_entry_and_skips_nodisplay() {
        let valid = "\
[Desktop Entry]
Type=Application
Name=GIMP
GenericName=Image Editor
Exec=gimp-2.10 %U
MimeType=image/jpeg;image/png;
";
        let entry = parse_desktop_entry("gimp.desktop", valid, &["image/jpeg"]).unwrap();
        assert_eq!(entry.name, "GIMP");
        assert_eq!(entry.generic_name.as_deref(), Some("Image Editor"));

        let hidden = "\
[Desktop Entry]
Type=Application
Name=HiddenViewer
Exec=hidden %f
NoDisplay=true
MimeType=image/jpeg;
";
        assert!(parse_desktop_entry("hidden.desktop", hidden, &["image/jpeg"]).is_none());

        let mismatch = "\
[Desktop Entry]
Type=Application
Name=TextEditor
Exec=gedit %U
MimeType=text/plain;
";
        assert!(parse_desktop_entry("gedit.desktop", mismatch, &["image/jpeg"]).is_none());
    }

    #[test]
    fn expands_desktop_exec_tokens_and_appends_when_missing() {
        let path = Path::new("/tmp/my photo.jpg");
        let argv = expand_desktop_exec("env FOO=1 \"/usr/bin/my app\" %f %i", path);
        assert_eq!(argv, vec!["env", "FOO=1", "/usr/bin/my app", "/tmp/my photo.jpg"]);

        let argv_append = expand_desktop_exec("custom-viewer --fullscreen", path);
        assert_eq!(
            argv_append,
            vec!["custom-viewer", "--fullscreen", "/tmp/my photo.jpg"]
        );

        let argv_uri = expand_desktop_exec("gimp %U", path);
        assert_eq!(argv_uri[0], "gimp");
        assert!(argv_uri[1].starts_with("file:///"));
        assert!(argv_uri[1].contains("my%20photo.jpg"));
    }
}
