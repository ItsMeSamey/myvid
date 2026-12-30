pkgname=itsmesamey.myvid
# The old unnamespaced package owns the same executable paths.
conflicts=('myvid')
pkgver=0.1.0
pkgrel=120
pkgdesc='Lightweight Qt media player with streaming archive support'
arch=('x86_64')
url='https://github.com/ItsMeSamey/myvid'
license=('MIT' 'WTFPL')
depends=('glibc' 'libgcc' 'libstdc++' 'qt6-base' 'libglvnd' 'libpulse' 'libarchive' 'ffmpeg' 'libass' 'curl' 'hicolor-icon-theme')
makedepends=('rust' 'gcc' 'make' 'pkgconf' 'clang' 'binutils' 'python')
checkdepends=('python' 'pipewire' 'pipewire-pulse' 'wireplumber' 'dbus')
optdepends=('mesa: OpenGL acceleration' 'nvidia-utils: NVIDIA hardware decoding')
options=(!debug !strip)
# Read exactly two validated data lines. Never source/evaluate ui.lock.
_ui_lock="${startdir:-$PWD}/ui.lock"
[[ -f "$_ui_lock" && ! -L "$_ui_lock" && $(stat -c %s "$_ui_lock") == 128 ]] || return 1
mapfile -t _ui_lock_lines < "$_ui_lock" || return 1
[[ ${#_ui_lock_lines[@]} == 2 && ${_ui_lock_lines[0]} =~ ^_ui_commit=([a-f0-9]{40})$ ]] || return 1
_ui_commit="${BASH_REMATCH[1]}"
[[ ${_ui_lock_lines[1]} =~ ^_ui_sha256=([a-f0-9]{64})$ ]] || return 1
_ui_sha256="${BASH_REMATCH[1]}"
printf '_ui_commit=%s\n_ui_sha256=%s\n' "$_ui_commit" "$_ui_sha256" | cmp -s - "$_ui_lock" || return 1
unset _ui_lock _ui_lock_lines
# The executable helper and the selected-file manifest have separate pins.
_stage_lock="${startdir:-$PWD}/ui.stage.lock"
[[ -f "$_stage_lock" && ! -L "$_stage_lock" && $(stat -c %s "$_stage_lock") == 169 ]] || return 1
mapfile -t _stage_lines < "$_stage_lock" || return 1
[[ ${#_stage_lines[@]} == 2 && ${_stage_lines[0]} =~ ^_ui_helper_sha256=([a-f0-9]{64})$ ]] || return 1
_ui_helper_sha256="${BASH_REMATCH[1]}"
[[ ${_stage_lines[1]} =~ ^_ui_selection_sha256=([a-f0-9]{64})$ ]] || return 1
_ui_selection_sha256="${BASH_REMATCH[1]}"
printf '_ui_helper_sha256=%s\n_ui_selection_sha256=%s\n' "$_ui_helper_sha256" "$_ui_selection_sha256" | cmp -s - "$_stage_lock" || return 1
unset _stage_lock _stage_lines _ui_selection_sha256
_ui_archive="smallthingz-ui-$_ui_commit.tar.gz"
_ui_helper="smallthingz-stage-$_ui_helper_sha256.py"
source=("$_ui_archive::https://codeload.github.com/SmallThingz/ui/tar.gz/$_ui_commit"
        "$_ui_helper::https://raw.githubusercontent.com/SmallThingz/ui/$_ui_commit/scripts/stage_ui.py")
noextract=("$_ui_archive" "$_ui_helper")
sha256sums=("$_ui_sha256" "$_ui_helper_sha256")
build() {
  cd "$startdir"
  rm -f build/main.o build/qrc_myvid.o
  SMALLTHINGZ_UI_ARCHIVE="$srcdir/$_ui_archive" SMALLTHINGZ_UI_HELPER="$srcdir/$_ui_helper" SMALLTHINGZ_UI_CACHE="$srcdir/ui-cache-selective" MYVID_QA=0 MYVID_PORTABLE=1 MYVID_BUILD_VERSION="$pkgver-$pkgrel" ./build.sh
}
check() {
  cd "$startdir"
  export SMALLTHINGZ_UI_ARCHIVE="$srcdir/$_ui_archive" SMALLTHINGZ_UI_HELPER="$srcdir/$_ui_helper" SMALLTHINGZ_UI_CACHE="$srcdir/ui-cache-selective"
  python3 -I -B tests/stage_ui.py
  mkdir -p "$startdir/.tmp"
  TMPDIR="$startdir/.tmp" cargo test --locked
  tests/subtitle_credentials.sh
  MYVID_COMPRESSED_CACHE_MIB=16 TMPDIR="$startdir/.tmp" cargo test --locked --lib transport::tests::warm_sparse_reader_replenishes_ahead_before_miss -- --ignored --test-threads=1
  MYVID_COMPRESSED_CACHE_MIB=16 TMPDIR="$startdir/.tmp" cargo test --locked --lib transport::tests::warm_rewind_bounds_original_future_without_discarding_forward_bytes -- --ignored --test-threads=1
  MYVID_COMPRESSED_CACHE_MIB=16 TMPDIR="$startdir/.tmp" cargo test --locked --lib transport::tests::paused_local_reader_keeps_exact_single_origin_and_parks_prefetch -- --ignored --test-threads=1
  bash packaging/check-linkage.sh build/myvid
  test "$(build/myvid --version)" = "myvid $pkgver-$pkgrel"
  packaging/check-release.sh build/myvid
  MYVID_QA=1 MYVID_PORTABLE=1 MYVID_BUILD_VERSION="$pkgver-$pkgrel" ./build.sh
  test "$(build/qa/myvid --version)" = "myvid $pkgver-$pkgrel"
  python tests/native_decode.py
  python tests/streams.py
  tests/controller.sh
  tests/sandbox.sh offscreen cargo test --locked --offline --lib playback::presentation_preroll_tests::disabling_video_retires_pending_presentation_and_resumes_audio -- --ignored --exact --test-threads=1
  tests/timeline.sh
  tests/mpris.sh
  tests/scroll_style.sh
  tests/subtitle_outline.sh
  tests/subtitle_outline_prefs.sh build/qa/myvid
  tests/subtitle_panel.sh build/qa/myvid
  tests/ui_bridge.sh
  tests/wheel_peer.sh
  tests/wheel_ui.sh build/qa/myvid
  LIBGL_ALWAYS_SOFTWARE=1 MYVID_HWDEC=software CUDA_VISIBLE_DEVICES=-1 LP_NUM_THREADS=1 MYVID_TEST_WESTON_SIZE=640x480 __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json tests/sandbox.sh wayland python tests/rate_ui.py --binary build/qa/myvid --fps 24
  tests/compact_effects.sh
  tests/ambient_shader.sh
  tests/area_yuv.sh software
  MYVID_TEST_BIN="$startdir/build/qa/myvid" tests/sandbox.sh offscreen python tests/playback.py
}
package() {
  cd "$startdir"
  bash packaging/check-linkage.sh build/myvid
  packaging/check-release.sh build/myvid
  test "$(build/myvid --version)" = "myvid $pkgver-$pkgrel" || return 1
  install -Dm755 -s build/myvid "$pkgdir/usr/bin/myvid"
  install -Dm644 packaging/myvid.desktop "$pkgdir/usr/share/applications/myvid.desktop"
  local ui_root
  ui_root=$(python3 -I -B scripts/stage_ui.py --archive "$srcdir/$_ui_archive" --helper "$srcdir/$_ui_helper" --cache "$srcdir/ui-cache-selective") || return 1
  install -Dm644 packaging/myvid.svg "$pkgdir/usr/share/icons/hicolor/scalable/apps/myvid.svg"
  ln -s myvid.svg "$pkgdir/usr/share/icons/hicolor/scalable/apps/myvid-player.svg"
  if [[ "${MY_LOCAL_PACKAGE:-0}" != 1 ]]; then
      install -Dm644 LICENSE "$pkgdir/usr/share/licenses/$pkgname/LICENSE"
  fi
  install -Dm644 THIRD-PARTY-NOTICES "$pkgdir/usr/share/licenses/$pkgname/THIRD-PARTY-NOTICES"
  if [[ "${MY_LOCAL_PACKAGE:-0}" == 1 && -n "${MY_LOCAL_NOTICE_DIR:-}" ]]; then
      python3 packaging/local_notice_store.py \
          --stage-root "$pkgdir" --notice-root "$pkgdir/usr/share/licenses/$pkgname" \
          --external "$MY_LOCAL_NOTICE_DIR" --package "$pkgname" \
          --exclude-root "$srcdir" --exclude-root "$HOME/.tmp" --exclude-root "$PWD/.tmp" || return 1
  fi
}
