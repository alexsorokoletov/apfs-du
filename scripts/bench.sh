#!/bin/bash
# Compares chonkmap with du, GNU du, dust and dua on one directory (warm cache).
# Usage: scripts/bench.sh DIR [RUNS]
# The runs are interleaved (one of each tool per round) and the best wall time is kept,
# because the kernel cache state changes between runs.
# Keep DIR below about 300k entries on a machine that is in use: a large scan loads the
# kernel file-system locks for all programs. Needs: dust, dua (brew install dust dua-cli).
set -euo pipefail
DIR="${1:?usage: bench.sh DIR [RUNS]}"; RUNS="${2:-5}"
cd "$(dirname "$0")/.."
cargo build --release -q
mkdir -p bench-results
python3 - "$PWD/target/release/chonkmap" "$DIR" "$RUNS" <<'PY' | tee "bench-results/bench-$(date +%Y%m%d-%H%M%S).txt"
import json, os, shutil, subprocess, sys, time
b, d, runs = sys.argv[1], sys.argv[2], int(sys.argv[3])
tools = [("chonkmap (2 threads, default)", [b, "scan", d, "--no-cache"]), ("chonkmap --threads 1", [b, "scan", d, "--no-cache", "--threads", "1"]),
         ("chonkmap --threads 4", [b, "scan", d, "--no-cache", "--threads", "4"]), ("du -sk", ["du", "-sk", d]), ("GNU du -sk", ["gdu", "-sk", d]),
         ("dust", ["dust", "-d", "1", "-n", "10", d]), ("dua", ["dua", d])]
tools = [t for t in tools if shutil.which(t[1][0])]
def run(cmd):
    t0 = time.perf_counter()
    p = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    _, _, ru = os.wait4(p.pid, 0)
    return time.perf_counter() - t0, ru.ru_utime + ru.ru_stime, ru.ru_maxrss / 2**20
entries = json.loads(subprocess.run([b, "scan", d, "--no-cache"], capture_output=True).stdout)["scan"]["entries"]
best = {}
for _ in range(runs):
    for name, cmd in tools:
        r = run(cmd)
        if name not in best or r[0] < best[name][0]: best[name] = r
print(f"entries: {entries}   runs: {runs} (best wall time of interleaved runs)")
for name, _ in tools:
    w, c, m = best[name]
    print(f"{name:30s} wall {w:6.2f} s   cpu {c:6.2f} s   max RSS {m:6.1f} MB   {entries / w / 1000:7.0f}k entries/s")
PY
