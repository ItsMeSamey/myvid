#!/bin/sh
# Synthetic only: never touches the user's credential source/config.
set -eu
cd "$(dirname "$0")/.."
umask 077
mkdir -p .tmp
work=$(mktemp -d "$PWD/.tmp/subtitle-fixture.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
trap 'exit 1' HUP INT TERM
cat >"$work/fixture.rs" <<'FIXTURE'
pub const API_KEY: &str = "fixture-application";
pub const USER_AGENT: &str = "Fixture v42";
pub const ACCEPT: &str = "application/json";
pub const CONTENT_TYPE: &str = "application/json";
pub const AUTHORIZATION_PREFIX: &str = "Bearer ";
pub const UNRELATED_PRIVATE_CONSTANT: &str = "never-import-this";
FIXTURE
export XDG_CONFIG_HOME="$work/config"
export MYVID_SUBTITLE_CREDENTIALS_PATH="$work/fixture.rs"
scripts/import-subtitle-credentials.sh
file="$XDG_CONFIG_HOME/myvid/subtitles.credentials"
test "$(stat -c %a "$file")" = 600
test "$(wc -l < "$file")" = 6
grep -qx 'fixture-application' "$file"
grep -qx 'Fixture v42' "$file"
grep -qx 'Bearer ' "$file"
! grep -q 'never-import-this' "$file"
# Verify replacement with a new private file still does not leave temp artifacts.
scripts/import-subtitle-credentials.sh
test "$(find "$XDG_CONFIG_HOME/myvid" -maxdepth 1 -type f | wc -l)" = 1
