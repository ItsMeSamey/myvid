# SPDX-License-Identifier: Apache-2.0
"""Compatibility entry point for MyVid's pinned, shared UI stager."""
import argparse
import os
from pathlib import Path
import re
import runpy
import tarfile

bootstrap = runpy.run_path(str(Path(__file__).with_name("stage_ui_bootstrap.py")))


def read_lock(lock):
    pin = re.fullmatch(rb"_ui_commit=([a-f0-9]{40})\n_ui_sha256=([a-f0-9]{64})\n",
                       bootstrap["read_regular"](lock, 128, True))
    if pin is None:
        raise ValueError("expected exact ui.lock")
    return tuple(field.decode("ascii") for field in pin.groups())


def stage(lock, archive, cache, helper=None):
    return bootstrap["run"](lock, lock.with_name("ui.stage.lock"),
        lock.with_name("ui.sources.sha256"), cache, "content-framed-v1",
        "smallthingz-myvid-ui-header-closure-v1", archive, helper, "myvid-")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--lock", type=Path, default=Path("ui.lock"))
    parser.add_argument("--archive", type=Path, default=os.getenv("SMALLTHINGZ_UI_ARCHIVE"))
    parser.add_argument("--helper", type=Path, default=os.getenv("SMALLTHINGZ_UI_HELPER"))
    parser.add_argument("--cache", type=Path, default=Path("build/smallthingz"))
    parser.add_argument("--print-lock", action="store_true",
                        help="print the exact validated commit and archive SHA without staging")
    args = parser.parse_args()
    try:
        if args.print_lock:
            print(*read_lock(args.lock))
        else:
            print(stage(args.lock, args.archive, args.cache, args.helper))
    except (OSError, ValueError, EOFError, tarfile.TarError) as exc:
        parser.error(str(exc))
