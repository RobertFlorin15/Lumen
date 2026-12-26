use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::OpenOptionsExt;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::Poll;
use std::time::{SystemTime, UNIX_EPOCH};

use futures_core::Stream;
use lumen_core::{LumenError, PrintOutcome};
use zbus::{Connection, Fd, OwnedObjectPath, OwnedVariant, Proxy, Variant};

const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PRINT_IFACE: &str = "org.freedesktop.portal.Print";
const REQUEST_IFACE: &str = "org.freedesktop.portal.Request";

const PT_PER_MM: f32 = 72.0 / 25.4;

static TOKEN_SEQ: AtomicU64 = AtomicU64::new(1);

/// Page geometry in PostScript points (`1 pt = 1/72 in`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PrintPageLayout {
    pub width_pt: f32,
    pub height_pt: f32,
    pub margin_top_pt: f32,
    pub margin_bottom_pt: f32,
    pub margin_left_pt: f32,
    pub margin_right_pt: f32,
}

impl PrintPageLayout {
    /// Standard A4 portrait (`210 × 297 mm`, `10 mm` margins).
    pub fn a4_portrait() -> Self {
        let m = mm_to_pt(10.0);
        Self {
            width_pt: mm_to_pt(210.0),
            height_pt: mm_to_pt(297.0),
            margin_top_pt: m,
            margin_bottom_pt: m,
            margin_left_pt: m,
            margin_right_pt: m,
        }
    }

    pub fn for_image_aspect(img_w: u32, img_h: u32) -> Self {
        let p = Self::a4_portrait();
        if img_w > img_h {
            Self {
                width_pt: p.height_pt,
                height_pt: p.width_pt,
                ..p
            }
        } else {
            p
        }
    }

    /// Parses portal `page-setup` dimensions (in mm) + orientation string safely.
    #[allow(clippy::too_many_arguments)]
    pub fn from_portal_values(
        width_mm: Option<f64>,
        height_mm: Option<f64>,
        margin_top_mm: Option<f64>,
        margin_bottom_mm: Option<f64>,
        margin_left_mm: Option<f64>,
        margin_right_mm: Option<f64>,
        orientation: Option<&str>,
        img_w: u32,
        img_h: u32,
    ) -> Self {
        let fallback = Self::for_image_aspect(img_w, img_h);
        let mut w = width_mm
            .filter(|v| v.is_finite() && *v > 10.0)
            .map(|v| mm_to_pt(v as f32))
            .unwrap_or(fallback.width_pt);
        let mut h = height_mm
            .filter(|v| v.is_finite() && *v > 10.0)
            .map(|v| mm_to_pt(v as f32))
            .unwrap_or(fallback.height_pt);

        let mut mt = margin_top_mm
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|v| mm_to_pt(v as f32))
            .unwrap_or(fallback.margin_top_pt);
        let mut mb = margin_bottom_mm
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|v| mm_to_pt(v as f32))
            .unwrap_or(fallback.margin_bottom_pt);
        let mut ml = margin_left_mm
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|v| mm_to_pt(v as f32))
            .unwrap_or(fallback.margin_left_pt);
        let mut mr = margin_right_mm
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|v| mm_to_pt(v as f32))
            .unwrap_or(fallback.margin_right_pt);

        let want_landscape = orientation.is_some_and(|o| o.contains("landscape"));
        let want_portrait = orientation.is_some_and(|o| o.contains("portrait"));
        if (want_landscape && w < h) || (want_portrait && w > h) {
            std::mem::swap(&mut w, &mut h);
            let (old_mt, old_mb, old_ml, old_mr) = (mt, mb, ml, mr);
            mt = old_ml;
            mb = old_mr;
            ml = old_mb;
            mr = old_mt;
        }

        // Clamp margins so printable area stays strictly positive.
        let max_h_margin = (w * 0.4).max(0.0);
        let max_v_margin = (h * 0.4).max(0.0);
        Self {
            width_pt: w,
            height_pt: h,
            margin_top_pt: mt.min(max_v_margin),
            margin_bottom_pt: mb.min(max_v_margin),
            margin_left_pt: ml.min(max_h_margin),
            margin_right_pt: mr.min(max_h_margin),
        }
    }
}

pub fn mm_to_pt(mm: f32) -> f32 {
    mm * PT_PER_MM
}

/// Generates a valid single-page PDF 1.4 embedding a JPEG XObject centered and scaled to fit
/// inside the printable region of `page`.
pub fn build_single_page_jpeg_pdf(
    jpeg_bytes: &[u8],
    img_w: u32,
    img_h: u32,
    page: PrintPageLayout,
) -> Result<Vec<u8>, LumenError> {
    if jpeg_bytes.is_empty() || img_w == 0 || img_h == 0 {
        return Err(LumenError::Interop("cannot build PDF from empty image".into()));
    }
    let avail_w = (page.width_pt - page.margin_left_pt - page.margin_right_pt).max(1.0);
    let avail_h = (page.height_pt - page.margin_top_pt - page.margin_bottom_pt).max(1.0);
    let scale = (avail_w / img_w as f32).min(avail_h / img_h as f32);
    let draw_w = img_w as f32 * scale;
    let draw_h = img_h as f32 * scale;
    let offset_x = page.margin_left_pt + (avail_w - draw_w) * 0.5;
    let offset_y = page.margin_bottom_pt + (avail_h - draw_h) * 0.5;

    let content = format!(
        "q\n{draw_w:.3} 0 0 {draw_h:.3} {offset_x:.3} {offset_y:.3} cm\n/Im0 Do\nQ\n"
    );

    let mut pdf = Vec::with_capacity(jpeg_bytes.len() + 1024);
    pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");

    let mut offsets = [0usize; 6];

    offsets[1] = pdf.len();
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    offsets[2] = pdf.len();
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");

    offsets[3] = pdf.len();
    let page_obj = format!(
        "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {:.2} {:.2}] \
         /Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R >>\nendobj\n",
        page.width_pt, page.height_pt
    );
    pdf.extend_from_slice(page_obj.as_bytes());

    offsets[4] = pdf.len();
    let img_header = format!(
        "4 0 obj\n<< /Type /XObject /Subtype /Image /Width {img_w} /Height {img_h} \
         /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
        jpeg_bytes.len()
    );
    pdf.extend_from_slice(img_header.as_bytes());
    pdf.extend_from_slice(jpeg_bytes);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");

    offsets[5] = pdf.len();
    let content_obj = format!(
        "5 0 obj\n<< /Length {} >>\nstream\n{content}endstream\nendobj\n",
        content.len()
    );
    pdf.extend_from_slice(content_obj.as_bytes());

    let xref_pos = pdf.len();
    pdf.extend_from_slice(b"xref\n0 6\n");
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for off in &offsets[1..6] {
        let line = format!("{off:010} 00000 n \n");
        pdf.extend_from_slice(line.as_bytes());
    }
    let trailer = format!(
        "trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n"
    );
    pdf.extend_from_slice(trailer.as_bytes());
    Ok(pdf)
}

fn next_handle_token(prefix: &str) -> String {
    let seq = TOKEN_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}_{}_{seq}", std::process::id())
}

fn request_object_path(conn: &Connection, token: &str) -> Result<String, LumenError> {
    let unique = conn
        .unique_name()
        .ok_or_else(|| LumenError::Interop("D-Bus connection has no unique name".into()))?;
    let cleaned = unique.as_str().trim_start_matches(':').replace('.', "_");
    Ok(format!(
        "/org/freedesktop/portal/desktop/request/{cleaned}/{token}"
    ))
}

async fn await_portal_response(
    stream: &mut (impl Stream<Item = zbus::Message> + Unpin),
) -> Result<(u32, HashMap<String, OwnedVariant>), LumenError> {
    let msg = std::future::poll_fn(|cx| match Pin::new(&mut *stream).poll_next(cx) {
        Poll::Ready(Some(m)) => Poll::Ready(Some(m)),
        Poll::Ready(None) => Poll::Ready(None),
        Poll::Pending => Poll::Pending,
    })
    .await
    .ok_or_else(|| LumenError::Interop("print portal request stream closed early".into()))?;

    msg.body()
        .deserialize::<(u32, HashMap<String, OwnedVariant>)>()
        .map_err(|e| LumenError::Interop(format!("invalid print portal response: {e}")))
}

fn inner_variant_f64(val: &Variant<'_>) -> Option<f64> {
    if let Ok(inner) = val.downcast_ref::<Variant<'_>>() {
        return inner.downcast_ref::<f64>().ok();
    }
    val.downcast_ref::<f64>().ok()
}

fn inner_variant_string(val: &Variant<'_>) -> Option<String> {
    if let Ok(inner) = val.downcast_ref::<Variant<'_>>() {
        return inner.downcast_ref::<String>().ok();
    }
    val.downcast_ref::<String>().ok()
}

fn parse_page_setup(
    results: &HashMap<String, OwnedVariant>,
    img_w: u32,
    img_h: u32,
) -> PrintPageLayout {
    let Some(setup_var) = results.get("page-setup") else {
        return PrintPageLayout::for_image_aspect(img_w, img_h);
    };
    let unwrapped_owned = setup_var.downcast_ref::<Variant<'_>>().ok();
    let unwrapped: &Variant<'_> = match unwrapped_owned.as_ref() {
        Some(v) => v,
        None => setup_var,
    };
    let Variant::Dict(dict) = unwrapped else {
        return PrintPageLayout::for_image_aspect(img_w, img_h);
    };

    let mut width_mm = None;
    let mut height_mm = None;
    let mut margin_top_mm = None;
    let mut margin_bottom_mm = None;
    let mut margin_left_mm = None;
    let mut margin_right_mm = None;
    let mut orientation = None;

    for (k, v) in dict.iter() {
        let Ok(key) = k.downcast_ref::<&str>() else {
            continue;
        };
        match key {
            "Width" => width_mm = inner_variant_f64(v),
            "Height" => height_mm = inner_variant_f64(v),
            "MarginTop" => margin_top_mm = inner_variant_f64(v),
            "MarginBottom" => margin_bottom_mm = inner_variant_f64(v),
            "MarginLeft" => margin_left_mm = inner_variant_f64(v),
            "MarginRight" => margin_right_mm = inner_variant_f64(v),
            "Orientation" => orientation = inner_variant_string(v),
            _ => {}
        }
    }

    PrintPageLayout::from_portal_values(
        width_mm,
        height_mm,
        margin_top_mm,
        margin_bottom_mm,
        margin_left_mm,
        margin_right_mm,
        orientation.as_deref(),
        img_w,
        img_h,
    )
}

fn create_unlinked_temp_pdf(pdf_bytes: &[u8]) -> Result<fs::File, LumenError> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!(
        "lumen_print_{}_{nanos}_{}.pdf",
        std::process::id(),
        TOKEN_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|e| LumenError::io(&path, e))?;
    // Immediately unlink so the OS reclaims storage even if the process terminates abruptly.
    let _ = fs::remove_file(&path);
    file.write_all(pdf_bytes)
        .map_err(|e| LumenError::Interop(format!("failed to write temp print PDF: {e}")))?;
    file.flush()
        .map_err(|e| LumenError::Interop(format!("failed to flush temp print PDF: {e}")))?;
    file.seek(SeekFrom::Start(0))
        .map_err(|e| LumenError::Interop(format!("failed to rewind temp print PDF: {e}")))?;
    Ok(file)
}

/// Opens the native GNOME/Freedesktop Print Portal dialog (`PreparePrint` -> PDF -> `Print`).
pub fn print_image_via_portal(
    title: &str,
    jpeg_bytes: &[u8],
    img_w: u32,
    img_h: u32,
) -> Result<PrintOutcome, LumenError> {
    zbus::block_on(async move {
        let conn = Connection::session()
            .await
            .map_err(|e| LumenError::Interop(format!("session D-Bus connect failed: {e}")))?;
        let print_proxy = Proxy::new(&conn, PORTAL_DEST, PORTAL_PATH, PRINT_IFACE)
            .await
            .map_err(|e| LumenError::Interop(format!("print portal proxy failed: {e}")))?;

        let prep_token = next_handle_token("lumen_prep");
        let prep_path_str = request_object_path(&conn, &prep_token)?;
        let prep_req_proxy =
            Proxy::new(&conn, PORTAL_DEST, prep_path_str.as_str(), REQUEST_IFACE)
                .await
                .map_err(|e| LumenError::Interop(format!("request proxy failed: {e}")))?;
        let mut prep_stream = prep_req_proxy
            .receive_signal("Response")
            .await
            .map_err(|e| LumenError::Interop(format!("Response signal subscribe failed: {e}")))?;

        let settings: HashMap<&str, Variant<'_>> = HashMap::new();
        let mut page_setup_hint: HashMap<&str, Variant<'_>> = HashMap::new();
        let hint_orient = if img_w > img_h {
            "landscape"
        } else {
            "portrait"
        };
        page_setup_hint.insert("Orientation", Variant::from(hint_orient));

        let mut prep_options: HashMap<&str, Variant<'_>> = HashMap::new();
        prep_options.insert("handle_token", Variant::from(prep_token.as_str()));

        let _: OwnedObjectPath = print_proxy
            .call(
                "PreparePrint",
                &("", title, settings, page_setup_hint, prep_options),
            )
            .await
            .map_err(|e| LumenError::Interop(format!("PreparePrint failed: {e}")))?;

        let (code, results) = await_portal_response(&mut prep_stream).await?;
        if code == 1 {
            return Ok(PrintOutcome::Cancelled);
        }
        if code != 0 {
            return Err(LumenError::Interop(format!(
                "print dialog failed with code {code}"
            )));
        }

        let token = results
            .get("token")
            .and_then(|val| {
                if let Ok(inner) = val.downcast_ref::<Variant<'_>>() {
                    inner.downcast_ref::<u32>().ok()
                } else {
                    val.downcast_ref::<u32>().ok()
                }
            })
            .ok_or_else(|| LumenError::Interop("print portal did not return job token".into()))?;
        let layout = parse_page_setup(&results, img_w, img_h);
        let pdf_bytes = build_single_page_jpeg_pdf(jpeg_bytes, img_w, img_h, layout)?;
        let pdf_file = create_unlinked_temp_pdf(&pdf_bytes)?;

        let job_token = next_handle_token("lumen_print");
        let job_path_str = request_object_path(&conn, &job_token)?;
        let job_req_proxy = Proxy::new(&conn, PORTAL_DEST, job_path_str.as_str(), REQUEST_IFACE)
            .await
            .map_err(|e| LumenError::Interop(format!("print job request proxy failed: {e}")))?;
        let mut job_stream = job_req_proxy
            .receive_signal("Response")
            .await
            .map_err(|e| LumenError::Interop(format!("print job signal failed: {e}")))?;

        let mut print_options: HashMap<&str, Variant<'_>> = HashMap::new();
        print_options.insert("handle_token", Variant::from(job_token.as_str()));
        print_options.insert("token", Variant::from(token));

        let _: OwnedObjectPath = print_proxy
            .call("Print", &("", title, Fd::from(pdf_file.as_fd()), print_options))
            .await
            .map_err(|e| LumenError::Interop(format!("Print call failed: {e}")))?;

        let (print_code, _) = await_portal_response(&mut job_stream).await?;
        match print_code {
            0 => Ok(PrintOutcome::Sent),
            1 => Ok(PrintOutcome::Cancelled),
            other => Err(LumenError::Interop(format!(
                "print job failed with code {other}"
            ))),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_valid_single_page_pdf_with_accurate_xref() {
        let fake_jpeg = b"\xFF\xD8\xFF\xE0FAKEJPEGDATA\xFF\xD9";
        for (w, h) in [(800u32, 1200u32), (1600u32, 900u32)] {
            let layout = PrintPageLayout::for_image_aspect(w, h);
            let pdf = build_single_page_jpeg_pdf(fake_jpeg, w, h, layout).unwrap();
            assert!(pdf.starts_with(b"%PDF-1.4\n"));
            assert!(pdf.ends_with(b"%%EOF\n"));

            let text = String::from_utf8_lossy(&pdf);
            assert!(text.contains("/Filter /DCTDecode"));
            assert!(text.contains(&format!("/Width {w}")));
            assert!(text.contains(&format!("/Height {h}")));

            let xref_idx = text.find("xref\n0 6\n").unwrap();
            let xref_lines: Vec<&str> = text[xref_idx..].lines().collect();
            for obj_num in 1..=5usize {
                let offset: usize = xref_lines[2 + obj_num]
                    .split_whitespace()
                    .next()
                    .unwrap()
                    .parse()
                    .unwrap();
                let expected = format!("{obj_num} 0 obj\n");
                assert!(
                    pdf[offset..].starts_with(expected.as_bytes()),
                    "bad xref offset {offset} for obj {obj_num}"
                );
            }
        }
    }

    #[test]
    fn portal_page_layout_handles_orientation_and_clamps_margins() {
        let a4_land = PrintPageLayout::from_portal_values(
            Some(210.0),
            Some(297.0),
            Some(10.0),
            Some(12.0),
            Some(8.0),
            Some(6.0),
            Some("landscape"),
            800,
            600,
        );
        assert!(a4_land.width_pt > a4_land.height_pt);
        assert!((a4_land.width_pt - mm_to_pt(297.0)).abs() < 0.05);

        let clamped = PrintPageLayout::from_portal_values(
            Some(100.0),
            Some(100.0),
            Some(90.0),
            Some(90.0),
            Some(90.0),
            Some(90.0),
            None,
            100,
            100,
        );
        let avail_w = clamped.width_pt - clamped.margin_left_pt - clamped.margin_right_pt;
        let avail_h = clamped.height_pt - clamped.margin_top_pt - clamped.margin_bottom_pt;
        assert!(avail_w > 1.0 && avail_h > 1.0);
    }
}
