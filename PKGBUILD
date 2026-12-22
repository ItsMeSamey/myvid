pkgname=myvid
pkgver=0.1.0
pkgrel=15
pkgdesc='Lightweight Qt media player with streaming archive support'
arch=('x86_64')
url='https://github.com/ItsMeSamey/myvid'
license=('custom:Unspecified')
depends=('glibc' 'gcc-libs' 'qt6-base' 'libglvnd' 'mpv' 'libarchive' 'ffmpeg' 'curl' 'bun' 'hicolor-icon-theme')
makedepends=('rust' 'gcc' 'make' 'pkgconf')
checkdepends=('python')
optdepends=('mesa: OpenGL acceleration' 'nvidia-utils: NVIDIA hardware decoding' 'yt-dlp: supported video websites')
options=(!debug !strip)
build() {
  cd "$startdir"
  rm -f build/main.o build/qrc_myvid.o
  MYVID_PORTABLE=1 ./build.sh
}
check() {
  cd "$startdir"
  cargo test --locked
  MYVID_BUN=/usr/bin/bun python tests/streams.py
  MYVID_BUN=/usr/bin/bun MYVID_TEST_BIN="$startdir/build/myvid" python tests/playback.py
}
package() {
  cd "$startdir"
  install -Dm755 -s build/myvid "$pkgdir/usr/bin/myvid"
  install -Dm644 packaging/myvid.desktop "$pkgdir/usr/share/applications/myvid.desktop"
  install -Dm644 packaging/myvid.svg "$pkgdir/usr/share/icons/hicolor/scalable/apps/myvid.svg"
  install -Dm644 stream.ts "$pkgdir/usr/share/myvid/stream.ts"
  install -Dm644 progressive.ts "$pkgdir/usr/share/myvid/progressive.ts"
  install -Dm644 transport/restream.ts "$pkgdir/usr/share/myvid/transport/restream.ts"
  install -Dm644 transport/zipstream.ts "$pkgdir/usr/share/myvid/transport/zipstream.ts"
}
