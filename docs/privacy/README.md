# Privacy policy and threat model

## Privacy

* **Local only.** LOOPFIX makes no network connections, has no telemetry and no
  update checks. Nothing leaves the machine unless you copy it yourself.
* **Minimization.** Commands, tool outputs, errors, file contents and prompts are
  reduced to 64-bit fingerprints. Kept in clear text: a ≤ 160-char **redacted**
  operation preview, relative target paths, error class and exit code.
  `privacy.store_previews=false` drops previews and hashes paths in the event log.
* **Prompts** are never stored; only a boolean "user asked for repetition" is derived.
* **Redaction** covers bearer/basic auth headers, `key=value` secrets, `--token x`-style
  flags, `sk-…`, GitHub tokens (`ghp_`, `github_pat_`), AWS access keys, Slack tokens,
  JWTs, URL credentials and private-key blocks. Redaction is best-effort pattern matching.
* **Storage.** Directories are created with `0700`, files with `0600`; the event log rotates
  at 4 MiB; `loopfix purge` applies `retention_days` (default 14);
  `loopfix uninstall claude-code --purge-data` deletes everything.
* No chain-of-thought or transcript is read. `transcript_path` is never opened.

## Threat model

| Threat | Mitigation |
|---|---|
| Secrets in commands/outputs persisted | fingerprints only + redacted previews; tests assert raw errors/secrets absent |
| Malicious/huge hook payload | 16 MiB stdin cap; text capped at 64 KiB before regex; schema validation (control chars, id lengths) |
| Path traversal via `session_id` | ids outside `[A-Za-z0-9_-]{1,128}` are hashed into the directory name (tested) |
| LOOPFIX executing untrusted content | LOOPFIX never executes commands from payloads, logs or config; it only prints JSON |
| Breaking the agent (crash, hang) | fail-open on every error and panic; 3 s lock wait; hook timeout 10 s |
| Trapping the agent | budgets per operation/finding/session; breaker auto-lifts; Stop blocked at most once per turn and never with `stop_hook_active` |
| Concurrent hooks corrupting state | exclusive file lock + atomic rename (tested with 24 parallel processes) |
| Corrupt state | quarantined as `state.corrupt-*.json`, fresh state started (tested) |
| Clobbering user settings | only LOOPFIX-owned handlers touched; backup first; invalid JSON refused (tested) |
| Recovery causing damage | suggestions are text for the agent within its existing permissions; LOOPFIX never deletes, resets, pushes or deploys |

Out of scope: a malicious local user with write access to your home directory
(they can edit settings.json directly).
