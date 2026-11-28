# Architecture

```
crates/
  loopfix-core/            provider-independent library
    event.rs               normalized event contract (schema v1) + validation
    text.rs                canonicalization, fingerprints, error classes, redaction, shell analysis
    adapters.rs            claude-code + generic adapters (normalize / render), capability matrix
    state.rs               bounded SessionState, findings, interventions, breakers, progress ledger
    detect.rs              detectors A–S (pure functions over state + newest event)
    engine.rs              ingest → epochs/progress → detect → policy/breaker → actions
    policy.rs              profiles, config precedence, action vocabulary
    recovery.rs            diagnostic suggestions per error class
    report.rs              reports, explanations, context checkpoint
    store.rs               local persistence (lock, atomic write, rotation, purge)
    install.rs             Claude Code settings.json merge/unmerge
    replay.rs              offline replay + benchmark harness
    transcript.rs          Claude Code transcripts → hook payloads (for `audit`)
  loopfix-cli/             `loopfix` binary (hook entry point + commands)
adapters/claude-code/      plugin packaging (experimental)
fixtures/                  SYNTHETIC labeled traces + labels.json
scripts/                   fixture generator, latency and live-test scripts
```

The spec's 15 layers map onto these modules: event collection (adapters, CLI `hook`),
normalization (adapters, text), state manager (state, store), loop/progress/stagnation
detection (detect, engine), recovery policy and intervention controller (policy,
engine, recovery), context optimizer (report::checkpoint_text), resource monitor
(detectors D/L, stats), observability (report, CLI), adapter layer, CLI, and
evaluation (replay). Separate crates per layer were not created: they would be
empty shells at this size (see ADR-004).

## Processing model

Each hook invocation is a short-lived process:

1. Read ≤ 16 MiB from stdin, parse JSON, load config (defaults < user < project < env).
2. Normalize to `Event`. Raw payload is dropped after this point.
3. Lock `sessions/<id>/.lock` (≤ 3 s, else fail-open), load `state.json`.
4. `Engine::process`: dedup by event id → assign seq/epoch/turn → update progress →
   push into a 256-event window → run detectors → policy → actions.
5. Save state atomically (tmp + rename), append the normalized event, print the response.

## ADRs

### ADR-001 — Rust core, single binary
Hook handlers are spawned per event, so startup time and predictable memory matter.
Rust gives a ~1.5 ms cold start, a 4 MiB static-ish binary and no runtime to install.
Dependencies are serde, serde_json, sha2, regex and clap only.

### ADR-002 — Detection on completed results, prevention on PreToolUse
Detectors run on `PostToolUse`/`PostToolUseFailure` because only then is the
outcome known. Prevention happens at `PreToolUse` and only for the
narrowest, highest-confidence case: the *same arguments*, in the *same workspace
epoch*, after N *identical* failures. Everything else is advisory.

### ADR-003 — Workspace epochs instead of diffing the repository
LOOPFIX does not read the repository. It infers change from observed events:
successful writes/edits, mutating or unknown shell commands, subagent/MCP calls,
and user prompts advance the epoch. This is cheap, private and conservative: an
unknown command counts as a change, which suppresses detection rather than causing
false alarms.

### ADR-004 — Two crates, not ten
The suggested 10-crate layout would add build and maintenance overhead with no
consumer today. Module boundaries mirror the layers; splitting later is mechanical.

### ADR-005 — JSON state files, not SQLite (for now)
No extra dependency, human-inspectable, atomic rename. Cost: about 23 ms hook latency
with a full window. A compact binary or SQLite store is planned if real usage shows
this matters.

### ADR-006 — Fail-open hooks
Any error yields exit 0 with empty stdout, plus a line in `errors.log`. Exit code 2 is
never used, because on PreToolUse it would block the tool with our stderr as the reason.
