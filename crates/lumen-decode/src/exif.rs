use std::io::Cursor;

use exif::{In, Reader, Tag};
use lumen_core::{ColorSpaceInfo, ExifMetadata, ExifOrientation};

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

/// Parses structured EXIF metadata from raw image bytes.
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

    meta
}
