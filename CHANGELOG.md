# Changelog

## 0.2.0 — 2026-11-28

- Five new detectors: O edit_thrashing, P stop_loop, Q compaction_loop, R stale_polling,
  S failure_streak (19 in total). Shell writes (`>`, `>>`, `tee`, `sed -i`, `perl -i`) are
  file mutations of their target, so edits that bypass the edit tools are seen.
- `loopfix audit`: run every detector over past Claude Code transcripts without a hook;
  `--verbose`, `--json`, `--fail-on` (CI gate).
- `loopfix statusline`: one-line loop indicator for the Claude Code status line.
- Real-session calibration (~85 sessions) removed four false-positive sources: bare exit
  codes and permission-system refusals (new error class `tool_denied`) are scoped to their
  operation; task lists written item by item are one planning act.
- Hook latency ~32 ms → ~15 ms p50; ~100 ms → ~15 ms on large mixed sessions (state
  written once instead of per JSON token; ASCII byte regexes; error classes as one set).
- README: comparison with other loop detectors.

## 0.1.1 — 2026-11-28

- Turkish repetition requests are recognized ("tekrar dene", "5 kez çalıştır",
  "geçene kadar", "izle"), including the requested count.
- A repetition request in the user prompt no longer disables repetition detection for the
  whole turn. It covers the stated number of identical attempts per operation ("run it 5
  times"), or 10 if no count is stated ("fix it and retry"); after that, detection and the
  circuit breaker apply as usual. New fixture `loops/retry_beyond_request.jsonl`.
- Live verification against Claude Code 2.1.332: `scripts/live_loop_test.sh` shows a nudge
  at the 3rd identical failure and a block before the 5th that the agent honors.
- `scripts/live_claude_test.sh` and `scripts/live_loop_test.sh` load only project/local
  settings where needed so user hooks do not interfere.

## 0.1.0 — 2026-11-24

- First release: 14 detectors, Claude Code hook adapter, generic JSON adapter, offline
  replay and benchmark on synthetic traces.
