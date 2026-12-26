#!/usr/bin/env bash
set -euo pipefail

PREFIX="${HOME}/.local"
DO_BUILD=0
SET_DEFAULT=0

while [[ $# -gt 0 ]]; do
    case "$1" in
        --prefix)
            PREFIX="$2"
            shift 2
            ;;
        --build)
            DO_BUILD=1
            shift
            ;;
        --set-default)
            SET_DEFAULT=1
            shift
            ;;
        -h|--help)
            cat <<EOF
Usage: $0 [OPTIONS]

Options:
  --prefix <DIR>   Install prefix (default: \$HOME/.local)
  --build          Run 'cargo build --release' before installing
  --set-default    Register Lumen as default viewer via xdg-mime
EOF
            exit 0
            ;;
        *)
            echo "Unknown option: $1" >&2
            exit 2
            ;;
    esac
done

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN_SRC="${REPO_ROOT}/target/release/lumen"

if [[ "$DO_BUILD" -eq 1 || ! -x "$BIN_SRC" ]]; then
    echo "Building Lumen (release)..."
    cargo build --release --manifest-path "${REPO_ROOT}/Cargo.toml"
fi

BIN_DIR="${PREFIX}/bin"
APPS_DIR="${PREFIX}/share/applications"
META_DIR="${PREFIX}/share/metainfo"
ICON_SCALABLE_DIR="${PREFIX}/share/icons/hicolor/scalable/apps"
ICON_SYMBOLIC_DIR="${PREFIX}/share/icons/hicolor/symbolic/apps"

install -d "$BIN_DIR" "$APPS_DIR" "$META_DIR" "$ICON_SCALABLE_DIR" "$ICON_SYMBOLIC_DIR"

install -m 0755 "$BIN_SRC" "${BIN_DIR}/lumen"
EXEC_PATH="${BIN_DIR}/lumen"
if [[ "$EXEC_PATH" == *" "* ]]; then
    EXEC_LINE="Exec=\"${EXEC_PATH}\" %F"
else
    EXEC_LINE="Exec=${EXEC_PATH} %F"
fi
sed "s|^Exec=lumen .*|${EXEC_LINE}|" "${REPO_ROOT}/assets/io.github.lumen.Lumen.desktop" > "${APPS_DIR}/io.github.lumen.Lumen.desktop"
chmod 0644 "${APPS_DIR}/io.github.lumen.Lumen.desktop"
install -m 0644 "${REPO_ROOT}/assets/io.github.lumen.Lumen.metainfo.xml" "${META_DIR}/io.github.lumen.Lumen.metainfo.xml"
install -m 0644 "${REPO_ROOT}/assets/icons/io.github.lumen.Lumen.svg" "${ICON_SCALABLE_DIR}/io.github.lumen.Lumen.svg"
install -m 0644 "${REPO_ROOT}/assets/icons/io.github.lumen.Lumen-symbolic.svg" "${ICON_SYMBOLIC_DIR}/io.github.lumen.Lumen-symbolic.svg"

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$APPS_DIR" >/dev/null 2>&1 || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -f -t "${PREFIX}/share/icons/hicolor" >/dev/null 2>&1 || true
fi

if [[ "$SET_DEFAULT" -eq 1 ]]; then
    MIME_LINE="$(grep '^MimeType=' "${REPO_ROOT}/assets/io.github.lumen.Lumen.desktop" | sed 's/^MimeType=//')"
    IFS=';' read -ra MIMES <<< "$MIME_LINE"
    if command -v xdg-mime >/dev/null 2>&1; then
        for mime in "${MIMES[@]}"; do
            [[ -n "$mime" ]] && xdg-mime default io.github.lumen.Lumen.desktop "$mime"
        done
        echo "Registered io.github.lumen.Lumen.desktop as default for ${#MIMES[@]} image MIME types."
    else
        echo "Warning: xdg-mime not found; skipping default MIME registration." >&2
    fi

    if command -v flatpak >/dev/null 2>&1; then
        FLATPAK_APPS="$(
            {
                flatpak permission-list 2>/dev/null \
                    | awk -F'\t' '$1 == "desktop-used-apps" && $2 ~ /^image\// && $3 != "" { print $3 }'
                flatpak list --app --columns=application 2>/dev/null \
                    | grep -iE 'browser|firefox|chrome|chromium|brave|vivaldi|librewolf|epiphany|zen|opera|edge' || true
            } | sort -u
        )"
        if [[ -n "$FLATPAK_APPS" ]]; then
            UPDATED_APPS=()
            while IFS= read -r app_id; do
                [[ -z "$app_id" ]] && continue
                for mime in "${MIMES[@]}"; do
                    [[ -n "$mime" ]] && flatpak permission-set desktop-used-apps "$mime" "$app_id" io.github.lumen.Lumen 3 3 || true
                done
                UPDATED_APPS+=("$app_id")
            done <<< "$FLATPAK_APPS"
            if [[ "${#UPDATED_APPS[@]}" -gt 0 ]]; then
                echo "Updated Flatpak desktop-used-apps portal defaults for: ${UPDATED_APPS[*]}"
            fi
        fi
    fi
fi

echo "Installed Lumen to ${PREFIX}"
