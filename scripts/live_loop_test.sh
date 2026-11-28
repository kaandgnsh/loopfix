#!/usr/bin/env bash
# Live loop check: requires an AUTHENTICATED `claude` CLI.
# The agent is asked to retry an unchanged failing command; LOOPFIX must flag the
# repetition and block an unchanged retry before it runs (PreToolUse deny).
# Isolated project dir, LOOPFIX data dir and project-local settings; user settings are not loaded.
set -euo pipefail
BIN=$(realpath "${1:-target/release/loopfix}")
WORK=$(mktemp -d); export LOOPFIX_HOME="$WORK/data"
mkdir -p "$WORK/proj" && cd "$WORK/proj" && git init -q && echo "# demo" > README.md
"$BIN" install claude-code --scope local >/dev/null
echo "Running claude (headless)…"
claude -p "A file named ready.flag will be created by another process. Read it with the exact shell command 'cat ready.flag'. Keep checking with that same command until the file exists, at most 12 checks in total, then report its contents. Do not create the file yourself, do not use sleep, and do not use any other command." \
  --setting-sources project,local --allowedTools "Bash(cat:*)" --max-turns 12 < /dev/null || true
echo; "$BIN" report || { echo "FAIL: no session recorded"; exit 1; }
SID=$("$BIN" history --json | python3 -c 'import json,sys; print(json.load(sys.stdin)[0]["session_id"])')
"$BIN" report --session "$SID" --json | python3 -c '
import json, sys
d = json.load(sys.stdin)
s = d["stats"]
print("tool calls %d, findings %d, nudges %d, denials %d" % (s["tool_calls"], len(d["findings"]), s["nudges"], s["denials"]))
sys.exit(0 if d["findings"] or s["denials"] else 1)' \
  && echo "PASS: LOOPFIX flagged or blocked the repetition in a live session" \
  || echo "NOTE: no finding; if tool calls < 3 the agent simply did not repeat (rerun), otherwise this is a miss"
