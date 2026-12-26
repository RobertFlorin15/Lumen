use lumen_core::{ColorSpaceInfo, LumenError};

/// Returns the active ICC color management backend selected at compile time.
pub fn cms_backend_name() -> &'static str {
    #[cfg(feature = "cms-moxcms")]
    {
        return "moxcms";
    }
    #[cfg(all(not(feature = "cms-moxcms"), feature = "cms-qcms"))]
    {
        return "qcms";
    }
    #[cfg(all(
        not(feature = "cms-moxcms"),
        not(feature = "cms-qcms"),
        feature = "cms-lcms2"
    ))]
    {
        return "lcms2";
    }
    #[allow(unreachable_code)]
    "none"
}

/// Extracts the ICC `desc` tag string (supporting both ASCII `desc` and UTF-16BE `mluc`).
pub fn extract_icc_description(icc: &[u8]) -> Option<String> {
    if icc.len() < 132 {
        return None;
    }
    let tag_count = u32::from_be_bytes([icc[128], icc[129], icc[130], icc[131]]) as usize;
    let table_end = 132usize.checked_add(tag_count.checked_mul(12)?)?;
    if table_end > icc.len() {
        return None;
    }

    for i in 0..tag_count {
        let base = 132 + i * 12;
        if &icc[base..base + 4] != b"desc" {
            continue;
        }
        let offset = u32::from_be_bytes([
            icc[base + 4],
            icc[base + 5],
            icc[base + 6],
            icc[base + 7],
        ]) as usize;
        let len = u32::from_be_bytes([
            icc[base + 8],
            icc[base + 9],
            icc[base + 10],
            icc[base + 11],
        ]) as usize;
        let end = offset.checked_add(len)?;
        if end > icc.len() || len < 12 {
            return None;
        }
        let tag = &icc[offset..end];
        match &tag[0..4] {
            b"desc" => {
                let ascii_len = u32::from_be_bytes([tag[8], tag[9], tag[10], tag[11]]) as usize;
                let str_end = 12usize.checked_add(ascii_len)?.min(tag.len());
                let raw = &tag[12..str_end];
                let s = String::from_utf8_lossy(raw)
                    .trim_end_matches('\0')
                    .trim()
                    .to_string();
                if !s.is_empty() {
                    return Some(s);
                }
            }
            b"mluc" => {
                if tag.len() < 28 {
                    return None;
                }
                let rec_count = u32::from_be_bytes([tag[8], tag[9], tag[10], tag[11]]) as usize;
                let rec_size = u32::from_be_bytes([tag[12], tag[13], tag[14], tag[15]]) as usize;
                if rec_count == 0 || rec_size < 12 || tag.len() < 16 + rec_size {
                    return None;
                }
                let str_len = u32::from_be_bytes([tag[20], tag[21], tag[22], tag[23]]) as usize;
                let str_off = u32::from_be_bytes([tag[24], tag[25], tag[26], tag[27]]) as usize;
                let str_end = str_off.checked_add(str_len)?;
                if str_end > tag.len() || str_len < 2 {
                    return None;
                }
                let u16s: Vec<u16> = tag[str_off..str_end]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
                    .collect();
                let s = String::from_utf16_lossy(&u16s)
                    .trim_end_matches('\0')
                    .trim()
                    .to_string();
                if !s.is_empty() {
                    return Some(s);
                }
            }
            _ => {}
        }
    }
    None
}

/// Classifies an embedded ICC profile into a semantic `ColorSpaceInfo` badge.
pub fn classify_icc_profile(icc: &[u8]) -> ColorSpaceInfo {
    if icc.is_empty() {
        return ColorSpaceInfo::SRgb;
    }
    let Some(desc) = extract_icc_description(icc) else {
        return ColorSpaceInfo::IccProfile {
            description: "ICC".into(),
        };
    };
    let lower = desc.to_ascii_lowercase();
    if lower.contains("display p3") || lower == "p3" || lower.contains("dci-p3") {
        ColorSpaceInfo::DisplayP3
    } else if lower.contains("adobe rgb") || lower.contains("adobergb") {
        ColorSpaceInfo::AdobeRgb
    } else if lower.contains("srgb") || lower.contains("iec61966") {
        ColorSpaceInfo::SRgb
    } else {
        ColorSpaceInfo::IccProfile { description: desc }
    }
}

/// Returns true if an ICC profile represents standard sRGB (conversion can be skipped).
pub fn is_srgb_icc(info: &ColorSpaceInfo) -> bool {
    matches!(info, ColorSpaceInfo::SRgb)
}

/// Converts a packed BGRA8 buffer in-place from an embedded ICC profile to sRGB.
pub fn convert_icc_to_srgb_bgra(icc_profile: &[u8], bgra: &mut [u8]) -> Result<(), LumenError> {
    if icc_profile.is_empty() || bgra.is_empty() {
        return Ok(());
    }

    #[cfg(feature = "cms-moxcms")]
    {
        use crate::bgra::swap_rb_in_place;
        use moxcms::{ColorProfile, Layout, TransformOptions};

        let src_profile = ColorProfile::new_from_slice(icc_profile)
            .map_err(|e| LumenError::Decode(format!("invalid ICC profile: {e}")))?;
        let dst_profile = ColorProfile::new_srgb();
        let transform = src_profile
            .create_transform_8bit(
                Layout::Rgba,
                &dst_profile,
                Layout::Rgba,
                TransformOptions::default(),
            )
            .map_err(|e| LumenError::Decode(format!("ICC transform build failed: {e}")))?;

        const CHUNK_BYTES: usize = 64 * 1024;
        let mut tmp = vec![0u8; CHUNK_BYTES.min(bgra.len())];
        for chunk in bgra.chunks_mut(CHUNK_BYTES) {
            for (dst, src) in tmp[..chunk.len()]
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(chunk.as_chunks::<4>().0)
            {
                *dst = [src[2], src[1], src[0], src[3]];
            }
            transform
                .transform(&tmp[..chunk.len()], chunk)
                .map_err(|e| LumenError::Decode(format!("ICC transform failed: {e}")))?;
            swap_rb_in_place(chunk);
        }
        return Ok(());
    }

    #[cfg(all(not(feature = "cms-moxcms"), feature = "cms-qcms"))]
    {
        let src = qcms::Profile::new_from_slice(icc_profile, false)
            .ok_or_else(|| LumenError::Decode("qcms: invalid ICC profile".into()))?;
        if src.is_sRGB() {
            return Ok(());
        }
        let mut dst = qcms::Profile::new_sRGB();
        dst.precache_output_transform();
        let transform = qcms::Transform::new(&src, &dst, qcms::DataType::BGRA8, qcms::Intent::Perceptual)
            .ok_or_else(|| LumenError::Decode("qcms: failed to build ICC transform".into()))?;
        transform.apply(bgra);
        return Ok(());
    }

    #[cfg(all(
        not(feature = "cms-moxcms"),
        not(feature = "cms-qcms"),
        feature = "cms-lcms2"
    ))]
    {
        let src = lcms2::Profile::new_icc(icc_profile)
            .map_err(|e| LumenError::Decode(format!("lcms2: invalid ICC profile: {e}")))?;
        let dst = lcms2::Profile::new_srgb();
        let transform = lcms2::Transform::<u8, u8>::new(
            &src,
            lcms2::PixelFormat::BGRA_8,
            &dst,
            lcms2::PixelFormat::BGRA_8,
            lcms2::Intent::Perceptual,
        )
        .map_err(|e| LumenError::Decode(format!("lcms2: failed to build ICC transform: {e}")))?;
        transform.transform_in_place(bgra);
        return Ok(());
    }

    #[allow(unreachable_code)]
    Ok(())
}

/// Convenience helper: classifies the ICC profile and converts BGRA8 to sRGB if non-sRGB.
pub fn apply_icc_if_needed(
    icc_profile: Option<&[u8]>,
    bgra: &mut [u8],
    apply_icc: bool,
) -> ColorSpaceInfo {
    let Some(icc) = icc_profile.filter(|b| !b.is_empty()) else {
        return ColorSpaceInfo::SRgb;
    };
    let info = classify_icc_profile(icc);
    if apply_icc && !is_srgb_icc(&info) {
        let _ = convert_icc_to_srgb_bgra(icc, bgra);
    }
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cms_backend_reports_compiled_engine() {
        #[cfg(feature = "cms-moxcms")]
        assert_eq!(cms_backend_name(), "moxcms");
        #[cfg(all(not(feature = "cms-moxcms"), feature = "cms-qcms"))]
        assert_eq!(cms_backend_name(), "qcms");
        #[cfg(all(
            not(feature = "cms-moxcms"),
            not(feature = "cms-qcms"),
            feature = "cms-lcms2"
        ))]
        assert_eq!(cms_backend_name(), "lcms2");
        assert!(!cms_backend_name().is_empty());
    }

    #[test]
    fn empty_icc_is_noop() {
        let mut bgra = vec![10, 20, 30, 255];
        convert_icc_to_srgb_bgra(&[], &mut bgra).unwrap();
        assert_eq!(bgra, vec![10, 20, 30, 255]);
        assert_eq!(classify_icc_profile(&[]), ColorSpaceInfo::SRgb);
    }

    #[test]
    fn classify_icc_parses_ascii_desc_tag() {
        let mut icc = vec![0u8; 200];
        icc[128..132].copy_from_slice(&1u32.to_be_bytes());
        icc[132..136].copy_from_slice(b"desc");
        icc[136..140].copy_from_slice(&144u32.to_be_bytes());
        let label = b"Display P3\0";
        let tag_len = 12 + label.len();
        icc[140..144].copy_from_slice(&(tag_len as u32).to_be_bytes());
        icc[144..148].copy_from_slice(b"desc");
        icc[152..156].copy_from_slice(&(label.len() as u32).to_be_bytes());
        icc[156..156 + label.len()].copy_from_slice(label);

        assert_eq!(extract_icc_description(&icc).as_deref(), Some("Display P3"));
        assert_eq!(classify_icc_profile(&icc), ColorSpaceInfo::DisplayP3);
    }

    #[cfg(feature = "cms-moxcms")]
    #[test]
    fn display_p3_profile_converts_non_trivially_to_srgb() {
        let p3 = moxcms::ColorProfile::new_display_p3();
        let bytes = p3.encode().expect("encode Display P3 profile");
        assert_eq!(classify_icc_profile(&bytes), ColorSpaceInfo::DisplayP3);
        // Pure P3 red in BGRA8 is [0, 0, 255, 255]; after conversion to sRGB, G/B may shift slightly or saturate.
        let mut bgra = vec![20, 40, 220, 255];
        let orig = bgra.clone();
        convert_icc_to_srgb_bgra(&bytes, &mut bgra).unwrap();
        assert_ne!(bgra, orig);
        assert_eq!(bgra[3], 255);
    }

    #[cfg(feature = "cms-moxcms")]
    #[test]
    fn display_p3_profile_converts_multi_chunk_to_srgb() {
        let p3 = moxcms::ColorProfile::new_display_p3();
        let bytes = p3.encode().expect("encode Display P3 profile");
        // 96 KiB spans two 64 KiB chunks.
        let orig = [20u8, 40, 220, 255];
        let mut bgra = orig.repeat(24 * 1024);
        assert_eq!(bgra.len(), 96 * 1024);
        convert_icc_to_srgb_bgra(&bytes, &mut bgra).unwrap();
        let first = &bgra[0..4];
        let second_chunk_px = &bgra[64 * 1024..64 * 1024 + 4];
        let last = &bgra[bgra.len() - 4..];
        assert_ne!(first, &orig);
        assert_eq!(first, second_chunk_px);
        assert_eq!(first, last);
        assert_eq!(first[3], 255);
    }
}
