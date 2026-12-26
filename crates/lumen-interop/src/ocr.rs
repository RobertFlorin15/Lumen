use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use lumen_core::LumenError;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

const INSTALL_HINT: &str =
    "OCR requires tesseract-ocr (install with: sudo apt install tesseract-ocr)";

/// Selects the best installed Tesseract language argument from `--list-langs` entries.
///
/// Prefers `eng+ron` when both are installed, else `eng`, else the first non-`osd` pack.
pub fn select_tesseract_lang_arg(langs: &[String]) -> Option<String> {
    let cleaned: Vec<&str> = langs
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("osd"))
        .collect();
    if cleaned.is_empty() {
        return None;
    }
    let has_eng = cleaned.contains(&"eng");
    let has_ron = cleaned.contains(&"ron");
    if has_eng && has_ron {
        Some("eng+ron".to_string())
    } else if has_eng {
        Some("eng".to_string())
    } else {
        Some(cleaned[0].to_string())
    }
}

/// Normalizes raw Tesseract stdout (line endings, form-feeds, trailing spaces, excess blank lines).
pub fn clean_ocr_output(raw: &str) -> String {
    let normalized = raw.replace("\r\n", "\n").replace(['\r', '\x0c'], "\n");
    let mut lines: Vec<&str> = Vec::new();
    let mut blank_run = 0usize;
    for line in normalized.lines() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !lines.is_empty() {
                lines.push("");
            }
        } else {
            blank_run = 0;
            lines.push(trimmed);
        }
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

struct TempPngGuard(PathBuf);

impl Drop for TempPngGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn write_temp_png(png_bytes: &[u8]) -> Result<TempPngGuard, LumenError> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "lumen-ocr-{}-{nanos}-{seq}.png",
        std::process::id()
    ));

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }

    let mut file = opts
        .open(&path)
        .map_err(|e| LumenError::Interop(format!("OCR temp file failed: {e}")))?;
    file.write_all(png_bytes)
        .map_err(|e| LumenError::Interop(format!("OCR temp write failed: {e}")))?;
    Ok(TempPngGuard(path))
}

fn detect_installed_langs() -> Vec<String> {
    let Ok(output) = Command::new("tesseract")
        .arg("--list-langs")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .skip_while(|line| line.contains("List of available languages"))
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty() && !line.contains(' '))
        .collect()
}

/// Runs local offline OCR via `tesseract` if installed; never touches the network.
pub fn run_tesseract_ocr(png_bytes: &[u8]) -> Result<String, LumenError> {
    if png_bytes.is_empty() {
        return Err(LumenError::Interop("OCR input image is empty".into()));
    }

    // Probe lazily so startup pays zero cost when OCR is never invoked.
    let probe = Command::new("tesseract")
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match probe {
        Ok(status) if status.success() => {}
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Err(LumenError::Interop(INSTALL_HINT.to_string()));
        }
        _ => {
            return Err(LumenError::Interop(INSTALL_HINT.to_string()));
        }
    }

    let langs = detect_installed_langs();
    let lang_arg = select_tesseract_lang_arg(&langs);
    let tmp = write_temp_png(png_bytes)?;

    let mut cmd = Command::new("tesseract");
    cmd.arg(&tmp.0)
        .arg("stdout")
        .stdin(Stdio::null())
        .stderr(Stdio::piped());
    if let Some(ref lang) = lang_arg {
        cmd.arg("-l").arg(lang);
    }

    let output = cmd.output().map_err(|e| {
        if e.kind() == ErrorKind::NotFound {
            LumenError::Interop(INSTALL_HINT.to_string())
        } else {
            LumenError::Interop(format!("OCR execution failed: {e}"))
        }
    })?;
    drop(tmp);

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.lines().next().unwrap_or("unknown tesseract error");
        return Err(LumenError::Interop(format!("OCR failed: {detail}")));
    }

    let text = clean_ocr_output(&String::from_utf8_lossy(&output.stdout));
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_best_tesseract_language_pack() {
        assert_eq!(select_tesseract_lang_arg(&[]), None);
        assert_eq!(select_tesseract_lang_arg(&["osd".into()]), None);
        assert_eq!(
            select_tesseract_lang_arg(&["osd".into(), "deu".into()]),
            Some("deu".into())
        );
        assert_eq!(
            select_tesseract_lang_arg(&["deu".into(), "eng".into()]),
            Some("eng".into())
        );
        assert_eq!(
            select_tesseract_lang_arg(&["ron".into(), "eng".into(), "osd".into()]),
            Some("eng+ron".into())
        );
    }

    #[test]
    fn cleans_ocr_whitespace_and_form_feeds() {
        let raw = "\n\nHello world   \r\n\r\n\r\nSecond line\t \x0cThird line\n\n";
        assert_eq!(
            clean_ocr_output(raw),
            "Hello world\n\nSecond line\nThird line"
        );
        assert_eq!(clean_ocr_output("  \x0c\r\n  "), "");
    }
}
