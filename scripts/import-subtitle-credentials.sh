#!/bin/sh
# Run locally as the account that uses MyVid. No source values are printed.
set -eu
cd "$(dirname "$0")/.."
umask 077
src=${MYVID_SUBTITLE_CREDENTIALS_PATH:-src/subtitles_credentials.rs}
case "$src" in /*) ;; *) src="$PWD/$src";; esac
[ -f "$src" ] || { echo 'Private subtitle credentials file not found' >&2; exit 1; }
mkdir -p .tmp
work=$(mktemp -d "$PWD/.tmp/subtitle-import.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
trap 'exit 1' HUP INT TERM
# Even compiler diagnostics stay private: syntax errors might quote a constant.
if ! MYVID_SUBTITLE_CREDENTIALS_PATH="$src" rustc --edition=2021 -O scripts/import-subtitle-credentials.rs -o "$work/importer" >"$work/compile.log" 2>&1; then
    echo 'Unable to compile private subtitle credentials helper; check the five declared constants locally.' >&2
    exit 1
fi
"$work/importer"
