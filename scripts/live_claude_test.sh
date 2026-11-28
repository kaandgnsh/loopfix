#!/usr/bin/env bash
# Live M2 acceptance check: requires an AUTHENTICATED `claude` CLI.
# Uses an isolated project dir, LOOPFIX data dir and project-local settings; does not touch ~/.claude.
set -euo pipefail
BIN=$(realpath "${1:-target/release/loopfix}")
WORK=$(mktemp -d); export LOOPFIX_HOME="$WORK/data"
mkdir -p "$WORK/proj" && cd "$WORK/proj" && git init -q && echo "# demo" > README.md
"$BIN" install claude-code --scope local >/dev/null
echo "Running claude (headless)…"
claude -p "Run the shell command 'ls', then read README.md, then reply DONE." \
  --setting-sources project,local --allowedTools "Bash(ls:*)" "Read" --max-turns 5 < /dev/null || true
echo; "$BIN" history
"$BIN" report || { echo "FAIL: no session recorded — hooks did not fire"; exit 1; }
SID=$("$BIN" history --json | python3 -c 'import json,sys; print(json.load(sys.stdin)[0]["session_id"])')
grep -q '"event_type":"post_tool_use"' "$LOOPFIX_HOME/sessions/$SID/events.jsonl" \
  && echo "PASS: real Claude Code tool events were captured and normalized ($LOOPFIX_HOME/sessions/$SID/events.jsonl)" \
  || { echo "FAIL: no PostToolUse events captured"; exit 1; }
