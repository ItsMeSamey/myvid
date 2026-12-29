#!/bin/sh
# Exact binary UI acceptance; all rendering and audio isolated.
set -eu
cd "$(dirname "$0")/.."
binary=$(realpath "${1:-build/qa/myvid}")
mkdir -p .tmp
tmp=$(mktemp -d "$PWD/.tmp/ui-migration.XXXXXX")
echo "UI migration evidence: $tmp"
export LIBGL_ALWAYS_SOFTWARE=1 MYVID_HWDEC=software
export MYVID_WESTON_SHELL=desktop
if [ -f /usr/share/glvnd/egl_vendor.d/50_mesa.json ]; then
 export __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json
fi
ffmpeg -nostdin -hide_banner -loglevel error -f lavfi -i testsrc2=size=320x180:rate=24 \
 -f lavfi -i sine=frequency=440:sample_rate=48000 -t 24 -threads 1 -c:v libx264 \
 -preset ultrafast -c:a aac -movflags +faststart "$tmp/source.mp4"
run() {
 name=$1; shift
 if ! env "$@" timeout 25 tests/sandbox.sh wayland "$binary" --self-test "$tmp/source.mp4" >"$tmp/$name.log" 2>&1; then
   cat "$tmp/$name.log"; echo "FAIL $name" >&2; return 1
 fi
 grep -E 'PASS|SELFTEST 1' "$tmp/$name.log"
}
run windowed MYVID_CONTROL_TEST=1
run fullscreen MYVID_CONTROL_TEST=1 MYVID_CONTROL_TEST_FULLSCREEN=1
run tooltip MYVID_TOOLTIP_TEST=1
run layout MYVID_LAYOUT_TEST=1
# Both cases use an isolated KDE file and stale app mode. Only the
# standalone fallback may consume system KDE roles.
for theme in fallback native; do
 if ! timeout 25 tests/sandbox.sh wayland /bin/sh -c '
  set -eu
  mkdir -p "$XDG_CONFIG_HOME/myvid"
  printf "[General]\ntheme=light\n" >"$XDG_CONFIG_HOME/myvid/myvid.conf"
  printf "[Colors:Window]\nBackgroundNormal=30,45,85\nForegroundNormal=245,245,245\n[Colors:View]\nBackgroundNormal=22,32,50\nForegroundNormal=245,245,245\n[Colors:Button]\nBackgroundNormal=42,56,84\nForegroundNormal=245,245,245\n[Colors:Selection]\nBackgroundNormal=78,112,148\nForegroundNormal=255,255,255\n" >"$XDG_CONFIG_HOME/kdeglobals"
  # Installed native themes are optional for normal playback. On Breeze
  # desktops additionally prove the explicit configured icon preference.
  if [ -f /usr/share/icons/breeze-dark/index.theme ] && [ -f /usr/share/icons/breeze/index.theme ]; then
   printf "[Icons]\nTheme=breeze-dark\n" >>"$XDG_CONFIG_HOME/kdeglobals"
   export MYVID_TEST_SYSTEM_ICONS=1
  fi
  export XDG_CURRENT_DESKTOP=mywm MYVID_SYSTEM_THEME_TEST="$1"
  if [ "$1" = native ]; then export QT_QPA_PLATFORMTHEME=gtk3; else unset QT_QPA_PLATFORMTHEME; fi
  exec "$2" --self-test "$3"
 ' sh "$theme" "$binary" "$tmp/source.mp4" >"$tmp/theme-$theme.log" 2>&1; then
  cat "$tmp/theme-$theme.log"; exit 1
 fi
 grep "SYSTEM_THEME PASS" "$tmp/theme-$theme.log"
done
run extreme MYVID_EXTREME_LAYOUT_TEST=1
cp "$tmp/source.mp4" "$tmp/second.mp4"
MYVID_TEST_BIN="$binary" timeout 35 tests/ui_prefs.sh "$tmp/source.mp4" "$tmp/second.mp4" >"$tmp/prefs.log" 2>&1 || { cat "$tmp/prefs.log"; exit 1; }
cat "$tmp/prefs.log"
run idle MYVID_IDLE_WAKE_TEST=1
python3 tests/queue_ui.py --binary "$binary" >"$tmp/queue.log" 2>&1 || { cat "$tmp/queue.log"; exit 1; }
cat "$tmp/queue.log"
python3 tests/recovery_ui.py --binary "$binary" >"$tmp/recovery.log" 2>&1 || { cat "$tmp/recovery.log"; exit 1; }
cat "$tmp/recovery.log"
echo "UI migration suite PASS"
