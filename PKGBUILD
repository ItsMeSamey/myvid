pkgname=itsmesamey.myvid
# The old unnamespaced package owns the same executable paths.
conflicts=('myvid')
pkgver=0.1.0
pkgrel=83
pkgdesc='Lightweight Qt media player with streaming archive support'
arch=('x86_64')
url='https://github.com/ItsMeSamey/myvid'
license=('MIT' 'WTFPL')
depends=('glibc' 'libgcc' 'libstdc++' 'qt6-base' 'libglvnd' 'libpulse' 'libarchive' 'ffmpeg' 'libass' 'curl' 'hicolor-icon-theme')
makedepends=('rust' 'gcc' 'make' 'pkgconf' 'clang' 'binutils')
checkdepends=('python' 'pipewire' 'pipewire-pulse' 'wireplumber' 'dbus')
optdepends=('mesa: OpenGL acceleration' 'nvidia-utils: NVIDIA hardware decoding')
options=(!debug !strip)
build() {
  cd "$startdir"
  rm -f build/main.o build/qrc_myvid.o
  MYVID_PORTABLE=1 MYVID_BUILD_VERSION="$pkgver-$pkgrel" ./build.sh
}
check() {
  cd "$startdir"
  mkdir -p "$startdir/.tmp"
  TMPDIR="$startdir/.tmp" cargo test --locked
  tests/subtitle_credentials.sh
  MYVID_COMPRESSED_CACHE_MIB=16 TMPDIR="$startdir/.tmp" cargo test --locked --lib transport::tests::warm_sparse_reader_replenishes_ahead_before_miss -- --ignored --test-threads=1
  MYVID_COMPRESSED_CACHE_MIB=16 TMPDIR="$startdir/.tmp" cargo test --locked --lib transport::tests::warm_rewind_bounds_original_future_without_discarding_forward_bytes -- --ignored --test-threads=1
  MYVID_COMPRESSED_CACHE_MIB=16 TMPDIR="$startdir/.tmp" cargo test --locked --lib transport::tests::paused_local_reader_keeps_exact_single_origin_and_parks_prefetch -- --ignored --test-threads=1
  bash packaging/check-linkage.sh build/myvid
  test "$(build/myvid --version)" = "myvid $pkgver-$pkgrel"
  python tests/native_decode.py
  python tests/streams.py
  tests/controller.sh
  tests/sandbox.sh offscreen cargo test --locked --offline --lib playback::presentation_preroll_tests::disabling_video_retires_pending_presentation_and_resumes_audio -- --ignored --exact --test-threads=1
  tests/timeline.sh
  tests/scroll_style.sh
  tests/subtitle_outline.sh
  tests/subtitle_outline_prefs.sh build/myvid
  tests/subtitle_panel.sh build/myvid
  tests/ui_bridge.sh
  tests/wheel_peer.sh
  tests/wheel_ui.sh build/myvid
  LIBGL_ALWAYS_SOFTWARE=1 MYVID_HWDEC=software CUDA_VISIBLE_DEVICES=-1 LP_NUM_THREADS=1 MYVID_TEST_WESTON_SIZE=640x480 __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json tests/sandbox.sh wayland python tests/rate_ui.py --binary build/myvid --fps 24
  tests/compact_effects.sh
  tests/ambient_shader.sh
  tests/area_yuv.sh software
  MYVID_TEST_BIN="$startdir/build/myvid" tests/sandbox.sh offscreen python tests/playback.py
}
package() {
  cd "$startdir"
  bash packaging/check-linkage.sh build/myvid
  test "$(build/myvid --version)" = "myvid $pkgver-$pkgrel" || return 1
  install -Dm755 -s build/myvid "$pkgdir/usr/bin/myvid"
  install -Dm644 packaging/myvid.desktop "$pkgdir/usr/share/applications/myvid.desktop"
  install -Dm644 packaging/myvid.svg "$pkgdir/usr/share/icons/hicolor/scalable/apps/myvid.svg"
  ln -s myvid.svg "$pkgdir/usr/share/icons/hicolor/scalable/apps/myvid-player.svg"
  install -Dm644 LICENSE "$pkgdir/usr/share/licenses/$pkgname/LICENSE"
  install -Dm644 THIRD-PARTY-NOTICES "$pkgdir/usr/share/licenses/$pkgname/THIRD-PARTY-NOTICES"
}
