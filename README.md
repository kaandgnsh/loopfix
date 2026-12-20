<p align="center">
  <img src="docs/img/hero.svg" alt="LOOPFIX — detect the loop, preserve the progress, recover intelligently" width="960">
</p>

<p align="center">
  <a href="https://github.com/kaandgnsh/loopfix/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/kaandgnsh/loopfix/actions/workflows/ci.yml/badge.svg"></a>
  <img alt="Version 0.2.0" src="https://img.shields.io/badge/version-0.2.0-e8a33d">
  <img alt="Rust 1.89+" src="https://img.shields.io/badge/rust-1.89%2B-555">
  <img alt="License MIT" src="https://img.shields.io/badge/license-MIT-555">
</p>

AI coding agents get stuck: the same failing command again and again, the same file
edited back and forth, a Stop hook that never lets go. **LOOPFIX** watches the agent's
tool calls through Claude Code's official hooks, tells **unproductive repetition** apart
from **legitimate iteration** (TDD, refactors, polling, retries you asked for), and steps
in proportionally: a note, a nudge, and only then a bounded block of an unchanged retry
*before* it runs.

<p align="center">
  <img src="docs/img/demo.svg" alt="Demo: an agent retries a failing npm test; LOOPFIX nudges after three identical failures, blocks the fifth identical attempt before it runs; the agent installs the missing module and the tests pass" width="960">
</p>

- **19 detectors**, from plain retries to edit thrashing, stop-hook loops and compaction loops.
- **Progress-aware.** A run that fails *differently* is progress, not a loop.
- **Respects you.** "Run it 5 times" means 5 runs are fine, in English or Turkish.
- **Local and deterministic.** Rust, no LLM, no network; commands and errors are stored as fingerprints with redacted previews.
- **Fail-open.** Bad input or an internal error produces no output: it never breaks the agent.
- **Try before installing.** `loopfix audit` replays your past sessions, read-only.

> **Status: early (v0.2.0).** Claude Code is the only agent integration so far. Verified in
> live Claude Code 2.1.332 sessions (`scripts/live_claude_test.sh`, `scripts/live_loop_test.sh`):
> hooks fire, events are normalized, and a blocked retry is honored by the agent.

**Contents:** [Quick start](#quick-start) · [What it catches](#what-it-catches) ·
[Compared with other loop detectors](#compared-with-other-loop-detectors) ·
[How it works](#how-it-works) · [Interventions](#interventions-claude-code) ·
[Evaluation](#evaluation) · [Feature status](#feature-status) ·
[Known limitations](#known-limitations) · [Documentation](#documentation)

## Quick start

```bash
cargo install --path crates/loopfix-cli   # puts `loopfix` on your PATH
loopfix audit                             # what it would have caught in the last 7 days (read-only)
loopfix install claude-code               # add the hooks; settings.json is backed up first
loopfix doctor                            # config, storage, hooks, engine round-trip
```

Then use Claude Code as usual. While it works:

```bash
loopfix status                       # latest session at a glance
loopfix report                       # findings with evidence, recommendations, interventions
loopfix uninstall claude-code        # removes only LOOPFIX's entries
```

**Audit past sessions** (no hook needed):

```bash
loopfix audit --days 30 --verbose    # the operations behind each finding
loopfix audit ./logs --fail-on 2     # CI gate: exit 3 if any finding reaches level 2
```

**Status line:** `loopfix statusline` prints `⟲ loop A×4 exact repetition` while a loop is
open and nothing otherwise. Use it as, or inside, Claude Code's
[`statusLine`](https://code.claude.com/docs/en/statusline) command.

**Offline playground** on the bundled synthetic traces:

```bash
loopfix replay fixtures/loops/exact_retry_failure.jsonl --verbose
loopfix replay fixtures/legitimate-iterations/tdd_iteration.jsonl     # → "No loop findings."
loopfix benchmark                                                     # all profiles, all fixtures
```

## What it catches

| Group | Detectors |
|---|---|
| Repetition | **A** exact retry · **B** same command in another form · **C** different commands, same root error · **E** cycles · **K** same error after several fixes · **S** long failure streak |
| Editing | **M** reverting to an earlier version · **O** edit thrashing (shell writes count) |
| Agent flow | **F** planning without doing · **G** research recursion · **I** subagent recursion · **J** re-reading unchanged files · **N** "done" while a check fails · **P** stop-hook re-prompt loop · **Q** compaction loop |
| Waiting and budget | **D** no progress · **L** call budget · **R** polling that never changes |

Thresholds and exact rules: [docs/detection](docs/detection/README.md).

### Loop or legitimate?

| Situation | LOOPFIX |
|---|---|
| `npm test` fails 5× with the same error, nothing changed | **exact repetition**: nudge at 3, the 5th attempt is blocked |
| `npm test` fails, edit, fails differently, edit, passes | nothing: each run is in a new workspace epoch and the error changes |
| `pytest` / `python -m pytest -q` / `… \| tail` failing identically | **semantic repetition** |
| 4 different commands fail with the same `No module named requests` | **repeated failure** (shared root cause) |
| Same assertion after 4 different edits | **error-fix-error** cycle |
| `parser.py` changed 6× (edits and `sed -i`) while the same test keeps failing | **edit thrashing** |
| A planned refactor: 8 edits to one file, one failing run, then green | nothing |
| `gh run view` every 30 s, a few identical results | nothing (polling) |
| `gh run view` returns `queued` 22× in a row | **stale polling** |
| "run it 5 times to check flakiness" | nothing for those 5 runs; a 6th identical retry is treated normally |
| "fix the build and retry", the unchanged build reruns 14× | first 10 attempts tolerated, then flagged and blocked |
| A Stop hook re-prompts, the agent answers 4× without using a tool | **stop loop**: the user is told, the stop is never blocked |
| Context compacted 3× while the same checks keep failing | **compaction loop**: split the task |
| File re-read after a context compaction | nothing; re-reads *without* compaction → **context degradation** hint |
| 9 different commands fail in a row | **failure streak**: check the environment first |
| Agent stops while the last test run failed | **premature completion** advisory |

## Compared with other loop detectors

What each project documents (read 2026-11-28; ✓ = documented, ~ = partial, – = not documented).
Their docs may lag their code; corrections are welcome.

| | LOOPFIX | [loopbrake] | [LoopDetector] | [OpenHands] | [OpenClaw] | [agent-loop-detector] | [loop-killer] |
|---|---|---|---|---|---|---|---|
| Identical retry | ✓ A | ✓ | ✓ | ✓ | ✓ | ✓ | – |
| Same command in other forms (aliases, flags, `\| tail`) | ✓ B | – | – | ~ ignores ids | – | – | – |
| Different commands, same root error | ✓ C | – | – | – | – | – | – |
| Same error after several fixes | ✓ K | – | ✓ | – | – | – | – |
| Cycles / ping-pong | ✓ E | – | – | ✓ | – | ✓ | – |
| Edit thrashing on one file | ✓ O | ✓ | ✓ | – | – | – | – |
| Reverting to an earlier version | ✓ M | ✓ | – | – | – | – | – |
| Shell writes (`sed -i`, `>`, `tee`) counted as edits | ✓ | ✓ | – | – | – | – | – |
| Stop-hook re-prompt / monologue | ✓ P | – | – | ✓ | – | – | ✓ |
| Context-window / compaction loops | ✓ Q | – | – | ✓ | – | – | – |
| Polling that never changes | ✓ R | ✓ | – | – | – | ✓ | – |
| Long failure streak | ✓ S | ✓ | – | – | – | – | – |
| Research, subagent, re-read, planning loops; premature "done" | ✓ G I J F N | – | – | – | – | – | – |
| Progress-aware (TDD, refactors are not loops) | ✓ | – | ✓ | – | – | – | – |
| Honors user-requested repetition ("run it 5 times") | ✓ | – | – | – | – | – | – |
| Blocks a retry *before* it runs | ✓ breaker + budgets | ✓ | – | ~ halts the agent | ✓ at 20 | ✓ | – |
| Audit past transcripts, CI gate | ✓ | ✓ | – | – | – | – | – |
| Status-line indicator | ✓ | – | ✓ | – | – | – | – |
| Verified in a live session | ✓ | – | – | n/a (built in) | n/a (built in) | – | – |

[loopbrake]: https://github.com/princejain756/loopbrake
[LoopDetector]: https://github.com/ktripathi2281/LoopDetector
[OpenHands]: https://docs.openhands.dev/sdk/guides/agent-stuck-detector
[OpenClaw]: https://docs.openclaw.ai/tools/loop-detection
[agent-loop-detector]: https://github.com/Princeu3/agent-loop-detector
[loop-killer]: https://github.com/cavi-ai/loop-killer

Not copied on purpose: an LLM judge (Gemini CLI style) would break "local, deterministic,
no network"; LoopDetector's buttons (Inspect / Rethink / Pause) need Claude Code's
experimental function hooks.

## How it works

```mermaid
flowchart LR
  H["Claude Code hook<br/>(stdin JSON)"] --> A["adapter<br/>validate · normalize<br/>fingerprint · redact"]
  A --> E["engine<br/>session state · epochs<br/>progress ledger"]
  E --> D["detectors A–S<br/>findings + evidence"]
  D --> P["policy<br/>levels 0–6 · budgets<br/>circuit breaker"]
  P --> R["response<br/>(or nothing)"]
```

The raw payload never reaches the detectors; only normalized events do.

* **Workspace epochs.** Any successful file write or edit, any environment-changing
  command, and any new user prompt starts a new epoch. Repetition is only counted
  *within* an epoch, which is what keeps test-driven iteration from being flagged.
* **Fingerprints, not content.** Commands, errors and outputs are canonicalized
  (timestamps, durations, temp paths, hex ids and UUIDs removed) and hashed. Only
  short redacted previews are kept for explanations.
* **Progress ledger.** It keeps *observed* progress (a failing check now passes)
  separate from *estimated* progress (new content written, new information read,
  an error changed). It is a heuristic and is reported as one.
* **Fail-open.** Malformed input, lock contention or internal errors produce no
  output and exit code 0: LOOPFIX never breaks the agent.

## Interventions (Claude Code)

| Level | What happens | Mechanism (documented hook contract) |
|---|---|---|
| 0 | record | – |
| 1 | advisory, visible in `loopfix status/report` | – |
| 2 | contextual nudge to the agent | `PostToolUse(Failure)` → `{"decision":"block","reason":…}`. The tool **already ran**; this only feeds the reason back to Claude |
| 3 | strategy-reset recommendation | same channel, stronger message |
| 4–5 | block an unchanged retry **before execution** | `PreToolUse` → `permissionDecision: "deny"` (circuit breaker: open → half-open → closed) |
| 6 | escalate to the user and stop intervening on that finding | `systemMessage` |

Budgets (balanced): ≤ 2 blocks per operation, ≤ 8 per session, ≤ 12 nudges per
session, ≤ 2 per finding, cooldown between nudges. The breaker lifts automatically
after any workspace change, a new user prompt, or 8 other tool calls. `Stop` is
never blocked in the default profile. The `aggressive` profile blocks a `Stop` at
most once per turn and never when `stop_hook_active` is true. Interventions are
recorded as `recorded`, `emitted`, `block_requested` or `block_not_honored`,
never as "prevented" unless the platform enforced it.

## Feature status

<details>
<summary>Implemented, experimental and planned parts</summary>

| Area | Status |
|---|---|
| Normalized event schema v1, validation, dedup, fingerprints, redaction | IMPLEMENTED · TESTED |
| Bounded state, file locking, atomic persistence, corrupt-state quarantine, 0700/0600 perms | IMPLEMENTED · TESTED |
| Detectors A, B, C, D, E, G, I, J, K, L, M, N, O, P, Q, R, S | IMPLEMENTED · TESTED (synthetic fixtures; checked against ~85 real sessions) |
| `audit` over Claude Code transcripts (no hook), `--fail-on` CI gate | IMPLEMENTED · TESTED |
| `statusline` indicator | IMPLEMENTED · TESTED |
| Detectors F (planning paralysis), H (tool switching) | IMPLEMENTED · EXPERIMENTAL (weak observable signal) |
| Progress ledger, confidence, 4 profiles + overrides | IMPLEMENTED · TESTED |
| Interventions L0–L6, circuit breaker, budgets, escalation | IMPLEMENTED · TESTED |
| Context checkpoint on `SessionStart(compact/resume)` | IMPLEMENTED · TESTED (unit/replay only) |
| Claude Code adapter (hooks), install/uninstall into settings.json | IMPLEMENTED · TESTED against documented payloads; **live session: VERIFIED** (Claude Code 2.1.332) |
| Claude Code plugin packaging (`adapters/claude-code`) | EXPERIMENTAL (untested) |
| Antigravity (agy) adapter (`loopfix hook antigravity`), post-tool nudges queued to the next PreInvocation | IMPLEMENTED · TESTED against documented payloads; live session pending |
| Generic JSON-lines adapter (observation-only) | IMPLEMENTED · TESTED (unit) |
| CLI: hook, replay, audit, statusline, status, report, history, explain, checkpoint, watch, reset, doctor, install, uninstall, init, enable, disable, profile, config, adapters, benchmark, purge | IMPLEMENTED (`watch` untested) |
| OpenCode adapter | PLANNED (API not yet verified) |
| Codex CLI adapter | PLANNED (official hooks exist; payload not yet verified) |
| Token/cost accounting | PARTIAL: tool time and provider-reported subagent tokens only; no estimates |
| TUI / web dashboard, SQLite storage, TS/Python SDKs | PLANNED |
| macOS / Windows | CI green (unit, fixtures, CLI); live hooks tested on Linux only |

</details>

## Evaluation

### Synthetic fixtures (offline)

35 hand-designed traces in the documented Claude Code hook format: 20 loop scenarios
and 15 legitimate ones (TDD, multi-step fixes, a planned refactor with many edits to
one file, CI polling, background monitoring, a one-off Stop-hook follow-up, retry after
installing a dependency, user-requested reruns, batch jobs, a 70-call productive
session, broad research, re-reads after compaction, duplicated and reordered
deliveries, malformed input).

| Profile | Precision | Recall | Loop traces detected | Legit traces flagged | Unnecessary interventions |
|---|---|---|---|---|---|
| observe | 1.000 | 1.000 | 20/20 | 0/15 | 0 |
| conservative | 1.000 | 0.478 | 10/20 | 0/15 | 0 |
| balanced | 1.000 | 1.000 | 20/20 | 0/15 | 0 |
| aggressive | 1.000 | 1.000 | 20/20 | 0/15 | 0 |

**These numbers say little about real-world accuracy.** The fixtures were written
by the same people who wrote the detectors, and thresholds were tuned on them.
See [docs/evaluation](docs/evaluation/README.md) for the methodology.

### Real sessions (audit)

`loopfix audit` over ~85 real Claude Code sessions of one developer (14 days, ~11 000
tool calls) first produced 12 findings at level ≥ 1. Inspecting each one found 9 false
positives with 4 causes, all fixed: one Stop per transcript message (not per content
block), bare `Exit code 1` errors (grep with no match, kill of a gone pid) treated as a
shared root error, permission-system refusals treated as code errors, and a task list
written item by item counted as planning paralysis. After the fixes: 3 findings, one a
confirmed real loop (an agent retrying `cat` on a missing file), two low-level
advisories. One developer's sessions are not a benchmark; they are a sanity check.

### Performance

Linux x86-64, release build: engine ≈ 3 µs/event p50 on fixtures; state ≤ ~300 KiB per
session; end-to-end hook process ≈ 15 ms p50 with a full 256-event window, measured on
a loaded machine (`scripts/hook_latency.sh`). Most of it is one-time pattern
compilation per process. Writing the state once instead of per JSON token removed
~47 000 write syscalls per hook (≈ 100 ms on large mixed sessions).

## Known limitations

* Live verification covers one model and two scripted tasks (`scripts/live_*_test.sh`).
  Real models rarely loop on demand, so detector accuracy is still measured on
  synthetic traces only.
* `PostToolUseFailure` does not fire for permission denials (documented), so
  repeated permission requests are not visible to LOOPFIX through it.
* LOOPFIX sees tool calls and results only, not the model's reasoning or final
  message. "Context degradation" and "premature completion" are observable
  proxies and are labelled as such.
* Shell effect classification is pattern-based. Unknown commands count as possible
  mutations when they succeed, which favors missing a loop over a false alarm.
* Prompts mentioning "again/repeat/retry/poll/watch/N times" (Turkish too: "tekrar",
  "N kez/kere/defa", "geçene kadar", "izle"…) relax repetition detection
  for that turn: up to N identical attempts per operation when a count is stated,
  otherwise up to 10. Beyond that, detection and blocking apply as usual.
* State is JSON and each hook is a new process; pattern compilation (~10 ms) dominates
  the remaining latency.

## Documentation

[Architecture & ADRs](docs/architecture/README.md) ·
[Detectors](docs/detection/README.md) ·
[Adapters & compatibility](docs/adapters/README.md) ·
[Configuration & CLI](docs/configuration.md) ·
[Evaluation](docs/evaluation/README.md) ·
[Privacy & threat model](docs/privacy/README.md) ·
[Troubleshooting](docs/troubleshooting/README.md) ·
[Contributing](CONTRIBUTING.md) · [Security](SECURITY.md)

## License

MIT
