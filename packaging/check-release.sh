#!/bin/sh
# Hard packaging fence: no fixture dispatch, environment hooks, or debug bus.
set -eu
binary=${1:?expected normal MyVid binary}
exec python3 -I -B - "$binary" <<'PYSCAN'
import mmap
import re
import sys
forbidden = re.compile(rb"MYVID_[A-Z0-9_]*TEST|MYVID_TEST_|MYVID_UI_PROFILE|MYVID_STARTUP_PROFILE|MYVID_HW_MEMORY_PROFILE|MYVID_AUDIO_CLOCK_DIAGNOSTICS|org\.myvid\.Diagnostics|--self-test(-icon|-artwork)?|myvidSearchFixture|first-paste-prepared-idle")
with open(sys.argv[1], "rb") as file, mmap.mmap(file.fileno(), 0, access=mmap.ACCESS_READ) as image:
    if image[:4] != b"\x7fELF":
        raise SystemExit("Expected a real MyVid ELF binary")
    match = forbidden.search(image)
    if match:
        raise SystemExit("Release MyVid contains QA-only hooks; refusing to package it.")
PYSCAN
