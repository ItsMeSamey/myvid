#!/usr/bin/env python3
"""MyVid adapter, pin wiring and warm-cache regression; shared parser has its own tests."""
import gzip
import hashlib
import io
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def sha(data):
    return hashlib.sha256(data).hexdigest()


def cli(lock, archive, helper, cache, *extra):
    return subprocess.run([sys.executable, "-I", "-B", str(ROOT / "scripts/stage_ui.py"),
        "--lock", str(lock), "--archive", str(archive), "--helper", str(helper),
        "--cache", str(cache), *extra], stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        text=True, timeout=30)


def success(result):
    assert result.returncode == 0, result.stderr
    return result.stdout.strip()


def rejects(result):
    assert result.returncode != 0, "unsafe UI input admitted"


def archive(commit, files, raw_helper, extra):
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:") as tar:
        for name, data in {**files, "scripts/stage_ui.py": raw_helper, **extra}.items():
            info = tarfile.TarInfo(f"ui-{commit}/{name}")
            info.size = len(data)
            tar.addfile(info, io.BytesIO(data))
    return gzip.compress(buf.getvalue(), mtime=0)


def fingerprint(root):
    return sorted((p.relative_to(root).as_posix(), p.lstat().st_ino,
                   p.lstat().st_mtime_ns, p.lstat().st_mode, p.lstat().st_size)
                  for p in [root, *root.rglob("*")])


def pkg_lock(directory):
    # Source only validated data and inspect makepkg metadata, not build steps.
    return subprocess.run(["/bin/bash", "--noprofile", "--norc", "-c",
        'set -eu; startdir=$1; source "$2"; printf "%s\\n" "${source[@]}" "${noextract[@]}" "${sha256sums[@]}"',
        "fixture", str(directory), str(ROOT / "PKGBUILD")],
        env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"}, stdout=subprocess.PIPE,
        stderr=subprocess.PIPE, text=True, timeout=5)


pin = re.fullmatch(rb"_ui_helper_sha256=([a-f0-9]{64})\n_ui_selection_sha256=([a-f0-9]{64})\n",
                   (ROOT / "ui.stage.lock").read_bytes())
assert pin is not None
helper_digest, selection_digest = (v.decode("ascii") for v in pin.groups())
selection = (ROOT / "ui.sources.sha256").read_bytes()
assert sha(selection) == selection_digest
names = [row.split("  ", 1)[1] for row in selection.decode("ascii").splitlines()]
assert names == sorted(set(names)) and len(names) == 25
helper = Path(os.getenv("SMALLTHINGZ_UI_HELPER", str(ROOT / f"smallthingz-stage-{helper_digest}.py")))
with helper.open("rb") as stream:
    helper_bytes = stream.read(128 * 1024 + 1)
assert len(helper_bytes) <= 128 * 1024 and sha(helper_bytes) == helper_digest
files = {name: f"fixture {i}\n".encode() for i, name in enumerate(names)}
manifest = "".join(f"{sha(data)}  {name}\n" for name, data in files.items()).encode()
stage_pin = f"_ui_helper_sha256={helper_digest}\n_ui_selection_sha256={sha(manifest)}\n".encode()

# Independent legacy MyVid framing oracle; the app must retain this exact key.
expected = hashlib.sha256(b"smallthingz-myvid-ui-header-closure-v1\0")
for name, data in files.items():
    name = name.encode("ascii")
    expected.update(len(name).to_bytes(4, "big") + name + len(data).to_bytes(8, "big") + data)
key = "myvid-" + expected.hexdigest()

work = Path(os.getenv("SMALLTHINGZ_UI_CACHE", str(ROOT / "build/smallthingz"))).absolute().parent
work.mkdir(parents=True, exist_ok=True)
with tempfile.TemporaryDirectory(prefix="myvid-stage-ui-", dir=work) as tmp:
    base = Path(tmp)
    cache = base / "cache"
    lock = base / "ui.lock"
    stage_lock = base / "ui.stage.lock"
    stage_lock.write_bytes(stage_pin)
    (base / "ui.sources.sha256").write_bytes(manifest)

    def inputs(commit, extra):
        path = base / f"smallthingz-ui-{commit}.tar.gz"
        data = archive(commit, files, helper_bytes, extra)
        path.write_bytes(data)
        digest = sha(data)
        lock.write_bytes(f"_ui_commit={commit}\n_ui_sha256={digest}\n".encode())
        return path, digest

    a, b = "a" * 40, "b" * 40
    path, digest = inputs(a, {"native/unselected.hpp": b"first"})
    assert success(cli(lock, path, helper, cache, "--print-lock")) == f"{a} {digest}"
    u, h = f"smallthingz-ui-{a}.tar.gz", f"smallthingz-stage-{helper_digest}.py"
    assert success(pkg_lock(base)).splitlines() == [
        f"{u}::https://codeload.github.com/SmallThingz/ui/tar.gz/{a}",
        f"{h}::https://raw.githubusercontent.com/SmallThingz/ui/{a}/scripts/stage_ui.py",
        u, h, digest, helper_digest,
    ]
    root = Path(success(cli(lock, path, helper, cache)))
    assert root == cache / key
    assert {p.relative_to(root).as_posix() for p in root.rglob("*") if p.is_file()} == set(files)
    assert all((root / name).read_bytes() == data and
               stat.S_IMODE((root / name).stat().st_mode) == 0o644 for name, data in files.items())
    before = fingerprint(cache)
    path, _ = inputs(b, {"native/unselected.hpp": b"different"})
    assert Path(success(cli(lock, path, helper, cache))) == root and fingerprint(cache) == before
    print("MYVID_STAGE_ADAPTER_FRAMING_AND_WARM_REUSE_PASS", flush=True)

    # A legacy 0600 cache is not repaired in place or replaced.
    old = root / names[0]
    old.chmod(0o600)
    before = fingerprint(cache)
    rejects(cli(lock, path, helper, cache))
    assert fingerprint(cache) == before and old.read_bytes() == files[names[0]]
    new = Path(success(cli(lock, path, helper, base / "new-cache")))
    assert new.name == key and stat.S_IMODE((new / names[0]).stat().st_mode) == 0o644
    assert fingerprint(cache) == before
    print("MYVID_STAGE_OLD_MODE_FAILS_CLOSED_NEW_PRIVATE_CACHE_PASS", flush=True)

    # Malformed lock data must never execute as shell, nor bypass the helper pin.
    evil = base / "should-not-exist"
    safe_lock = lock.read_bytes()
    lock.write_bytes(safe_lock + f"$(touch {evil})\n".encode())
    rejects(pkg_lock(base))
    rejects(cli(lock, path, helper, cache, "--print-lock"))
    lock.write_bytes(safe_lock)
    stage_lock.write_bytes(stage_pin + f"$(touch {evil})\n".encode())
    rejects(pkg_lock(base))
    rejects(cli(lock, path, helper, cache))
    stage_lock.write_bytes(stage_pin)
    bad_helper = base / "bad-helper.py"
    bad_helper.write_text(f"from pathlib import Path\nPath({str(evil)!r}).touch()\n")
    rejects(cli(lock, path, bad_helper, cache))
    assert not evil.exists() and fingerprint(cache) == before
    print("MYVID_STAGE_BOTH_PIN_PARSERS_AND_RAW_HELPER_FENCE_PASS", flush=True)
