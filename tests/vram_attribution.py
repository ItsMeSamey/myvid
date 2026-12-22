#!/usr/bin/env python3
"""Measure separate idle GL and CUDA-driver contexts on private Wayland."""
import argparse
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile
import time

sys.dont_write_bytecode = True
from performance import ROOT, SCRATCH, gpu_samples, installed_player_active, isolated_environment, terminate


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--hold-ms", type=int, default=6000, choices=range(5000, 12001), metavar="5000..12000")
    p.add_argument("--stages", nargs="+", choices=["qt-gl", "cuda-context"], default=["qt-gl", "cuda-context"])
    args = p.parse_args()
    if installed_player_active():
        p.error("Attribution deferred while installed MyVid is running")
    env = isolated_environment()
    SCRATCH.mkdir(exist_ok=True)
    out = Path(tempfile.mkdtemp(prefix="vram-attribution-", dir=SCRATCH))
    print("Attribution artifacts:", out, flush=True)
    binary = out / "probe"
    qt = subprocess.check_output(["pkg-config", "--cflags", "--libs", "Qt6Widgets", "Qt6OpenGLWidgets"], text=True)
    subprocess.run(["c++", "-O2", "-std=c++17", str(ROOT/"tests/support/vram_probe.cpp"),
                    "-o", str(binary), "-ldl", *shlex.split(qt)], check=True)
    results = {}
    for mode in args.stages:
        if installed_player_active():
            p.error("Installed MyVid opened; no further GPU measurements")
        log = out / f"{mode}.log"
        pmon = out / f"{mode}.pmon"
        with log.open("wb") as stdout, (out/f"{mode}.pmon-error").open("wb") as stderr:
            monitor = subprocess.Popen(["nvidia-smi", "pmon", "-s", "m", "-d", "1", "-c", "24", "-f", str(pmon)],
                                       stdout=subprocess.DEVNULL, stderr=stderr)
            proc = None
            try:
                proc = subprocess.Popen([str(binary), mode, str(args.hold_ms)], env=env,
                                        stdout=stdout, stderr=subprocess.STDOUT)
                deadline = time.monotonic() + args.hold_ms/1000 + 8
                while (status := proc.poll()) is None:
                    if installed_player_active() or time.monotonic() >= deadline:
                        status = "installed player opened or probe timed out"
                        break
                    time.sleep(.35)
            finally:
                terminate(proc)
                terminate(monitor)
        ready = next((line for line in log.read_text(errors="replace").splitlines()
                      if line.startswith(f"READY {mode} ")), None)
        samples = gpu_samples(pmon, proc.pid)
        issue = None
        if status != 0 or ready is None:
            issue = "probe failed or did not reach held native context"
        elif mode == "qt-gl" and "nvidia" not in ready.lower():
            issue = "Qt did not actually open an NVIDIA GL context"
        elif not any(d["samples"] >= 3 and d["peak_fb_mib"] > 0 for d in samples.values()):
            issue = "insufficient positive process framebuffer samples"
        results[mode] = dict(pid=proc.pid, status=status, ready=ready, samples=samples, issue=issue)
        print(json.dumps({mode: results[mode]}), flush=True)
    (out/"results.json").write_text(json.dumps(results, indent=2)+"\n")
    return int(any(r["issue"] for r in results.values()))


if __name__ == "__main__":
    raise SystemExit(main())
