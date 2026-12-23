# MyVid

Arch/AUR package: `itsmesamey.myvid`. The executable remains `myvid`.

Lightweight Linux video player with a native FFmpeg Rust backend and Qt UI.
It uses bounded RAM caching for progressive HTTP media, supports native HLS
and DASH, and plays local files and streaming ZIP archives. Hardware decoding
uses CUDA or VAAPI when available, with software fallback.

Ctrl+V adds URLs to the current queue without interrupting playback. Opening
HTTP(S) URLs from another process also forwards them to the running player.
For video, pointer motion in the lower half reveals the controls; hovering
keeps them visible, otherwise they hide after three seconds, even when paused.
Upper-half pointer motion does not reveal or extend their display.

## Subtitles

Open **Subtitles → Download subtitles**. MyVid searches OpenSubtitles REST v1
by the local media fingerprint and normalized title, and identifies exact hash
matches. Search supports language codes, season/episode, hearing-impaired-only
results and pagination. Downloads are bounded, validated, cached atomically,
and selected only if the original playback generation is still current.

OpenSubtitles requires a registered MyVid application API key. Set
`OPENSUBTITLES_API_KEY` in your environment or configure the application key
in the Account dialog. A username/password is optional; login credentials
and tokens stay in memory. Distributors can supply their own registered
application key at build time via `MYVID_OPENSUBTITLES_API_KEY`. No VLC key is
bundled or reused. The [provider's REST documentation](https://ai.opensubtitles.com/api-docs)
explains limits and authentication.

## Build and test

```sh
./build.sh
tests/controller.sh
python3 tests/streams.py
```

The controller suite uses an isolated muted audio graph. It covers pause,
resume, exact seeks, HTTP interruption and RAM-cache integrity, unknown-length
chunked streams, HLS TS and fragmented MP4 (including longer B-frame fragments),
and healthy DASH VOD. Compressed HLS video packet lookahead is capped without
adding decoded frame surfaces. FFmpeg 9.1's stalled DASH child cancellation
limitation remains upstream; healthy DASH is tested without deliberate
post-header body stalls.
