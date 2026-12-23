#!/usr/bin/env bash
# Test-only allocation probe for real local/HTTP actor publications, with
# identical packed-reader cadence in both runs. Run in a quiet CPU lane.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p .tmp
log="${1:-.tmp/producer-$(date +%s).log}"
export MYVID_TEST_SNAPSHOT_PRODUCER=1 MYVID_HWDEC=software CUDA_VISIBLE_DEVICES=-1 LIBVA_DRIVER_NAME=invalid
tests/sandbox.sh offscreen cargo test --release --locked --offline --lib controller_tests::active_snapshot_producer_allocations -- --exact --ignored --nocapture --test-threads=1 2>&1 | tee "$log"
python - "$log" <<'PYS'
import json, sys
rows=[]
for line in open(sys.argv[1]):
    if "SNAPSHOT_PRODUCER " in line:
        rows.append(json.loads(line.split("SNAPSHOT_PRODUCER ",1)[1]))
assert len(rows)==2 and {r["source"] for r in rows}=={"local","ram"},rows
for r in rows:
    n=r["samples"]
    assert n>=70 and r["properties"]>=n*20,r
    totals=[sum(r[key][i] for key in ("snapshot","cache","swap_retire")) for i in range(3)]
    print(f'{r["source"]}: {n} publications; {r["properties"]/n:.2f} properties/tick; '
          f'alloc/realloc/free={tuple(round(v/n,2) for v in totals)}/tick; '
          f'CPU avg/p50/p95 us={sum(r["cpu_ns"])/n/1000:.2f}/{r["cpu_p50_p95_ns"][0]/1000:.2f}/{r["cpu_p50_p95_ns"][1]/1000:.2f}; '
          f'wall p50/p95 us={tuple(round(v/1000,2) for v in r["wall_p50_p95_ns"])}')
PYS
