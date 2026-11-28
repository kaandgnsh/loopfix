# Configuration and CLI reference

## Files and precedence (low → high)

1. built-in defaults
2. user: `$LOOPFIX_CONFIG` or `$XDG_CONFIG_HOME/loopfix/config.json` (`~/.config/loopfix/config.json`)
3. project: `<cwd>/.loopfix.json` (cwd from the hook payload)
4. environment: `LOOPFIX_PROFILE=<name>`, `LOOPFIX_DISABLE=1`

Invalid files are ignored with a warning (`loopfix config`, `loopfix doctor`).
Data directory: `$LOOPFIX_HOME`, else `$XDG_DATA_HOME/loopfix`, else `~/.local/share/loopfix`.

```json
{
  "config_version": 1,
  "enabled": true,
  "profile": "balanced",                 // conservative | balanced | aggressive | observe
  "profile_overrides": {"exact_repeat_min": 4, "allow_blocking": false},
  "task_mode": "coding",                 // planning | research disable F | G
  "interventions_enabled": true,         // false = detect and record only
  "context_restore": true,               // checkpoint after compaction/resume
  "exemptions": {
    "operations": ["^make watch", "flaky_test\\.py"],   // regex on redacted operation preview
    "tools": ["BashOutput", "TaskOutput", "Monitor", "TaskGet", "TaskList", "KillShell"]
  },
  "privacy": {"store_events": true, "store_previews": true, "retention_days": 14}
}
```

(Comments are illustrative; the files are plain JSON.) All profile fields can be
overridden: see `loopfix profile balanced`.

## CLI

| Command | Purpose |
|---|---|
| `hook <claude-code\|generic>` | hook entry point (stdin → stdout), always exit 0 |
| `replay <file> [--adapter] [--profile] [--verbose] [--json] [--fail-on-findings]` | offline replay, exit 3 if findings and `--fail-on-findings` |
| `status`, `report`, `history`, `explain <id\|key\|detector>`, `checkpoint` | inspect sessions (`--session`, `--json`) |
| `watch` | follow interventions in the latest session |
| `reset [--session]` | clear detection state (keeps counters) |
| `doctor [--json]` | diagnostics; exit 4 if a check fails |
| `install / uninstall claude-code [--scope user\|project\|local] [--dry-run]` | settings.json registration; `--purge-data` deletes local data |
| `init`, `enable`, `disable` | project config / toggle |
| `profile [name]`, `config`, `adapters` | inspect profiles, effective config, capabilities |
| `benchmark [--fixtures dir] [--profiles a,b]` | labeled-fixture evaluation |
| `purge [--older-than-days N]` | retention cleanup |

Exit codes: 0 ok · 1 error · 2 usage · 3 findings (`replay --fail-on-findings`) · 4 doctor problems.
