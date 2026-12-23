#!/usr/bin/env python3
"""Measure the native HTTP cache with a bounded, private, deterministic origin."""

import argparse
import hashlib
import http.client
import http.server
import io
import concurrent.futures
import os
import select
import json
from pathlib import Path
import re
import resource
import subprocess
import tempfile
import threading
import time
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
MIB = 1 << 20
BLOCK = 64 << 10
ETAG = '"myvid-sensitive-range-offset-v1"'


def data_at(start, size, source="media"):
    # Offset-dependent blocks catch wrong range, truncation and duplicate prefix.
    out = io.BytesIO()
    while size:
        block, offset = divmod(start, BLOCK)
        take = min(BLOCK - offset, size)
        raw = hashlib.shake_256(b"myvid-network-cache:" + source.encode("ascii") + block.to_bytes(8, "big")).digest(BLOCK)
        out.write(raw[offset:offset + take])
        start += take
        size -= take
    return out.getvalue()


class Origin(http.server.ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self, length, prefix, stall):
        super().__init__(("127.0.0.1", 0), Handler)
        self.length, self.prefix, self.stall = length, prefix, stall
        self.rows = []
        self.lock = threading.Lock()
        self.release_tail = threading.Event()
        self.release_held = threading.Event()
        self.held_started = threading.Event()
        self.hold_start = None
        self.close_initial_at_prefix = False
        self.close_prefix_now = threading.Event()
        self.start_primary = threading.Event()
        self.start_peer = threading.Event()

    def requests(self):
        with self.lock:
            return [r.copy() for r in self.rows]


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def _reply(self, include_body):
        o = self.server
        source = self.path.removeprefix("/")
        if source not in {"media", "peer"}:
            self.send_error(404)
            return
        entity = ETAG if source == "media" else '"myvid-sensitive-range-peer-v1"'
        requested = self.headers.get("Range")
        validator = self.headers.get("If-Range")
        start, end, status = 0, o.length - 1, 200
        if requested:
            match = re.fullmatch(r"bytes=(\d+)-(\d*)", requested)
            if not match:
                self.send_error(416)
                return
            start = int(match[1])
            if match[2]:
                end = min(end, int(match[2]))
            if start > end:
                self.send_error(416)
                return
            if not validator or validator == entity:
                status = 206
            else:
                start, end = 0, o.length - 1
        row = {"source": source, "method": self.command, "range": requested, "if_range": validator,
               "start": start, "end": end, "status": status, "sent": 0,
               "start_ns": time.monotonic_ns(), "completed": False}
        with o.lock:
            o.rows.append(row)
        try:
            self.send_response(status)
            self.send_header("Content-Length", str(end - start + 1))
            self.send_header("Accept-Ranges", "bytes")
            self.send_header("ETag", entity)
            self.send_header("Content-Type", "video/mp4")
            if status == 206:
                self.send_header("Content-Range", f"bytes {start}-{end}/{o.length}")
            self.end_headers()
            if include_body:
                if not (o.start_primary if source == "media" else o.start_peer).wait(45):
                    return
                if source == "media" and o.hold_start is not None and o.hold_start <= start < o.hold_start + MIB:
                    o.held_started.set()
                    if not o.release_held.wait(45):
                        return
                elif start >= o.prefix:
                    time.sleep(o.stall)
                for pos in range(start, end + 1, BLOCK):
                    if status == 200 and pos >= o.prefix:
                        if o.close_initial_at_prefix and source == "media":
                            o.close_prefix_now.wait(45)
                            return
                        if not o.release_tail.wait(45):
                            return
                    chunk = data_at(pos, min(BLOCK, end - pos + 1), source)
                    self.wfile.write(chunk)
                    with o.lock:
                        row["sent"] += len(chunk)
            with o.lock:
                row["completed"] = True
        except (BrokenPipeError, ConnectionResetError):
            pass

    def do_HEAD(self):
        self._reply(False)

    def do_GET(self):
        self._reply(True)


def process_usage(pid, spool):
    info = {"rss_kib": None, "rss_hwm_kib": None, "kernel_write_bytes": None,
            "spool_length_bytes": 0, "spool_allocated_bytes": 0}
    for file, names in (("status", {"VmRSS": "rss_kib", "VmHWM": "rss_hwm_kib"}),
                        ("io", {"write_bytes": "kernel_write_bytes"})):
        try:
            text = Path(f"/proc/{pid}/{file}").read_text()
        except OSError:
            continue
        for key, dest in names.items():
            match = re.search(rf"^{key}:\s+(\d+)", text, re.M)
            if match:
                info[dest] = int(match[1])
    try:
        st = spool.stat()
        info.update(spool_length_bytes=st.st_size, spool_allocated_bytes=st.st_blocks * 512)
    except FileNotFoundError:
        pass
    return info


def request(opener, url, start, length, total, source="media"):
    req = urllib.request.Request(url, headers={"Range": f"bytes={start}-{start+length-1}"})
    began = time.monotonic_ns()
    with opener.open(req, timeout=4) as res:
        expected = f"bytes {start}-{start+length-1}/{total}"
        if res.status != 206 or res.headers.get("Content-Range") != expected:
            raise AssertionError(f"wrong response status or range: {res.status}, {res.headers.get('Content-Range')}")
        first = res.read(1)
        first_ns = time.monotonic_ns()
        data = first + res.read(length)
        elapsed_ns = time.monotonic_ns() - began
    want = data_at(start, length, source)
    if data != want:
        raise AssertionError("wrong exact range bytes")
    return dict(offset=start, length=length, sha256=hashlib.sha256(data).hexdigest(),
                first_byte_ms=(first_ns-began)/1e6, response_ms=elapsed_ns/1e6,
                mib_per_second=round(length / MIB / (elapsed_ns/1e9), 2))


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--stall-ms", type=int, default=300, choices=range(25, 1001), metavar="25..1000")
    p.add_argument("--pause-ms", type=int, default=500, choices=range(100, 2001), metavar="100..2000")
    p.add_argument("--ram-budget-mib", type=int, metavar="16..128", choices=range(16,129),
                   help="Process-wide budget under test; omit for the default 128 MiB pool.")
    p.add_argument("--transport-source", type=Path, default=ROOT/"src/transport.rs",
                   help="Production transport.rs from the pinned source checkout.")
    p.add_argument("--continuous", action="store_true",
                   help="Measure the one-source contiguous window (separate from pressure/reconnect cases).")
    p.add_argument("--cold-continuous", action="store_true",
                   help="Measure pause/read-ahead after a far validated range seek.")
    p.add_argument("--close-idle", action="store_true", help="Drop the initial connection at its prefix and verify continuation.")
    p.add_argument("--ram-only", action="store_true", help="Require no spool allocation, kernel write, or repeated warm GET.")
    args = p.parse_args()
    if args.cold_continuous:
        args.continuous = True
    if args.ram_budget_mib is not None and not args.ram_only:
        p.error("--ram-budget-mib requires --ram-only")
    if args.continuous and (not args.ram_only or args.close_idle):
        p.error("--continuous requires --ram-only without --close-idle")
    transport_source = args.transport_source.resolve(strict=True)
    if transport_source.name != "transport.rs" or not transport_source.is_relative_to(ROOT):
        p.error("transport source must be a pinned local project copy")
    env = dict(os.environ)
    env.pop("MYVID_COMPRESSED_CACHE_MIB", None)
    if args.ram_budget_mib is not None:
        env["MYVID_COMPRESSED_CACHE_MIB"] = str(args.ram_budget_mib)
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    (ROOT / ".tmp").mkdir(exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="network-cache-", dir=ROOT / ".tmp"))
    print("Transport artifacts:", work, flush=True)
    harness = work / "harness.rs"
    binary = work / "harness"
    spool = work / "spool"
    # Uses the exact existing production adapter so current disk and
    # replacement RAM implementations can be measured on equal terms.
    pinned = work / "source" / "transport.rs"
    pinned.parent.mkdir()
    pinned.write_bytes(transport_source.read_bytes())
    module = transport_source.parent / "transport" / "byte_cache.rs"
    sources = {"transport.rs": hashlib.sha256(pinned.read_bytes()).hexdigest()}
    if module.is_file():
        target = pinned.parent / "transport" / "byte_cache.rs"
        target.parent.mkdir()
        content = module.read_bytes()
        target.write_bytes(content)
        sources["transport/byte_cache.rs"] = hashlib.sha256(content).hexdigest()
    stats_arm = r"""
   "primary-stats" | "peer-stats" => {
     let seat=if cmd=="primary-stats" {primary.as_ref()} else {peer.as_ref()};
     let Some(s)=seat.and_then(|n|n.cache_stats()) else {println!("busy");continue;};
     let interval=s.interval.map(|(a,b)|format!("{a}-{b}")).unwrap_or_else(||"none".into());
     println!("{} {} {} {} {} {}",s.allocated_bytes,s.limit_bytes,s.source_allocated_bytes,
              s.source_valid_bytes,s.cursor,interval);
   },
""" if args.ram_only else ""
    harness.write_text(f'''#[path={json.dumps(str(pinned))}] mod transport;
fn main() {{
 let mut a=std::env::args().skip(1);
 let origin=a.next().unwrap();
 let path=a.next().unwrap().into();
 let path:std::path::PathBuf=path;
 let mut primary=None;
 let mut peer=None;
 println!("ready");
 use std::io::BufRead;
 for line in std::io::stdin().lock().lines() {{
  let line=line.unwrap();
  let cmd=line.as_str();
  match cmd {{
   "open" => {{
     let node=transport::progressive(format!("{{origin}}/media"),path.clone()).expect("native transport startup");
     println!("{{}}",node.url);
     primary=Some(node);
   }},
   "peer" => {{
     let node=transport::progressive(format!("{{origin}}/peer"),path.with_extension("peer")).expect("peer startup");
     println!("{{}}",node.url);
     peer=Some(node);
   }},
   "release-peer" => {{ drop(peer.take()); println!("released"); }},
{stats_arm}
   "stop" => break,
   _ => panic!("unknown harness command"),
  }}
 }}
 drop(peer);
 drop(primary);
}}
''')
    subprocess.run(["rustc", "--edition=2021", "-Awarnings", "-C", "opt-level=2",
                    str(harness), "-o", str(binary)], check=True)
    budget_mib = args.ram_budget_mib or 128
    ahead_budget = budget_mib*MIB//BLOCK*3//4*BLOCK
    size, prefix = min(512, max(64, 7*budget_mib + 32)) * MIB, 4 * MIB
    origin = Origin(size, size if args.continuous and not args.cold_continuous else prefix, args.stall_ms/1000)
    origin.close_initial_at_prefix = args.close_idle
    server = threading.Thread(target=origin.serve_forever, daemon=True)
    server.start()
    report = {"origin_bytes": size, "stalled_prefix_bytes": prefix, "stall_ms": args.stall_ms,
              "pause_ms": args.pause_ms, "requested_ram_budget_mib": budget_mib if args.ram_only else None,
              "close_idle": args.close_idle, "source_sha256": sources, "harness_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
              "stages": {}, "issues": []}
    child = None
    try:
        with (work / "native.log").open("wb") as err:
            child = subprocess.Popen([str(binary), f"http://127.0.0.1:{origin.server_port}", str(spool)],
                                     stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=err, text=True, env=env)

            def receive():
                if not select.select([child.stdout], [], [], 3)[0]:
                    raise AssertionError("native adapter did not acknowledge harness command")
                return child.stdout.readline().strip()

            def command(value):
                child.stdin.write(value+"\n")
                child.stdin.flush()
                return receive()

            def checked_url(value):
                if not re.fullmatch(r"http://127\.0\.0\.1:\d+/media(?:/[1-9]\d*)?", value):
                    raise AssertionError("native adapter did not publish verified loopback route")
                return value

            def pool(actor="primary"):
                if not args.ram_only:
                    return None
                for _ in range(40):
                    values = command(f"{actor}-stats").split()
                    if values != ["busy"]:
                        break
                    time.sleep(.005)
                names = ("allocated_bytes", "limit_bytes", "source_allocated_bytes", "source_valid_bytes", "cursor")
                if len(values) != len(names) + 1:
                    raise AssertionError("invalid cache stats receipt")
                facts = dict(zip(names, map(int, values[:-1])), interval=values[-1])
                if (facts["limit_bytes"] != budget_mib*MIB or not
                    0 <= facts["source_valid_bytes"] <= facts["source_allocated_bytes"] <= facts["allocated_bytes"] <= facts["limit_bytes"]):
                    report["issues"].append(f"invalid process-wide or source cache accounting: {facts}")
                return facts

            assert receive() == "ready"
            initial = process_usage(child.pid, spool)
            report["initial"] = initial
            url = checked_url(command("open"))
            report["pool_cold"] = pool()
            if args.ram_only and report["pool_cold"]["allocated_bytes"] != 0:
                report["issues"].append("payload allocated before any origin byte")
            origin.start_primary.set()
            opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

            def phase(name, offset, length, dest=url, synthetic_source="media"):
                before = origin.requests()
                used = request(opener, dest, offset, length, size, synthetic_source)
                after = origin.requests()
                new_gets = [r for r in after[len(before):] if r["method"] == "GET"]
                owned_spool = spool if synthetic_source == "media" else spool.with_suffix(".peer")
                report["stages"][name] = dict(used, new_gets=new_gets,
                    cache=pool("primary" if synthetic_source=="media" else "peer"), **process_usage(child.pid, owned_spool))
                return new_gets

            def refetched_requested_bytes(name):
                # A verified producer may now proactively refill beyond a
                # finite local response. That is not a cache miss: only an
                # origin range overlapping the requested bytes is a refetch.
                stage=report["stages"][name]
                left,right=stage["offset"],stage["offset"]+stage["length"]
                return any(r["status"]!=206 or r["if_range"]!=(ETAG if r["source"]=="media" else '"myvid-sensitive-range-peer-v1"')
                           or (r["start"]<right and r["end"]>=left) for r in stage["new_gets"])

            if args.continuous:
                read_until = (budget_mib+16)*MIB
                start = 48*MIB if args.cold_continuous else 0
                began = time.monotonic()
                req = urllib.request.Request(url, headers={"Range":f"bytes={start}-"}) if start else url
                with opener.open(req, timeout=4) as res:
                    if res.status != (206 if start else 200) or int(res.headers["Content-Length"]) != size-start:
                        raise AssertionError("continuous playback route lost exact representation")
                    for offset in range(start, start+read_until, MIB):
                        if res.read(MIB) != data_at(offset, MIB):
                            raise AssertionError(f"wrong bytes in continuous reader at {offset}")
                    report["continuous_mib_per_second"] = round(read_until/MIB/(time.monotonic()-began),2)
                    # The adapter can deliver into the TCP receive buffer
                    # beyond userspace's consumed byte count. Use the actual
                    # delivered cursor used by the bounded read-ahead policy.
                    last_bounds = None
                    settled = 0
                    for _ in range(200):
                        stats = pool()
                        if stats["interval"] != "none":
                            left, right = map(int, stats["interval"].split("-"))
                            cursor = stats["cursor"]
                            bounds = (left,cursor,right)
                            settled = settled+1 if bounds == last_bounds else 0
                            last_bounds = bounds
                            if settled >= 12 and right-cursor >= ahead_budget-4*BLOCK:
                                break
                        time.sleep(.01)
                    left, right = map(int, stats["interval"].split("-"))
                    cursor = stats["cursor"]
                    report["continuous"] = dict(stats, consumed=read_until,
                                                behind_bytes=cursor-left, ahead_bytes=right-cursor,
                                                **process_usage(child.pid, spool))
                    if (stats["allocated_bytes"] != budget_mib*MIB or
                        not ahead_budget-4*BLOCK <= right-cursor <= ahead_budget or
                        not budget_mib*MIB-ahead_budget-4*BLOCK <= cursor-left <= budget_mib*MIB-ahead_budget+4*BLOCK):
                        report["issues"].append("contiguous history/ahead not at advertised bounded window")
                    if start:
                        if phase("cold_continuous_warm_forward", cursor+BLOCK, BLOCK):
                            report["issues"].append("prefetched future range reopened after cold seek")
                        if any(r["method"]=="GET" and r["range"] is None and r["sent"]>prefix
                               for r in origin.requests()):
                            report["issues"].append("cold range consumed original skipped prefix")
                    warm = phase("continuous_warm_backward", left+BLOCK, BLOCK)
                    if warm:
                        report["issues"].append("oldest retained continuous history reopened")
                    cold = phase("continuous_cold_backward", max(0,left-2*BLOCK), BLOCK)
                    if not cold or any(r["status"]!=206 or r["if_range"]!=ETAG for r in cold):
                        report["issues"].append("expired continuous history was not validated and refetched")
                if (report["continuous"]["kernel_write_bytes"]!=0 or report["continuous"]["spool_allocated_bytes"]
                    or any(v["kernel_write_bytes"]!=0 or v["spool_allocated_bytes"] for v in report["stages"].values())):
                    report["issues"].append("continuous RAM-only phase wrote disk")
                child.stdin.close()
                if child.wait(timeout=4) != 0:
                    report["issues"].append("native adapter did not close after continuous test")
                print(json.dumps(report), flush=True)
                return int(bool(report["issues"]))

            phase("initial_prefix", 0, 2 * MIB)
            time.sleep(args.pause_ms/1000)
            report["paused"] = process_usage(child.pid, spool)
            if args.close_idle:
                origin.close_prefix_now.set()
                phase("resume_reconnect", prefix, BLOCK)
                if not any(r["source"] == "media" and r["method"] == "GET" and r["status"] == 206
                           and r["start"] == prefix and r["if_range"] == ETAG for r in origin.requests()):
                    report["issues"].append("post-pause reconnect lacked exact continuous validator")
            if phase("resume_warm_continuation", 2 * MIB, BLOCK):
                report["issues"].append("warm continuation contacted upstream")
            # After reconnect the delivered cursor may lie just beyond the
            # four-MiB history in a 16-MiB override. Test inside that history.
            if phase("warm_backward", MIB+193, 2*BLOCK+17):
                report["issues"].append("cached backward seek contacted upstream")
            far = 48 * MIB + 113
            misses = phase("cold_far", far, 2*BLOCK+19)
            if (len(misses) != 1 or misses[0]["if_range"] != ETAG
                    or misses[0]["status"] != 206 or misses[0]["start"] > far
                    or far-misses[0]["start"] >= MIB):
                report["issues"].append("cold miss did not use one verified nearby origin range")
            phase("warm_far", far+19, BLOCK+7)
            continuation = phase("warm_far_crosses_cache_end", far+2*BLOCK-16, 2*BLOCK)
            previous=report["stages"]["warm_far"]["cache"]["interval"]
            prior_end=int(previous.split("-")[1]) if previous!="none" else far+2*BLOCK+19
            if any(r["status"]!=206 or r["if_range"]!=ETAG or r["start"]<prior_end for r in continuation):
                report["issues"].append("warm sparse refill refetched previously retained bytes or lost its validator")
            # Recover immediately from a deliberately abandoned cold request.
            origin.hold_start = size - 8*MIB
            try:
                with concurrent.futures.ThreadPoolExecutor(max_workers=1) as worker:
                    pending = worker.submit(request, opener, url, origin.hold_start+17, BLOCK, size)
                    try:
                        if not origin.held_started.wait(2):
                            report["issues"].append("could not observe the superseded upstream stall")
                        else:
                            phase("latest_after_stall", size - 4*MIB + 23, BLOCK)
                            if origin.release_held.is_set():
                                report["issues"].append("new request waited until old origin reopened")
                            try:
                                pending.result(timeout=1.5)
                            except (OSError, AssertionError, http.client.IncompleteRead) as error:
                                report["canceled_request"] = type(error).__name__
                                if isinstance(error, TimeoutError):
                                    report["issues"].append("superseded reader did not retire promptly")
                                elif isinstance(error, http.client.IncompleteRead) and error.partial:
                                    report["issues"].append("superseded reader exposed stale origin bytes")
                            else:
                                report["issues"].append("superseded cold range remained readable")
                    finally:
                        origin.release_held.set()
            finally:
                origin.hold_start = None
            if args.ram_only:
                # Fill over the planned 8 MiB RAM payload budget with disjoint
                # ranges; no assumption about which earlier page is evicted.
                transfer = min(4, max(2, budget_mib // 12))*MIB
                slabs = (budget_mib*MIB)//transfer+3
                starts = [(12*MIB + i*2*transfer + 113) for i in range(slabs)]
                assert starts[-1] + transfer < size
                for i, start in enumerate(starts):
                    new = phase(f"pressure_{i+1}", start, transfer)
                    # During --close-idle the exact validated continuation may
                    # already have prefetched a pressure range. Hits need no GET.
                    if any(r["status"] != 206 or r["if_range"] != ETAG for r in new):
                        report["issues"].append("pressure miss lacked exact origin validator")
                phase("pressure_warm_latest", starts[-1]+BLOCK, BLOCK)
                if refetched_requested_bytes("pressure_warm_latest"):
                    report["issues"].append("latest pressure range not retained")
                evicted = False
                for i, start in enumerate(starts[:3]):
                    new = phase(f"pressure_revisit_{i+1}", start, BLOCK)
                    if new and refetched_requested_bytes(f"pressure_revisit_{i+1}"):
                        if any(r["status"] != 206 or r["if_range"] != ETAG for r in new):
                            report["issues"].append("evicted data was not refetched from the verified validator")
                        evicted = True
                        break
                if not evicted:
                    report["issues"].append("did not observe a validated old-range miss after pressure")
                if any(stage["spool_allocated_bytes"] or stage["spool_length_bytes"]
                       for stage in [initial, report["paused"], *report["stages"].values()]):
                    report["issues"].append("RAM-only cache wrote a spool")
                writes = [stage["kernel_write_bytes"] for stage in report["stages"].values()]
                if initial["kernel_write_bytes"] != 0 or any(w != 0 for w in writes):
                    report["issues"].append("RAM-only no-disk-write claim unverified")
                if refetched_requested_bytes("warm_far"):
                    report["issues"].append("recent remote seek span not retained")
            if args.ram_only:
                peer = checked_url(command("peer"))
                report["peer_cold_pool"] = pool("peer")
                if report["peer_cold_pool"]["source_allocated_bytes"] != 0:
                    report["issues"].append("second source allocated before its first origin byte")
                origin.start_peer.set()
                # Same numeric range, distinct representations, one process.
                peer_before = pool()
                phase("peer_prefix", 0, 2*BLOCK, peer, "peer")
                assert phase("peer_cold", far, 2*BLOCK, peer, "peer")
                phase("peer_warm", far+47, BLOCK, peer, "peer")
                if refetched_requested_bytes("peer_warm"):
                    report["issues"].append("peer cache unexpectedly refetched requested bytes")
                # Each source receipt takes a separate pool lock. Bracket the
                # primary snapshot while the peer's background writer settles.
                coherent = False
                for _ in range(50):
                    peer_before_sample = pool("peer")
                    primary_stats, peer_stats = pool(), pool("peer")
                    a, b = primary_stats["source_allocated_bytes"], peer_stats["source_allocated_bytes"]
                    total = peer_stats["allocated_bytes"]
                    if (peer_before_sample["source_allocated_bytes"] == b
                            and peer_before_sample["allocated_bytes"] == primary_stats["allocated_bytes"] == total
                            and a > 0 and b > 0 and a+b == total):
                        coherent = True
                        break
                    time.sleep(.01)
                report["two_sources"] = dict(primary=primary_stats, peer=peer_stats,
                    primary_before_peer=peer_before, coherent=coherent)
                if not coherent:
                    report["issues"].append("could not prove both sources share one global cache accounting snapshot")
                report["peer_release"] = command("release-peer")
                report["after_peer_release"] = pool()
                if report["peer_release"] != "released":
                    report["issues"].append("no peer release receipt")
                if any(stage["kernel_write_bytes"] != 0 or stage["spool_allocated_bytes"] or stage["spool_length_bytes"]
                       for name, stage in report["stages"].items() if name.startswith("peer")):
                    report["issues"].append("peer used disk")
            child.stdin.close()
            if child.wait(timeout=4) != 0:
                report["issues"].append("native adapter exited unsuccessfully")
    finally:
        origin.release_tail.set()
        origin.release_held.set()
        origin.close_prefix_now.set()
        origin.start_primary.set()
        origin.start_peer.set()
        origin.shutdown()
        origin.server_close()
        if child is not None and child.poll() is None:
            child.terminate()
            child.wait(timeout=4)
        report["origin_requests"] = origin.requests()
        (work / "results.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report), flush=True)
    return int(bool(report["issues"]))


if __name__ == "__main__":
    raise SystemExit(main())
