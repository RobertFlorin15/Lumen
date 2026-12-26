use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use criterion::{Criterion, criterion_group, criterion_main};
use image::{ImageFormat, Rgb, RgbImage};
use lumen_core::{
    DecodeRequest, GenerationTracker, ImageDecoder, ImageKey, TileCoord, TransformState,
};
use lumen_decode::LumenDecoder;

fn fixture_dir() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/bench-fixtures");
    let _ = fs::create_dir_all(&dir);
    dir
}

fn generate_textured_rgb(w: u32, h: u32) -> RgbImage {
    RgbImage::from_fn(w, h, |x, y| {
        let r = ((x.wrapping_mul(13) ^ y.wrapping_mul(7)) & 0xFF) as u8;
        let g = ((x.wrapping_add(y.wrapping_mul(3))) & 0xFF) as u8;
        let b = ((x.wrapping_mul(5).wrapping_add(y.wrapping_mul(17))) & 0xFF) as u8;
        Rgb([r, g, b])
    })
}

fn ensure_fixture(dir: &Path, name: &str, w: u32, h: u32, fmt: ImageFormat) -> PathBuf {
    let path = dir.join(name);
    if !path.exists() {
        let img = generate_textured_rgb(w, h);
        img.save_with_format(&path, fmt)
            .expect("write bench fixture");
    }
    path
}

#[cfg(feature = "svg")]
fn ensure_svg_fixture(dir: &Path) -> PathBuf {
    let path = dir.join("bench_vector.svg");
    if !path.exists() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1000 1000" width="1000" height="1000">
            <rect width="1000" height="1000" fill="#161920"/>
            <circle cx="500" cy="500" r="380" fill="#2563eb"/>
            <polygon points="500,120 820,680 180,680" fill="#f59e0b"/>
            <circle cx="500" cy="500" r="140" fill="#f8fafc"/>
        </svg>"##;
        fs::write(&path, svg).expect("write SVG bench fixture");
    }
    path
}

fn bench_decoders(c: &mut Criterion) {
    let dir = fixture_dir();
    let jpg12 = ensure_fixture(&dir, "bench_12mp.jpg", 4000, 3000, ImageFormat::Jpeg);
    let jpg24 = ensure_fixture(&dir, "bench_24mp.jpg", 6000, 4000, ImageFormat::Jpeg);
    let png12 = ensure_fixture(&dir, "bench_12mp.png", 4000, 3000, ImageFormat::Png);
    let webp12 = ensure_fixture(&dir, "bench_12mp.webp", 4000, 3000, ImageFormat::WebP);

    let decoder = LumenDecoder::new();
    let cancel = GenerationTracker::never_cancelled();

    let mut group = c.benchmark_group("decode_tier1");
    group.sample_size(10);

    for (label, path) in [
        ("12mp_jpeg", &jpg12),
        ("24mp_jpeg", &jpg24),
        ("12mp_png", &png12),
        ("12mp_webp", &webp12),
    ] {
        let req = DecodeRequest::fast_viewport(ImageKey::from_path_only(path.clone()), (1280, 800));
        group.bench_function(label, |b| {
            b.iter(|| {
                let asset = decoder.decode(&req, &cancel).unwrap();
                std::hint::black_box(asset.initial_frame.as_ref().unwrap().byte_len());
            });
        });
    }
    group.finish();

    let req24 = DecodeRequest::fast_viewport(ImageKey::from_path_only(jpg24), (1280, 800));
    let asset24 = Arc::new(decoder.decode(&req24, &cancel).unwrap());
    let mut rot90 = TransformState::default();
    rot90.rotate_cw();

    c.bench_function("tier2_tile_512_rot90", |b| {
        b.iter(|| {
            let tile = asset24
                .source
                .render_tile_transformed(
                    TileCoord {
                        col: 2,
                        row: 2,
                        zoom_bucket_hundredths: 100,
                    },
                    rot90,
                )
                .unwrap();
            std::hint::black_box(tile.byte_len());
        });
    });

    c.bench_function("histogram_24mp", |b| {
        b.iter(|| {
            let hist = decoder.compute_histogram(asset24.source.as_ref());
            std::hint::black_box(hist.max_count);
        });
    });

    #[cfg(feature = "svg")]
    {
        let svg_path = ensure_svg_fixture(&dir);
        let svg_req =
            DecodeRequest::fast_viewport(ImageKey::from_path_only(svg_path), (1280, 800));
        let svg_asset = decoder.decode(&svg_req, &cancel).unwrap();
        c.bench_function("svg_vector_tile_4x", |b| {
            b.iter(|| {
                let tile = svg_asset
                    .source
                    .render_tile_transformed(
                        TileCoord {
                            col: 1,
                            row: 1,
                            zoom_bucket_hundredths: 400,
                        },
                        TransformState::default(),
                    )
                    .unwrap();
                std::hint::black_box(tile.byte_len());
            });
        });
    }
}

criterion_group!(benches, bench_decoders);
criterion_main!(benches);
