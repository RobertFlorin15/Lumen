#!/usr/bin/env bash
set -euo pipefail

PREFIX="${HOME}/.local"

while [[ $# -gt 0 ]]; do
    case "$1" in
        --prefix)
            PREFIX="$2"
            shift 2
            ;;
        -h|--help)
            echo "Usage: $0 [--prefix <DIR>]"
            exit 0
            ;;
        *)
            echo "Unknown option: $1" >&2
            exit 2
            ;;
    esac
done

rm -f "${PREFIX}/bin/lumen"
rm -f "${PREFIX}/share/applications/io.github.lumen.Lumen.desktop"
rm -f "${PREFIX}/share/metainfo/io.github.lumen.Lumen.metainfo.xml"
rm -f "${PREFIX}/share/icons/hicolor/scalable/apps/io.github.lumen.Lumen.svg"
rm -f "${PREFIX}/share/icons/hicolor/symbolic/apps/io.github.lumen.Lumen-symbolic.svg"

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "${PREFIX}/share/applications" >/dev/null 2>&1 || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -f -t "${PREFIX}/share/icons/hicolor" >/dev/null 2>&1 || true
fi

echo "Removed Lumen from ${PREFIX}"
