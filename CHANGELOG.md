# Changelog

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
