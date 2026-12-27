#!/bin/sh
set -eu
cd "$(dirname "$0")"
./build.sh
# Reuse the same verified, authoritative UI root as the build and package.
ui_root=$(python3 -I -B scripts/stage_ui.py --cache "${SMALLTHINGZ_UI_CACHE:-build/smallthingz}")
install -d "$HOME/.local/bin"
install -m 755 -s build/myvid "$HOME/.local/bin/myvid"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
install -Dm644 "$ui_root/qt/applications/myvid/resources/myvid.svg" "$data/icons/hicolor/scalable/apps/myvid.svg"
install -Dm644 packaging/myvid.desktop "$data/applications/myvid.desktop"
# Absolute executable path works even when the desktop session has a minimal PATH.
sed -i "s|^Exec=myvid %U$|Exec=\"$HOME/.local/bin/myvid\" %U|" "$data/applications/myvid.desktop"
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$data/applications"
fi
