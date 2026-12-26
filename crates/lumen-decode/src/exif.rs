use std::io::Cursor;

use exif::{In, Reader, Tag, Value};
use lumen_core::{ColorSpaceInfo, ExifMetadata, ExifOrientation, LumenError};

/// Reads EXIF orientation tag quickly from raw image bytes (defaults to `Normal`).
pub fn read_orientation(bytes: &[u8]) -> ExifOrientation {
    let mut cursor = Cursor::new(bytes);
    let Ok(exif) = Reader::new().read_from_container(&mut cursor) else {
        return ExifOrientation::Normal;
    };
    exif.get_field(Tag::Orientation, In::PRIMARY)
        .and_then(|field| field.value.get_uint(0))
        .map(|v| ExifOrientation::from_u16(v as u16))
        .unwrap_or(ExifOrientation::Normal)
}

fn dms_to_decimal(field: &exif::Field, ref_str: Option<&str>) -> Option<f64> {
    let Value::Rational(ref vals) = field.value else {
        return None;
    };
    if vals.len() < 3 {
        return None;
    }
    let deg = vals[0].to_f64();
    let min = vals[1].to_f64();
    let sec = vals[2].to_f64();
    if !(deg.is_finite() && min.is_finite() && sec.is_finite()) {
        return None;
    }
    let mut dec = deg + min / 60.0 + sec / 3600.0;
    if let Some(r) = ref_str {
        let up = r.trim().to_ascii_uppercase();
        if up.starts_with('S') || up.starts_with('W') {
            dec = -dec;
        }
    }
    dec.is_finite().then_some(dec)
}

fn truncate_tag_value(raw: String) -> String {
    if raw.chars().count() > 80 {
        let mut s: String = raw.chars().take(79).collect();
        s.push('…');
        s
    } else {
        raw
    }
}

/// Parses structured EXIF metadata (including GPS coordinates and raw tag list) from raw bytes.
pub fn parse_exif(bytes: &[u8], dims: (u32, u32), file_size_bytes: u64) -> ExifMetadata {
    let mut meta = ExifMetadata {
        width: dims.0,
        height: dims.1,
        file_size_bytes,
        color_space: ColorSpaceInfo::SRgb,
        ..Default::default()
    };

    let mut cursor = Cursor::new(bytes);
    let Ok(exif) = Reader::new().read_from_container(&mut cursor) else {
        return meta;
    };

    let field_str = |tag: Tag| -> Option<String> {
        exif.get_field(tag, In::PRIMARY).map(|f| {
            f.display_value()
                .with_unit(&exif)
                .to_string()
                .trim_matches('"')
                .trim()
                .to_string()
        })
    };

    meta.orientation = exif
        .get_field(Tag::Orientation, In::PRIMARY)
        .and_then(|f| f.value.get_uint(0))
        .map(|v| ExifOrientation::from_u16(v as u16))
        .unwrap_or(ExifOrientation::Normal);

    meta.camera_make = field_str(Tag::Make);
    meta.camera_model = field_str(Tag::Model);
    meta.lens_model = field_str(Tag::LensModel);
    meta.focal_length = field_str(Tag::FocalLength);
    meta.aperture = field_str(Tag::FNumber);
    meta.shutter_speed = field_str(Tag::ExposureTime);
    meta.iso = field_str(Tag::PhotographicSensitivity);
    meta.date_taken = field_str(Tag::DateTimeOriginal).or_else(|| field_str(Tag::DateTime));
    meta.exposure_bias = field_str(Tag::ExposureBiasValue);
    meta.metering_mode = field_str(Tag::MeteringMode);
    meta.flash = field_str(Tag::Flash);
    meta.white_balance = field_str(Tag::WhiteBalance);
    meta.software = field_str(Tag::Software);
    meta.copyright = field_str(Tag::Copyright);

    if let (Some(lat_f), Some(lon_f)) = (
        exif.get_field(Tag::GPSLatitude, In::PRIMARY),
        exif.get_field(Tag::GPSLongitude, In::PRIMARY),
    ) {
        let lat_ref = field_str(Tag::GPSLatitudeRef);
        let lon_ref = field_str(Tag::GPSLongitudeRef);
        if let (Some(lat), Some(lon)) = (
            dms_to_decimal(lat_f, lat_ref.as_deref()),
            dms_to_decimal(lon_f, lon_ref.as_deref()),
        ) && (-90.0..=90.0).contains(&lat)
            && (-180.0..=180.0).contains(&lon)
        {
            meta.gps_lat_lon = Some((lat, lon));
        }
    }

    let mut all_tags: Vec<(String, String)> = Vec::new();
    for field in exif.fields() {
        if field.ifd_num != In::PRIMARY {
            continue;
        }
        if matches!(
            field.value,
            Value::Undefined(_, _) | Value::Byte(_) | Value::SByte(_)
        ) {
            continue;
        }
        let name = format!("{}", field.tag);
        let val = field
            .display_value()
            .with_unit(&exif)
            .to_string()
            .trim_matches('"')
            .trim()
            .to_string();
        if !val.is_empty() {
            all_tags.push((name, truncate_tag_value(val)));
        }
    }
    all_tags.sort_by(|a, b| a.0.cmp(&b.0));
    all_tags.dedup();
    meta.all_tags = all_tags;

    meta
}

/// Losslessly patches the EXIF Orientation tag (`0x0112`) inside a JPEG without re-encoding DCT data.
/// If no `APP1` Exif segment with tag `0x0112` exists, inserts a minimal valid `APP1` Exif segment.
pub fn patch_jpeg_exif_orientation(
    jpeg_bytes: &[u8],
    new_orientation: ExifOrientation,
) -> Result<Vec<u8>, LumenError> {
    if jpeg_bytes.len() < 4 || jpeg_bytes[0] != 0xFF || jpeg_bytes[1] != 0xD8 {
        return Err(LumenError::Export("not a valid JPEG file".into()));
    }

    let orient_val = new_orientation as u16;
    let mut pos = 2usize;
    let mut insert_at = 2usize;

    while pos + 4 <= jpeg_bytes.len() && jpeg_bytes[pos] == 0xFF {
        let marker = jpeg_bytes[pos + 1];
        if marker == 0xDA || marker == 0xD9 {
            // Reached Start of Scan or End of Image.
            break;
        }
        if marker == 0x00 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            pos += 2;
            continue;
        }
        let seg_len = u16::from_be_bytes([jpeg_bytes[pos + 2], jpeg_bytes[pos + 3]]) as usize;
        if seg_len < 2 || pos + 2 + seg_len > jpeg_bytes.len() {
            break;
        }
        let payload_start = pos + 4;
        let payload_end = pos + 2 + seg_len;
        let payload = &jpeg_bytes[payload_start..payload_end];

        if marker == 0xE0 {
            insert_at = payload_end;
        } else if marker == 0xE1 && payload.starts_with(b"Exif\0\0") {
            let tiff_start = payload_start + 6;
            if let Some(patch_offset) = find_ifd0_orientation_offset(&jpeg_bytes[tiff_start..payload_end]) {
                let (abs_off, is_le) = (tiff_start + patch_offset.0, patch_offset.1);
                let mut out = jpeg_bytes.to_vec();
                let bytes2 = if is_le {
                    orient_val.to_le_bytes()
                } else {
                    orient_val.to_be_bytes()
                };
                out[abs_off] = bytes2[0];
                out[abs_off + 1] = bytes2[1];
                return Ok(out);
            }
        }
        pos = payload_end;
    }

    // No existing Orientation tag found: insert a minimal APP1 Exif segment right after SOI/APP0.
    let seg = build_minimal_exif_orientation_app1(orient_val);
    let mut out = Vec::with_capacity(jpeg_bytes.len() + seg.len());
    out.extend_from_slice(&jpeg_bytes[..insert_at]);
    out.extend_from_slice(&seg);
    out.extend_from_slice(&jpeg_bytes[insert_at..]);
    Ok(out)
}

/// Returns `(offset_from_tiff_start, is_little_endian)` for the 2-byte SHORT value of IFD0 tag `0x0112`.
fn find_ifd0_orientation_offset(tiff: &[u8]) -> Option<(usize, bool)> {
    if tiff.len() < 8 {
        return None;
    }
    let is_le = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let read_u16 = |off: usize| -> Option<u16> {
        let b = tiff.get(off..off + 2)?;
        Some(if is_le {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        })
    };
    let read_u32 = |off: usize| -> Option<u32> {
        let b = tiff.get(off..off + 4)?;
        Some(if is_le {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        })
    };

    if read_u16(2)? != 42 {
        return None;
    }
    let ifd0_off = read_u32(4)? as usize;
    let count = read_u16(ifd0_off)? as usize;
    for i in 0..count {
        let entry = ifd0_off.checked_add(2)?.checked_add(i.checked_mul(12)?)?;
        let tag = read_u16(entry)?;
        let field_type = read_u16(entry + 2)?;
        let num = read_u32(entry + 4)?;
        if tag == 0x0112 && field_type == 3 && num == 1 {
            return Some((entry + 8, is_le));
        }
    }
    None
}

fn build_minimal_exif_orientation_app1(orient_val: u16) -> Vec<u8> {
    // APP1 marker (2) + length (2) + "Exif\0\0" (6) + TIFF header (8) + IFD0 count (2) + entry (12) + next IFD (4) = 36 bytes
    let mut seg = Vec::with_capacity(36);
    seg.extend_from_slice(&[0xFF, 0xE1]);
    seg.extend_from_slice(&34u16.to_be_bytes()); // length excludes marker
    seg.extend_from_slice(b"Exif\0\0");
    // Big-endian TIFF header
    seg.extend_from_slice(b"MM");
    seg.extend_from_slice(&42u16.to_be_bytes());
    seg.extend_from_slice(&8u32.to_be_bytes()); // IFD0 offset
    // IFD0: 1 entry (Orientation = 0x0112, SHORT = 3, count = 1, value)
    seg.extend_from_slice(&1u16.to_be_bytes());
    seg.extend_from_slice(&0x0112u16.to_be_bytes());
    seg.extend_from_slice(&3u16.to_be_bytes());
    seg.extend_from_slice(&1u32.to_be_bytes());
    seg.extend_from_slice(&orient_val.to_be_bytes());
    seg.extend_from_slice(&[0, 0]); // padding
    seg.extend_from_slice(&0u32.to_be_bytes()); // no IFD1
    seg
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ColorType, codecs::jpeg::JpegEncoder};

    #[test]
    fn lossless_jpeg_orientation_inserts_and_patches_in_place() {
        let mut jpeg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg, 85)
            .encode(&[128u8; 4 * 4 * 3], 4, 4, ColorType::Rgb8.into())
            .unwrap();
        assert_eq!(read_orientation(&jpeg), ExifOrientation::Normal);

        // Insert new APP1 Exif segment with Rotate90 (6)
        let rotated = patch_jpeg_exif_orientation(&jpeg, ExifOrientation::Rotate90).unwrap();
        assert_eq!(read_orientation(&rotated), ExifOrientation::Rotate90);

        // Patch existing APP1 Exif segment in-place to Rotate270 (8) (length unchanged!)
        let patched = patch_jpeg_exif_orientation(&rotated, ExifOrientation::Rotate270).unwrap();
        assert_eq!(patched.len(), rotated.len());
        assert_eq!(read_orientation(&patched), ExifOrientation::Rotate270);
    }

    #[test]
    fn gps_dms_conversion_applies_hemisphere_signs() {
        let field = exif::Field {
            tag: Tag::GPSLatitude,
            ifd_num: In::PRIMARY,
            value: Value::Rational(vec![
                exif::Rational { num: 44, denom: 1 },
                exif::Rational { num: 25, denom: 1 },
                exif::Rational { num: 36, denom: 1 },
            ]),
        };
        let north = dms_to_decimal(&field, Some("N")).unwrap();
        let south = dms_to_decimal(&field, Some("S")).unwrap();
        assert!((north - 44.426666).abs() < 0.001);
        assert!((south + 44.426666).abs() < 0.001);
    }
}
