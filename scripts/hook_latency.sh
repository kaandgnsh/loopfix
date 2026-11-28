#!/usr/bin/env bash
# Measure end-to-end hook latency (process spawn + config load + lock + state load/save)
# by piping N synthetic payloads through the release binary. Prints p50/p95/max in ms.
set -euo pipefail
BIN=${1:-target/release/loopfix}; N=${2:-200}
export LOOPFIX_HOME=$(mktemp -d)
python3 - "$BIN" "$N" <<'PY'
import json, subprocess, sys, time
bin_, n = sys.argv[1], int(sys.argv[2])
lat = []
for i in range(n):
    p = {"session_id": "lat", "cwd": "/w", "hook_event_name": "PostToolUseFailure" if i % 2 else "PostToolUse",
         "tool_name": "Bash", "tool_input": {"command": f"step {i % 9}"}, "tool_use_id": f"t{i}",
         "error": "Exit code 1\nerror: x", "tool_response": {"stdout": f"o{i}"}}
    t = time.perf_counter(); subprocess.run([bin_, "hook", "claude-code"], input=json.dumps(p).encode(), capture_output=True, check=True)
    lat.append((time.perf_counter() - t) * 1000)
lat.sort()
print(f"hook end-to-end over {n} events: p50 {lat[n//2]:.2f} ms  p95 {lat[int(n*.95)]:.2f} ms  max {lat[-1]:.2f} ms")
PY
du -sh "$LOOPFIX_HOME" | awk '{print "storage after run: "$1}'
rm -rf "$LOOPFIX_HOME"
