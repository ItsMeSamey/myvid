#!/bin/sh
set -eu
cd "$(dirname "$0")"
./build.sh
install -d "$HOME/.local/bin"
install -m 755 -s build/myvid "$HOME/.local/bin/myvid"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
install -Dm644 packaging/myvid.svg "$data/icons/hicolor/scalable/apps/myvid.svg"
install -Dm644 packaging/myvid.desktop "$data/applications/myvid.desktop"
# Absolute executable path works even when the desktop session has a minimal PATH.
sed -i "s|^Exec=myvid %U$|Exec=\"$HOME/.local/bin/myvid\" %U|" "$data/applications/myvid.desktop"
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$data/applications"
fi
install -Dm644 stream.ts "$data/myvid/stream.ts"
install -Dm644 progressive.ts "$data/myvid/progressive.ts"
install -Dm644 transport/restream.ts "$data/myvid/transport/restream.ts"
install -Dm644 transport/zipstream.ts "$data/myvid/transport/zipstream.ts"
