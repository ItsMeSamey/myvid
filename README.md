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

OpenSubtitles requires a registered application API key, but ordinary search
and limited anonymous download do **not** require an account login. MyVid
can use local private credentials without building secrets into its executable:

```sh
# Use the existing private Rust constants file; never commit this file.
MYVID_SUBTITLE_CREDENTIALS_PATH=/absolute/path/to/subtitles_credentials.rs \
  scripts/import-subtitle-credentials.sh
```

The importer references only `API_KEY`, `USER_AGENT`, `ACCEPT`,
`CONTENT_TYPE` and `AUTHORIZATION_PREFIX`. It compiles privately into a
temporary executable and writes a mode-0600 per-user configuration in
`$XDG_CONFIG_HOME/myvid/subtitles.credentials` (default `~/.config`).
Neither the private source nor the configuration belongs in Git or packages.
Reopen MyVid after importing. `OPENSUBTITLES_API_KEY` can override the local
application key; the Optional Sign In dialog is only for a session override
or the account's own download quota. There is no VLC key bundled or reused.
See the [provider's REST documentation](https://ai.opensubtitles.com/api-docs)
and [anonymous download guide](https://blog.opensubtitles.com/opensubtitles/how-to-build-a-movie-subtitle-finder-cli-with-python-and-the-opensubtitles-api).

## Build and test

The shared UI archive and raw staging helper must both be present before
building. `ui.lock` pins the exact commit and archive SHA-256;
`ui.stage.lock` pins the raw helper and `ui.sources.sha256` selection.
`makepkg` downloads and verifies both inputs without extracting them. For a
manual/offline build, put the two verified files next to `ui.lock` under
`smallthingz-ui-<commit>.tar.gz` and `smallthingz-stage-<helper-sha256>.py`,
or set `SMALLTHINGZ_UI_ARCHIVE` and `SMALLTHINGZ_UI_HELPER` to the verified
local files. The default `build/smallthingz` cache retains the legacy
content-framed key. Any old entry with incorrect bytes or non-0644 file modes
is rejected without modification; set `SMALLTHINGZ_UI_CACHE` to a new private
cache directory if needed.

```sh
./build.sh
# Optional: explicit uninstalled developer/QA binary (for tests only)
MYVID_QA=1 ./build.sh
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

## License

Original MyVid source code and documentation are licensed under [MIT](LICENSE).
Third-party code and libraries retain their respective licenses; see
[THIRD-PARTY-NOTICES](THIRD-PARTY-NOTICES). MyVid's MIT license does not grant
rights to private credentials or third-party service keys. Redistribution of
binaries linked against GPL-enabled FFmpeg is subject to the applicable GPL
requirements; see [FFmpeg licensing](https://ffmpeg.org/legal.html).

## Private local packages

For personal use only, keep the private package output separate from
distributable builds. Set an explicit durable notice store outside package
and temporary build directories:

```sh
MY_LOCAL_PACKAGE=1 MY_LOCAL_NOTICE_DIR=/absolute/durable/notice-store \
  PKGDEST=/absolute/private-package-output makepkg --force
```

The private profile omits the owner's original MIT license copy from the
installed package. With an explicit notice store, exact dependency notice
bytes are kept as content-addressed gzip objects and indexed JSON records
under that store, instead of being copied into each private package. With
no store configured, required dependency notices remain in the package.
Python is required for the external-record option. Do not redistribute
private-profile packages. Ordinary builds retain all license files and
notices; source licenses and original attribution are unchanged.
