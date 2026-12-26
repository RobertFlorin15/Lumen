#!/usr/bin/env bash
set -euo pipefail

RUNS=5
RAW_DIR=""

while [[ $# -gt 0 ]]; do
    case "$1" in
        --quick)
            RUNS=3
            shift
            ;;
        --raw-dir)
            RAW_DIR="$2"
            shift 2
            ;;
        -h|--help)
            echo "Usage: $0 [--quick] [--raw-dir <DIR>]"
            exit 0
            ;;
        *)
            echo "Unknown option: $1" >&2
            exit 2
            ;;
    esac
done

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
FIXTURES="${REPO_ROOT}/target/bench-fixtures"
SCRUB_DIR="${FIXTURES}/scrub"
LUMEN="${REPO_ROOT}/target/release/lumen"
mkdir -p "$FIXTURES" "$SCRUB_DIR"

if [[ ! -x "$LUMEN" ]]; then
    echo "Building release binary..."
    cargo build --release --manifest-path "${REPO_ROOT}/Cargo.toml"
fi

echo "Generating deterministic fixtures in ${FIXTURES}..."
python3 - "$FIXTURES" "$SCRUB_DIR" <<'PY'
import os, sys
from PIL import Image, ImageDraw

fix_dir, scrub_dir = sys.argv[1], sys.argv[2]

def make_photo(path, w, h, seed, fmt, **kwargs):
    if os.path.exists(path):
        return
    # Fast high-entropy gradient + geometric shapes
    img = Image.new("RGB", (w, h), ((seed * 37) % 256, (seed * 73) % 256, (seed * 19) % 256))
    draw = ImageDraw.Draw(img)
    for i in range(0, w, max(64, w // 24)):
        col = ((i * 11 + seed * 29) % 256, (i * 5 + seed * 43) % 256, (i * 17 + seed * 13) % 256)
        draw.rectangle([i, 0, i + max(32, w // 48), h], fill=col)
    for j in range(0, h, max(64, h // 18)):
        col = ((j * 7 + seed * 53) % 256, (j * 13 + seed * 17) % 256, (j * 3 + seed * 61) % 256)
        draw.ellipse([w // 6, j, w * 5 // 6, j + h // 6], outline=col, width=8)
    img.save(path, format=fmt, **kwargs)

make_photo(os.path.join(fix_dir, "bench_12mp.jpg"), 4000, 3000, 1, "JPEG", quality=92)
make_photo(os.path.join(fix_dir, "bench_24mp.jpg"), 6000, 4000, 2, "JPEG", quality=92)
make_photo(os.path.join(fix_dir, "bench_12mp.png"), 4000, 3000, 3, "PNG", compress_level=3)
make_photo(os.path.join(fix_dir, "bench_12mp.webp"), 4000, 3000, 4, "WEBP", quality=90)
for idx in range(10):
    make_photo(os.path.join(scrub_dir, f"frame_{idx:02d}.jpg"), 4000, 3000, 10 + idx, "JPEG", quality=90)
PY

echo ""
echo "# Lumen vs GNOME Loupe Benchmark"
echo ""
echo "- Date: $(date -Iseconds)"
echo "- Host CPU: $(nproc) cores"
echo "- Lumen binary: \`${LUMEN}\`"
echo ""

echo "## Decode + Tier-1 Viewport Throughput (Headless, 5 runs median)"
echo ""
echo "| Fixture | Resolution | Min (ms) | Median (ms) | VmRSS (MiB) | PSS (MiB) |"
echo "| :--- | :--- | ---: | ---: | ---: | ---: |"
for f in bench_12mp.jpg bench_24mp.jpg bench_12mp.png bench_12mp.webp; do
    OUT="$("$LUMEN" --bench-decode "${FIXTURES}/${f}")"
    dims="$(echo "$OUT" | sed -n 's/.*dims=\([^ ]*\).*/\1/p')"
    dmin="$(echo "$OUT" | sed -n 's/.*decode_min_ms=\([^ ]*\).*/\1/p')"
    dmed="$(echo "$OUT" | sed -n 's/.*decode_median_ms=\([^ ]*\).*/\1/p')"
    rss="$(echo "$OUT" | sed -n 's/.*rss_mib=\([^ ]*\).*/\1/p')"
    pss="$(echo "$OUT" | sed -n 's/.*pss_mib=\([^ ]*\).*/\1/p')"
    echo "| \`${f}\` | ${dims} | ${dmin} | ${dmed} | ${rss} | ${pss} |"
done

if [[ -n "$RAW_DIR" && -d "$RAW_DIR" ]]; then
    for raw in "$RAW_DIR"/*; do
        [[ -f "$raw" ]] || continue
        OUT="$("$LUMEN" --bench-decode "$raw" 2>/dev/null || true)"
        [[ -n "$OUT" ]] || continue
        dims="$(echo "$OUT" | sed -n 's/.*dims=\([^ ]*\).*/\1/p')"
        dmin="$(echo "$OUT" | sed -n 's/.*decode_min_ms=\([^ ]*\).*/\1/p')"
        dmed="$(echo "$OUT" | sed -n 's/.*decode_median_ms=\([^ ]*\).*/\1/p')"
        rss="$(echo "$OUT" | sed -n 's/.*rss_mib=\([^ ]*\).*/\1/p')"
        pss="$(echo "$OUT" | sed -n 's/.*pss_mib=\([^ ]*\).*/\1/p')"
        echo "| \`$(basename "$raw")\` | ${dims} | ${dmin} | ${dmed} | ${rss} | ${pss} |"
    done
fi

echo ""
echo "## Arrow-Key Scrubbing & LRU Prefetch Cache"
echo ""
SCRUB_OUT="$("$LUMEN" --bench-scrub "$SCRUB_DIR")"
echo "\`${SCRUB_OUT}\`"

echo ""
echo "## Cold Startup & Memory Footprint (Lumen vs /usr/bin/loupe)"
echo ""
if [[ -n "${WAYLAND_DISPLAY:-}" || -n "${DISPLAY:-}" ]]; then
    lumen_times=()
    for _ in $(seq 1 "$RUNS"); do
        line="$("$LUMEN" --bench-exit-after-first-frame "${FIXTURES}/bench_12mp.jpg" 2>/dev/null || true)"
        ms="$(echo "$line" | sed -n 's/.*startup_ms=\([^ ]*\).*/\1/p')"
        rss="$(echo "$line" | sed -n 's/.*rss_mib=\([^ ]*\).*/\1/p')"
        pss="$(echo "$line" | sed -n 's/.*pss_mib=\([^ ]*\).*/\1/p')"
        [[ -n "$ms" ]] && lumen_times+=("$ms")
    done
    if [[ ${#lumen_times[@]} -gt 0 ]]; then
        med_lumen="$(printf '%s\n' "${lumen_times[@]}" | sort -n | awk '{a[NR]=$1} END{print a[int((NR+1)/2)]}')"
        echo "| Viewer | Cold Startup Median (ms) | VmRSS (MiB) | PSS (MiB) |"
        echo "| :--- | ---: | ---: | ---: |"
        echo "| **Lumen** (cold first frame, 12 MP) | ${med_lumen} | ${rss:-n/a} | ${pss:-n/a} |"
    fi
    "$LUMEN" "${FIXTURES}/bench_24mp.jpg" >/dev/null 2>&1 &
    MPID=$!
    sleep 1.2
    if [[ -r "/proc/${MPID}/smaps_rollup" ]]; then
        mrss="$(awk '/^Rss:/{printf "%.1f", $2/1024}' "/proc/${MPID}/smaps_rollup")"
        mpss="$(awk '/^Pss:/{printf "%.1f", $2/1024}' "/proc/${MPID}/smaps_rollup")"
        echo "| **Lumen** (24 MP steady-state) | n/a (steady-state) | ${mrss} | ${mpss} |"
    fi
    kill "$MPID" >/dev/null 2>&1 || true
    wait "$MPID" >/dev/null 2>&1 || true
    if [[ -x /usr/bin/loupe ]]; then
        /usr/bin/loupe "${FIXTURES}/bench_24mp.jpg" >/dev/null 2>&1 &
        LPID=$!
        sleep 1.2
        if [[ -r "/proc/${LPID}/smaps_rollup" ]]; then
            lrss="$(awk '/^Rss:/{printf "%.1f", $2/1024}' "/proc/${LPID}/smaps_rollup")"
            lpss="$(awk '/^Pss:/{printf "%.1f", $2/1024}' "/proc/${LPID}/smaps_rollup")"
            echo "| **GNOME Loupe** (24 MP steady-state) | n/a (no exit flag) | ${lrss} | ${lpss} |"
        fi
        kill "$LPID" >/dev/null 2>&1 || true
        wait "$LPID" >/dev/null 2>&1 || true
    fi
else
    echo "_Headless environment detected (neither \`WAYLAND_DISPLAY\` nor \`DISPLAY\` set); skipping live window startup comparison._"
fi
