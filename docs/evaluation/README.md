# Evaluation methodology

## What exists

`loopfix benchmark` replays labeled traces from `fixtures/` through the same engine
the hooks use (in-memory state) and reports per-detector TP/FP/FN, trace-level
detection, legitimate traces flagged, unnecessary interventions (anything sent to
the agent or user on a legitimate trace), first detection event and ingest latency.

* **Precision** counts a detection as FP only on legitimate traces. On loop traces,
  detectors not listed in `expected` are reported as co-detections (`also=[…]`), not FPs.
* A loop trace passes if every expected detector fires at level ≥ 1. A legitimate
  trace passes only if nothing fires at level ≥ 1 and nothing is emitted.
* Modes compared: `observe` (no output), `conservative`, `balanced`, `aggressive`.

## Data

35 **synthetic** traces (`scripts/gen_fixtures.py`), each marked with a header
comment. They are not recordings of real agents. They exercise the documented
payload format, including duplicates, reordering, malformed and huge payloads.

## Results (2026-11-28, commit of this document)

| Profile | Precision | Recall | Loops | Legit flagged | Unnecessary |
|---|---|---|---|---|---|
| observe | 1.000 | 1.000 | 20/20 | 0/15 | 0 |
| conservative | 1.000 | 0.478 | 10/20 | 0/15 | 0 |
| balanced | 1.000 | 1.000 | 20/20 | 0/15 | 0 |
| aggressive | 1.000 | 1.000 | 20/20 | 0/15 | 0 |

Calibration history: the aggressive `error_fix_error_min=2` flagged the legitimate
`same_error_while_fixing` trace and was raised to 3. Detector A initially flagged
re-reads after compaction; successful reads/searches were then moved to J/G.

## Threats to validity

* Fixtures and detectors share authors, so a perfect score mainly shows the detectors
  do what they were designed to do. It does not show they generalize.
* No real-agent traces, no live A/B. Task success, wall-clock, token savings and
  whether agents *change behavior* after a nudge are **unmeasured**.
* In replay, a trace continues after a `deny` because it was recorded without LOOPFIX,
  so such denies show as `block_not_honored`. Counterfactual outcomes are unknown.

## What a real evaluation needs (planned)

1. Collect consented, redacted real traces (`events.jsonl` already contains only
   fingerprints and redacted previews) and label them independently.
2. Report precision/recall on productive and unproductive traces separately, with
   confidence intervals.
3. Live A/B on a fixed task set: no tool vs observe vs advisory vs full, measuring
   success rate, duration, tool calls, tokens, recovery rate and false interruptions.
