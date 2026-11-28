# Troubleshooting

**Nothing is recorded.** Run `loopfix doctor`. Check that hooks are registered in the
scope you expect (`~/.claude/settings.json`, `.claude/settings.json`,
`.claude/settings.local.json`), that the registered binary path exists, and restart
Claude Code (hooks are read at session start). In Claude Code, `/hooks` shows the
active hooks. Also check `enabled` in `loopfix config` and `LOOPFIX_DISABLE`.

**Errors.** Hook failures are silent by design. Look at `~/.local/share/loopfix/errors.log`.

**A legitimate workflow is flagged.** `loopfix explain <detector>` shows the evidence.
Add an exemption (`exemptions.operations` regex), set `task_mode`, switch to
`conservative`, or `loopfix reset` the session. Please report it with the redacted
`events.jsonl` excerpt: false positives are treated as bugs.

**A block feels wrong.** Blocks lift after any file/env change, a new prompt, or
8 tool calls, and at most 2 blocks per operation are ever issued. To disable blocking:
`{"profile_overrides": {"allow_blocking": false}}` or `profile: "observe"`.

**Remove completely.** `loopfix uninstall claude-code --scope user --purge-data`
(repeat for `project`/`local` if used).
