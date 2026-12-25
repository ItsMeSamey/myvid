#!/bin/sh
# Audit the actual artifact. No invocation of the app and no dependency install.
set -eu
binary=${1:?expected linked MyVid executable}
report=$(LC_ALL=C readelf -d -- "$binary")
libs=$(printf '%s\n' "$report" | sed -n 's/.*(NEEDED).*\[\([^]]*\)\].*/\1/p')
case "$libs" in
  *libmpv*|*libpulse-simple*|*libnode*|*libjavascriptcore*|*libmozjs*|*libpython*)
    printf 'Unexpected playback/script runtime linkage in %s:\n%s\n' "$binary" "$libs" >&2
    exit 1 ;;
esac
for expected in libavformat.so libavcodec.so libavutil.so libswresample.so libswscale.so libavfilter.so libass.so libpulse.so libarchive.so libcurl.so; do
  if ! printf '%s\n' "$libs" | grep -Fq "$expected"; then
    printf 'Native playback/transport dependency %s missing from %s\n' "$expected" "$binary" >&2
    exit 1
  fi
done
# Resolve actual runtime dependencies as well: a direct link to FFmpeg does not
# establish that an indirect DSO is present or that none pulls in libmpv.
resolved=$(LC_ALL=C ldd -- "$binary")
if printf '%s\n' "$resolved" | grep -Ei 'not found|lib(mpv|node|javascriptcore|mozjs|python)\.' >&2; then
  exit 1
fi
