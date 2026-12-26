#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERSION="$(grep -m1 '^version = ' "${REPO_ROOT}/Cargo.toml" | sed -E 's/version = "([^"]+)"/\1/')"
ARCH="$(dpkg --print-architecture 2>/dev/null || echo amd64)"
PKG_DIR="${REPO_ROOT}/target/deb/lumen_${VERSION}_${ARCH}"
OUT_DEB="${REPO_ROOT}/target/lumen_${VERSION}_${ARCH}.deb"
BIN_SRC="${REPO_ROOT}/target/release/lumen"

if [[ "${1:-}" == "--build" || ! -x "$BIN_SRC" ]]; then
    echo "Building Lumen ${VERSION} (release)..."
    cargo build --release --manifest-path "${REPO_ROOT}/Cargo.toml"
fi

rm -rf "$PKG_DIR" "$OUT_DEB"
install -d \
    "${PKG_DIR}/DEBIAN" \
    "${PKG_DIR}/usr/bin" \
    "${PKG_DIR}/usr/share/applications" \
    "${PKG_DIR}/usr/share/metainfo" \
    "${PKG_DIR}/usr/share/icons/hicolor/scalable/apps" \
    "${PKG_DIR}/usr/share/icons/hicolor/symbolic/apps" \
    "${PKG_DIR}/usr/share/doc/lumen"

install -m 0755 "$BIN_SRC" "${PKG_DIR}/usr/bin/lumen"
sed 's|^Exec=lumen .*|Exec=/usr/bin/lumen %F|' \
    "${REPO_ROOT}/assets/io.github.lumen.Lumen.desktop" \
    > "${PKG_DIR}/usr/share/applications/io.github.lumen.Lumen.desktop"
chmod 0644 "${PKG_DIR}/usr/share/applications/io.github.lumen.Lumen.desktop"
install -m 0644 "${REPO_ROOT}/assets/io.github.lumen.Lumen.metainfo.xml" \
    "${PKG_DIR}/usr/share/metainfo/io.github.lumen.Lumen.metainfo.xml"
install -m 0644 "${REPO_ROOT}/assets/icons/io.github.lumen.Lumen.svg" \
    "${PKG_DIR}/usr/share/icons/hicolor/scalable/apps/io.github.lumen.Lumen.svg"
install -m 0644 "${REPO_ROOT}/assets/icons/io.github.lumen.Lumen-symbolic.svg" \
    "${PKG_DIR}/usr/share/icons/hicolor/symbolic/apps/io.github.lumen.Lumen-symbolic.svg"
install -m 0644 "${REPO_ROOT}/LICENSE" "${PKG_DIR}/usr/share/doc/lumen/copyright"

INSTALLED_SIZE="$(du -sk "$PKG_DIR" | awk '{print $1}')"

cat > "${PKG_DIR}/DEBIAN/control" <<EOF
Package: lumen
Version: ${VERSION}
Section: graphics
Priority: optional
Architecture: ${ARCH}
Installed-Size: ${INSTALLED_SIZE}
Maintainer: Robert Florin <robert@users.noreply.github.com>
Homepage: https://github.com/RobertFlorin15/Lumen
Depends: libc6 (>= 2.35), libvulkan1 | mesa-vulkan-drivers
Recommends: libheif1, tesseract-ocr, tesseract-ocr-eng
Description: Ultra-fast GPU-accelerated Linux image viewer
 Lumen is a fast, native Linux image viewer written in Rust with GPUI 0.3
 for Ubuntu / GNOME (Wayland & X11). Features SIMD decoding, Tier-2 GPU
 tiling, Compare Mode, EXIF/GPS inspector, Screenshot Markup, photo culling,
 local QR detection, optional offline OCR, and single-instance IPC.
EOF

cat > "${PKG_DIR}/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database /usr/share/applications >/dev/null 2>&1 || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -f -t /usr/share/icons/hicolor >/dev/null 2>&1 || true
fi
EOF
chmod 0755 "${PKG_DIR}/DEBIAN/postinst"

cp "${PKG_DIR}/DEBIAN/postinst" "${PKG_DIR}/DEBIAN/postrm"
chmod 0755 "${PKG_DIR}/DEBIAN/postrm"

dpkg-deb --root-owner-group --build "$PKG_DIR" "$OUT_DEB"
echo "Built package: ${OUT_DEB}"
