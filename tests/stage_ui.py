#!/usr/bin/env python3
"""Focused synthetic global archive admission and exact MyVid header-only warm staging."""
# Derived from MyFM's MIT synthetic staging fixture (Copyright ItsMeSamey).
import gzip
import hashlib
import importlib.util
import io
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("myvid_stage_ui", ROOT / "scripts/stage_ui.py")
stage_ui = importlib.util.module_from_spec(spec)
spec.loader.exec_module(stage_ui)
FILES = {
    "qt/applications/myvid/include/smallthingz/myvid/frost_chrome.hpp": b"fixture 1",
    "qt/applications/myvid/include/smallthingz/myvid/transport_controls.hpp": b"fixture 2",
    "qt/applications/myvid/include/smallthingz/myvid/subtitle_label.hpp": b"fixture 3",
    "qt/include/smallthingz/desktop_theme.hpp": b"fixture 4",
    "qt/include/smallthingz/thin_scroll_style.hpp": b"fixture 5",
    "qt/include/smallthingz/scroll_style.hpp": b"fixture 6",
    "qt/applications/myvid/LICENSE.txt": b"fixture 7",
    "qt/licenses/MyVid-MIT.txt": b"fixture 8",
    "qt/include/smallthingz/LICENSE-myted": b"fixture 9",
    "qt/applications/myvid/include/smallthingz/myvid/application_styles.hpp": b"fixture 10",
    "qt/applications/myvid/include/smallthingz/myvid/timeline_paint.hpp": b"fixture 11",
    "qt/applications/myvid/include/smallthingz/myvid/player_chrome.hpp": b"fixture 12",
    "qt/applications/myvid/include/smallthingz/myvid/queue_effects.hpp": b"fixture 13",
    "qt/applications/myvid/include/smallthingz/myvid/subtitle_search_panel.hpp": b"fixture 14",
    "qt/applications/myvid/include/smallthingz/myvid/subtitle_appearance_panel.hpp": b"fixture 15",
    "qt/applications/myvid/include/smallthingz/myvid/settings_panels.hpp": b"fixture 16",
    "qt/applications/myvid/include/smallthingz/myvid/menu_panels.hpp": b"fixture 17",
    "qt/applications/myvid/resources/myvid.svg": b"fixture 18",
    "qt/applications/myvid/resources/myvid_icon.qrc": b"fixture 19",
    "qt/applications/myvid/include/smallthingz/myvid/timeline_widget.hpp": b"fixture 20",
    "qt/include/smallthingz/system_palette.hpp": b"fixture 21",
    "qt/include/smallthingz/icon_theme.hpp": b"fixture 22",
    "qt/include/smallthingz/tooltip.hpp": b"fixture 23",
    "qt/include/smallthingz/surface_color.hpp": b"fixture 24",
    "qt/include/smallthingz/widgets.hpp": b"fixture 25",
}
assert {str(p) for p in stage_ui.REQUIRED} == FILES.keys()


def archive(commit, files, extra=()):
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:") as tar:
        for path, data in files.items():
            info = tarfile.TarInfo("ui-" + commit + "/" + path)
            info.size = len(data)
            tar.addfile(info, io.BytesIO(data))
        for path, kind, value in extra:
            info = tarfile.TarInfo("ui-" + commit + "/" + path)
            info.type = kind
            if kind == tarfile.SYMTYPE:
                info.linkname = value
                tar.addfile(info)
            elif kind == tarfile.DIRTYPE:
                tar.addfile(info)
            else:
                info.size = len(value)
                tar.addfile(info, io.BytesIO(value))
    return gzip.compress(buf.getvalue(), mtime=0)


def install_inputs(directory, commit, data):
    path = directory / ("archive-" + commit + ".tar.gz")
    path.write_bytes(data)
    digest = hashlib.sha256(data).hexdigest()
    lock = directory / "ui.lock"
    lock.write_bytes(f"_ui_commit={commit}\n_ui_sha256={digest}\n".encode())
    return lock, path, digest


def fingerprint(root):
    return sorted((str(p.relative_to(root)), p.lstat().st_ino,
                   p.lstat().st_mtime_ns, p.lstat().st_mode, p.lstat().st_size)
                  for p in [root, *root.rglob("*")])


def rejects(call):
    try:
        call()
    except (OSError, ValueError, EOFError, tarfile.TarError):
        return
    raise AssertionError("unsafe UI input accepted")


def pkg_lock(directory):
    return subprocess.run(
        ["/bin/bash", "--noprofile", "--norc", "-c",
         'set -eu; startdir=$1; source "$2"; printf "%s %s\n" "$_ui_commit" "$_ui_sha256"',
         "fixture", str(directory), str(ROOT / "PKGBUILD")],
        env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"},
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, timeout=5,
    )


with tempfile.TemporaryDirectory(prefix="myvid-stage-ui-") as tmp:
    private = Path(tmp)
    cache = private / "cache"
    a, b, c = "a" * 40, "b" * 40, "c" * 40
    # Full verified archive includes unrelated app code but only the
    # exact include/license closure can be materialized.
    lock, path, digest = install_inputs(private, a, archive(a, {
        **FILES, "native/applications/other/other.cpp": b"other A",
        "qt/applications/myvid/chrome_tests.cpp": b"unselected MyVid test A",
        "kotlin/ui/View.kt": b"kotlin A",
    }))
    assert stage_ui.read_lock(lock) == (a, digest)
    shell = pkg_lock(private)
    assert shell.returncode == 0 and shell.stdout.strip() == f"{a} {digest}", shell.stderr
    root = stage_ui.stage(lock, path, cache)
    assert {str(p.relative_to(root)) for p in root.rglob("*") if p.is_file()} == FILES.keys()
    assert all((root / name).read_bytes() == value for name, value in FILES.items())
    assert not (root / "native").exists() and not (root / "kotlin").exists()
    assert not (root / "qt/applications/myvid/chrome_tests.cpp").exists()
    before = fingerprint(cache)
    assert stage_ui.stage(lock, path, cache) == root
    assert fingerprint(cache) == before
    lock, second, second_digest = install_inputs(private, b, archive(b, {
        **FILES, "native/applications/other/other.cpp": b"other B",
        "qt/applications/myvid/chrome_tests.cpp": b"unselected MyVid test B",
        "kotlin/ui/View.kt": b"kotlin B",
    }))
    assert second_digest != digest
    assert stage_ui.stage(lock, second, cache) == root
    assert fingerprint(cache) == before
    print("MYVID_STAGE_ONLY_MODULE_WARM_UNRELATED_COMMIT_REUSE_PASS", flush=True)

    changed = dict(FILES)
    changed["qt/applications/myvid/include/smallthingz/myvid/transport_controls.hpp"] = b"changed frontend"
    lock, third, _ = install_inputs(private, c, archive(c, changed))
    changed_root = stage_ui.stage(lock, third, cache)
    assert changed_root != root and (changed_root / "qt/applications/myvid/include/smallthingz/myvid/transport_controls.hpp").read_bytes() == b"changed frontend"
    assert (root / "qt/applications/myvid/include/smallthingz/myvid/transport_controls.hpp").read_bytes() == FILES["qt/applications/myvid/include/smallthingz/myvid/transport_controls.hpp"]
    assert set(cache.iterdir()) == {root, changed_root}
    (changed_root / "qt/applications/myvid/include/smallthingz/myvid/transport_controls.hpp").write_bytes(b"bad cache")
    altered = fingerprint(cache)
    rejects(lambda: stage_ui.stage(lock, third, cache))
    assert fingerprint(cache) == altered
    print("MYVID_STAGE_CHANGED_MODULE_AND_CORRUPT_CACHE_FENCE_PASS", flush=True)

    # Exact hash admission, strict two-line data lock, no shell evaluation.
    evil = private / "should-not-exist"
    for raw in (
        f"_ui_commit={a}\n_ui_sha256={digest}\n$(touch {evil})\n".encode(),
        f"_ui_commit={a}\n_ui_sha256={digest}".encode(),
        f"_ui_commit={a.upper()}\n_ui_sha256={digest}\n".encode(),
        f"_ui_commit={a}\n_ui_sha256={digest}\x00".encode(),
        f"_ui_commit={a}\n_ui_sha256='$(touch {evil})'\n".encode(),
    ):
        lock.write_bytes(raw)
        rejects(lambda: stage_ui.read_lock(lock))
        assert pkg_lock(private).returncode != 0
        assert not evil.exists()
    lock.unlink()
    lock.symlink_to(path)
    rejects(lambda: stage_ui.read_lock(lock))
    assert pkg_lock(private).returncode != 0
    lock.unlink()
    lock.write_bytes(f"_ui_commit={a}\n_ui_sha256={'0' * 64}\n".encode())
    rejects(lambda: stage_ui.stage(lock, path, cache))
    print("MYVID_STAGE_HASH_AND_BOTH_STRICT_NO_SHELL_LOCK_PARSERS_PASS", flush=True)

    # Full path/type validation still guards *unselected* archive entries.
    bad = [
        ("../outside", tarfile.REGTYPE, b"escape"),
        ("native/applications/another/link", tarfile.SYMTYPE, "/etc/passwd"),
        ("native/applications/another/file", tarfile.REGTYPE, b"duplicate"),
        ("native/applications/another", tarfile.REGTYPE, b"file ancestor"),
    ]
    for item in bad:
        data = archive(a, {**FILES, "native/applications/another/file": b"outside module"},
                       [item])
        lock, bad_path, _ = install_inputs(private, a, data)
        rejects(lambda: stage_ui.stage(lock, bad_path, cache))
        assert fingerprint(cache) == altered
    incomplete = dict(FILES)
    del incomplete["qt/include/smallthingz/scroll_style.hpp"]
    lock, bad_path, _ = install_inputs(private, b, archive(b, incomplete))
    rejects(lambda: stage_ui.stage(lock, bad_path, cache))
    assert fingerprint(cache) == altered
    print("MYVID_STAGE_GLOBAL_ARCHIVE_PATH_AND_TYPE_VALIDATION_PASS", flush=True)
