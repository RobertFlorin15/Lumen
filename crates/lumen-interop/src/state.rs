use std::fs;
use std::path::PathBuf;

fn theme_state_path() -> Option<PathBuf> {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    Some(cache.join("lumen").join("theme.state"))
}

/// Loads the last persisted theme slug for instant cold-start theme recall (zero D-Bus latency).
pub fn load_theme_slug() -> Option<String> {
    let path = theme_state_path()?;
    let contents = fs::read_to_string(path).ok()?;
    let trimmed = contents.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Persists the selected theme slug into `$XDG_CACHE_HOME/lumen/theme.state`.
pub fn save_theme_slug(slug: &str) {
    let Some(path) = theme_state_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(path, slug);
}
