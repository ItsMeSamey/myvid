#!/bin/sh
# Test-only isolation: no session bus, compositor, or audio routing inherited
# from the desktop. Fail without running the tested command if we cannot
# positively prove that the selected sink is private, muted and at most 5%.
set -eu
mode=${1:?expected offscreen or wayland}; shift
case "$mode" in offscreen|wayland) ;; *) exit 2 ;; esac
[ "$#" -gt 0 ] || exit 2
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
mkdir -p "$root/.tmp"
run=$(mktemp -d "$root/.tmp/isolated.XXXXXX")
jobs=""
cleanup() {
  for job in $jobs; do kill "$job" 2>/dev/null || :; done
  for job in $jobs; do wait "$job" 2>/dev/null || :; done
  if [ "${MYVID_TEST_KEEP:-0}" != 1 ]; then rm -rf -- "$run"; else echo "Test isolation artifacts: $run" >&2; fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
for command in dbus-daemon pipewire pipewire-pulse wireplumber pactl; do
  command -v "$command" >/dev/null || { echo "Missing test-only program: $command" >&2; exit 2; }
done
unset DISPLAY WAYLAND_DISPLAY PIPEWIRE_REMOTE PULSE_RUNTIME_PATH PULSE_COOKIE
export XDG_RUNTIME_DIR="$run/runtime" XDG_CONFIG_HOME="$run/config" XDG_CACHE_HOME="$run/cache"
export XDG_DATA_HOME="$run/data" XDG_STATE_HOME="$run/state" TMPDIR="$run"
export MYVID_TEST_NO_PREFS=1 MYVID_QUIET_TEST=1
export PIPEWIRE_RUNTIME_DIR="$XDG_RUNTIME_DIR"
export PULSE_SERVER="unix:$XDG_RUNTIME_DIR/pulse/native" PULSE_SINK=myvid_null
export PULSE_CLIENTCONFIG="$run/pulse-client.conf"
printf 'autospawn = no\n' >"$PULSE_CLIENTCONFIG"
mkdir -m 700 "$XDG_RUNTIME_DIR" "$XDG_CONFIG_HOME" "$XDG_CACHE_HOME" "$XDG_DATA_HOME" "$XDG_STATE_HOME"
export DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/dbus"
export DBUS_SYSTEM_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/no-system-bus"
dbus-daemon --session --nofork --address="$DBUS_SESSION_BUS_ADDRESS" >"$run/dbus.log" 2>&1 &
jobs="$! $jobs"
pipewire >"$run/pipewire.log" 2>&1 &
jobs="$! $jobs"
pipewire-pulse >"$run/pipewire-pulse.log" 2>&1 &
export MYVID_PRIVATE_PULSE_PID="$!"
jobs="$! $jobs"
wait_socket() {
  attempts=0
  socket_attempts=${3:-100}
  socket_owner=${4:-}
  until [ -S "$1" ]; do
    attempts=$((attempts+1))
    # Only inspect the PID of the private child this fixture spawned.
    # A failed renderer should report its log now, not consume the wait.
    if [ -n "$socket_owner" ] && ! kill -0 "$socket_owner" 2>/dev/null; then
      echo "Test socket owner exited: $1" >&2; cat "$2" >&2; return 1
    fi
    if [ "$attempts" -gt "$socket_attempts" ]; then echo "Test socket failed: $1" >&2; cat "$2" >&2; return 1; fi
    sleep .05
  done
}
wait_socket "$XDG_RUNTIME_DIR/pulse/native" "$run/pipewire-pulse.log"
# Policy only: route logical streams on the private graph without enabling
# WirePlumber's ALSA, Bluetooth or camera hardware monitor profiles.
wireplumber --profile=policy >"$run/wireplumber.log" 2>&1 &
jobs="$! $jobs"

# The filesystem socket can exist before the private protocol accepts clients.
attempts=0
until pactl -s "$PULSE_SERVER" info >/dev/null 2>&1; do
  attempts=$((attempts+1))
  if [ "$attempts" -gt 80 ]; then
    echo "Private Pulse protocol did not become ready" >&2
    cat "$run/pipewire-pulse.log" >&2
    exit 1
  fi
  sleep .05
done
pactl -s "$PULSE_SERVER" load-module module-null-sink "sink_name=$PULSE_SINK" >/dev/null
sink_is_safe() {
  [ "$(pactl -s "$PULSE_SERVER" list short sinks | awk '{print $2}')" = "$PULSE_SINK" ] &&
  LC_ALL=C pactl -s "$PULSE_SERVER" get-sink-mute "$PULSE_SINK" | grep -q '^Mute: yes$' &&
  LC_ALL=C pactl -s "$PULSE_SERVER" get-sink-volume "$PULSE_SINK" | grep -Eq ' / *5% .* / *5% '
}
if [ "$mode" = wayland ]; then
  export QT_QPA_PLATFORM=wayland WAYLAND_DISPLAY=myvid-isolated
  unset MYVID_HEADLESS_TEST
  shell=${MYVID_WESTON_SHELL:-kiosk}
  case "${MYVID_TEST_WESTON_SIZE:-1280x800}" in
    640x480) display_width=640; display_height=480 ;;
    1280x800) display_width=1280; display_height=800 ;;
    1920x1080) display_width=1920; display_height=1080 ;;
    *) echo "Invalid private Weston output size" >&2; exit 2 ;;
  esac
  case "$shell" in kiosk|desktop) ;; *) echo "Invalid private Weston shell: $shell" >&2; exit 2 ;; esac
  weston_debug=
  if [ "${MYVID_TEST_WESTON_DEBUG:-0}" = 1 ]; then weston_debug=--debug; fi
  if command -v weston >/dev/null; then
    weston --backend=headless --renderer=gl --shell="$shell" --socket="$WAYLAND_DISPLAY" \
      --width="$display_width" --height="$display_height" $weston_debug --no-config --idle-time=0 --log="$run/weston.log" >/dev/null 2>&1 &
  elif [ -x "$root/.tmp/weston/usr/bin/weston" ]; then
    base="$root/.tmp/weston/usr"
    backend=$(find "$base/lib" -name headless-backend.so -print -quit)
    modules=${backend%/*}
    weston_config=--no-config
    if [ "$shell" = desktop ]; then
      printf '[shell]\nclient=%s\n' "$base/lib/weston/weston-desktop-shell" >"$run/weston.ini"
      weston_config="--config=$run/weston.ini"
    fi
    env LD_LIBRARY_PATH="$base/lib:$base/lib/weston" \
      WESTON_MODULE_MAP="headless-backend.so=$backend;gl-renderer.so=$modules/gl-renderer.so;${shell}-shell.so=$base/lib/weston/${shell}-shell.so" \
      "$base/bin/weston" --backend=headless --renderer=gl --shell="$shell" --socket="$WAYLAND_DISPLAY" \
      --width="$display_width" --height="$display_height" $weston_debug "$weston_config" --idle-time=0 --log="$run/weston.log" >/dev/null 2>&1 &
  else
    echo 'Missing test-only Weston; use system Weston or a verified local .tmp/weston extraction' >&2
    exit 2
  fi
  weston_pid=$!
  jobs="$weston_pid $jobs"
  # The isolated software EGL renderer may need more than 5 seconds
  # on a contended single core. The extra startup allowance does not
  # relax any playback timing assertion or private socket verification.
  wait_socket "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" "$run/weston.log" 300 "$weston_pid"
else
  export QT_QPA_PLATFORM=offscreen MYVID_HEADLESS_TEST=1
fi
# WirePlumber can deliver its initial restored control values after the
# virtual device appears; settle and recheck after compositor startup too.
n=0
while :; do
  [ "$(pactl -s "$PULSE_SERVER" list short sinks | awk '{print $2}')" = "$PULSE_SINK" ]
  pactl -s "$PULSE_SERVER" set-sink-volume "$PULSE_SINK" 5%
  pactl -s "$PULSE_SERVER" set-sink-mute "$PULSE_SINK" 1
  sleep .15
  if sink_is_safe; then break; fi
  n=$((n+1))
  if [ "$n" -ge 6 ]; then echo "Private muted 5% audio route could not be verified" >&2; exit 2; fi
done
export MYVID_ISOLATED_TEST=1
"$@"
