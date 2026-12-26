use lumen_core::LumenError;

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

/// Converts a packed BGRA8 buffer in-place from an embedded ICC profile to sRGB.
///
/// Phase 1 establishes the SIMD-ready CMS boundary; Phase 2 extracts ICC chunks from
/// JPEG/PNG/WebP/JXL/AVIF containers and calls this helper on the decode worker thread.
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

        swap_rb_in_place(bgra);
        let src_copy = bgra.to_vec();
        let res = transform
            .transform(&src_copy, bgra)
            .map_err(|e| LumenError::Decode(format!("ICC transform failed: {e}")));
        swap_rb_in_place(bgra);
        return res;
    }

    #[cfg(all(not(feature = "cms-moxcms"), feature = "cms-qcms"))]
    {
        let _ = (icc_profile, bgra);
        return Ok(());
    }

    #[cfg(all(
        not(feature = "cms-moxcms"),
        not(feature = "cms-qcms"),
        feature = "cms-lcms2"
    ))]
    {
        let _ = (icc_profile, bgra);
        return Ok(());
    }

    #[allow(unreachable_code)]
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cms_backend_reports_compiled_engine() {
        #[cfg(feature = "cms-moxcms")]
        assert_eq!(cms_backend_name(), "moxcms");
        assert!(!cms_backend_name().is_empty());
    }

    #[test]
    fn empty_icc_is_noop() {
        let mut bgra = vec![10, 20, 30, 255];
        convert_icc_to_srgb_bgra(&[], &mut bgra).unwrap();
        assert_eq!(bgra, vec![10, 20, 30, 255]);
    }
}
