# Detectors

All detectors are deterministic and run over a bounded window (256 events) plus
the newest completed tool event: O(window) per event, no LLM.
Thresholds are per profile (`loopfix profile <name>`); balanced values are shown.

| Code | Name | Fires when (balanced) | Default level cap | Status |
|---|---|---|---|---|
| A | exact_repetition | same tool + canonical args + cwd, same epoch, same outcome, ≥ 3 failures (≥ 4 identical successes, not spaced ≥ 15 s apart). Reads and searches are excluded (handled by J and G) | 3 | tested |
| B | semantic_repetition | same *semantic* command (runner aliases, verbosity flags, `2>&1`, `\| tail/head` removed) in ≥ 2 surface forms, same outcome, ≥ 3 times | 3 | tested |
| C | repeated_failure | same root-error fingerprint from ≥ 2 different operations, same epoch, ≥ 3 times | 3 | tested |
| D | no_progress | ≥ 30 calls since any progress signal and ≤ 50 % distinct operations | 2 | tested |
| E | circular_workflow | last k·p results repeat a cycle of period 2–4 (identical args and outcomes), k ≥ 3 | 3 | tested |
| F | planning_paralysis | ≥ 6 consecutive plan/todo tool calls; off when `task_mode=planning` | 2 | experimental |
| G | research_recursion | same search with identical results ≥ 3 (web lookups ≥ 4) since last observed progress; off when `task_mode=research` | 2 | tested |
| H | tool_switching | same error class from ≥ 3 different operations across ≥ 2 tools since last progress | 3 | experimental |
| I | subagent_recursion | same delegation prompt ≥ 3 times in a turn, or identical subagent results ≥ 3 | 3 | tested |
| J | context_degradation | unchanged file read ≥ 4 times, non-consecutively, with no write or compaction in between | 2 | tested |
| K | error_fix_error | same error fingerprint across ≥ 3 epochs separated by successful changes | 3 | tested |
| L | resource_exhaustion | ≥ 80 calls since last progress signal (stronger at 1.5×) | 2 | tested |
| M | oscillating_edits | ≥ 2 reversals of a file to an earlier version (edit inverse or prior write content) | 3 | tested |
| N | premature_completion | `Stop` while the most recent verification command in this turn failed | advisory at Stop | tested |
| O | edit_thrashing | ≥ 5 successful changes to one file since the last observed progress (edit tools *and* shell writes: `>`, `>>`, `tee`, `sed -i`, `perl -i`), with ≥ 2 failed check runs in between of which at least one failure recurs (every run failing differently is TDD progress) | 3 | tested |
| P | stop_loop | ≥ 3 consecutive `Stop`s with no tool use or user input between them (a Stop hook or goal keeps re-prompting). Advised to the user once, never blocked | advisory at Stop | tested |
| Q | compaction_loop | ≥ 3 context compactions since the last observed progress, with a check failing after the first of them | 2 | tested |
| R | stale_polling | ≥ 20 consecutive identical results of the same polling command since the last progress signal (a few identical polls stay silent) | 2 | tested |
| S | failure_streak | ≥ 8 consecutive failed tool calls across ≥ 2 different operations | 2 | tested |

## Canonicalization

* Error fingerprints keep only error-bearing lines after removing timestamps,
  clock times, durations, UUIDs, hex addresses, `/tmp`-style paths and PIDs.
  The `Exit code N` line is parsed separately.
* Error classes (13 + `unknown`) drive recovery suggestions and detector H.
* Shell commands are split into segments and classified as `verify`, `read`,
  `mutate` or `unknown`. Redirection to a file counts as mutation.
* `-x`, filters and paths are **not** stripped: only flags that change output
  verbosity are, so `pytest -x` ≠ `pytest`.

## Progress ledger

| Signal | Kind |
|---|---|
| a verification command (test/build/lint) that previously failed now succeeds | observed |
| adapter-reported progress indicator | observed |
| any other previously failing operation now succeeds | estimated |
| same operation fails with a *different* error | estimated |
| file written with content not seen before | estimated |
| read/search/web result not seen before | estimated |

## Confidence and levels

Confidence ramps from a detector-specific base (0.6–0.78) by 0.05–0.1 per
occurrence over threshold, capped at 0.97. It is a heuristic score, **not a
calibrated probability**. Level: < 0.5 → 0, < `nudge_confidence` → 1,
< `reset_confidence` → 2, else 3. Detectors D, F, G, J and L are capped at 2.

## False-positive safeguards

Workspace epochs; new user prompt resets repetition; explicit repeat requests
cover the requested number of attempts per operation (10 if no count is stated);
errors with no content (a bare `Exit code 1`) and permission-system refusals are scoped
to their own operation, so they never count as a shared root error; polling patterns and spaced-out identical successes are ignored;
monitoring tools (`BashOutput`, `TaskOutput`, `Monitor`…) are exempt; reads after
compaction are not counted; configurable regex/tool exemptions; per-finding and
per-session intervention budgets.
