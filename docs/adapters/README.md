# Adapters and compatibility

`loopfix adapters` prints the live capability matrix.

| Capability | Claude Code | Antigravity (agy) | Generic JSONL | OpenCode | Codex CLI |
|---|---|---|---|---|---|
| Tool observation | yes | yes (tool name + args) | yes | planned | planned |
| Pre-execution control | yes (PreToolUse deny) | yes (PreToolUse `decision: deny`) | no | ? | likely (documented PreToolUse) |
| Post-execution observation | yes | partial (failure text only, no tool output) | yes | planned | planned |
| Lifecycle (session, prompt, stop, compact) | yes | session, prompt (PreInvocation #0), stop; no compact | yes | planned | planned |
| Subagent telemetry | yes (SubagentStop, Agent/Task tool) | no | partial | ? | ? |
| Usage metrics | subagent `totalTokens` only | no | if provided | ? | ? |
| Feedback to agent | yes (decision/reason) | yes (`injectSteps`; post-tool messages queued to the next PreInvocation) | host-defined | ? | ? |
| Stop control | yes (bounded) | yes (`decision: continue`) | no | ? | ? |
| Status | implemented; documented-payload tests; live-verified (Claude Code 2.1.332) | implemented; documented-payload tests; live session pending | implemented | planned | planned |

## Claude Code

Verified against https://code.claude.com/docs/en/hooks (fetched 2026-11-24, Claude Code 2.1.331 installed):

* Input: common `session_id`, `cwd`, `hook_event_name`, `transcript_path`; tool events
  add `tool_name`, `tool_input`, `tool_use_id`, optional `duration_ms`;
  `PostToolUse` adds `tool_response` (shape varies by tool); `PostToolUseFailure`
  adds `error` (Bash: first line often `Exit code N`) and `is_interrupt`;
  `Stop`/`SubagentStop` add `stop_hook_active`, and SubagentStop adds `last_assistant_message`.
* `PostToolUseFailure` does **not** fire for permission denials or validation failures.
* Output used: `PreToolUse` → `hookSpecificOutput.permissionDecision: "deny"` +
  `permissionDecisionReason`; `PostToolUse/Failure` → `decision: "block"` + `reason`
  (feedback only, the tool already ran); `Stop` → `decision: "block"` (aggressive profile
  only, once per turn, never with `stop_hook_active`); `SessionStart` →
  `hookSpecificOutput.additionalContext`; `systemMessage` for user-visible warnings.
* Registered events: SessionStart, UserPromptSubmit, PreToolUse, PostToolUse,
  PostToolUseFailure, Stop, SubagentStop, PreCompact, SessionEnd. Timeout 10 s.
* Unknown future events are accepted as `other` and ignored.

Install: `loopfix install claude-code [--scope user|project|local] [--dry-run]`.
Only handlers whose command contains `loopfix … hook claude-code` are ever
added or removed. A timestamped backup is written first, and invalid JSON is never overwritten.

Plugin packaging (experimental, untested): `adapters/claude-code/` contains
`.claude-plugin/plugin.json` and `hooks/hooks.json` invoking `loopfix` from `PATH`.

## Antigravity (agy)

Contract: Antigravity's built-in customization guide (`hooks.json`, camelCase payloads,
strict protojson output). Session id = `conversationId`.

- Events: `SessionStart`, `PreToolUse`, `PostToolUse` (failure when `error` is set),
  `PreInvocation` (`invocationNum == 0` counts as the user prompt; only repeat metadata is
  derived from `lastUserInput`, the text is never stored), `PostInvocation`, `Stop`.
- Tools: `run_command` (`CommandLine`), `view_file`/`read_file`, `write_to_file`,
  `replace_file_content`/`edit_file`, `multi_replace_file_content` (`TargetFile`),
  `grep_search`, `list_dir`, `find_by_name`, `search_web`, `read_url_content`.
- Output: always a JSON object (`{}` when there is nothing to say), so agy never logs a
  parse error. `PostToolUse` cannot carry messages in agy, so post-tool nudges are queued in
  the session state (max 8) and injected as a system message at the next `PreInvocation`,
  which runs right after tool results and before the next model call.

Install: add `loopfix hook antigravity` (alias `agy`) to `~/.gemini/config/hooks.json` for
`SessionStart`, `PreInvocation`, `PostInvocation`, `Stop` (flat) and `PreToolUse`,
`PostToolUse` (grouped, `"matcher": "*"`).

## Generic JSON lines

`loopfix hook generic` (one event on stdin) or `loopfix replay --adapter generic`:

```json
{"session_id":"s1","event":"tool_end","tool":"bash","kind":"shell","input":{"command":"make"},
 "status":"failure","error":"Exit code 2\n...","cwd":"/repo","call_id":"c1","duration_ms":800}
```

Events: `session_start, user_prompt, tool_start, tool_end, stop, subagent_start,
subagent_stop, compact, session_end`. Kinds: `shell, read, write, edit, search,
web_search, web_fetch, delegate, plan, other`. Optional: `progress_indicators`,
`tokens`, `repeat_requested`. The response is `{"actions": [...], "findings": [...]}`
when there is something to say. Enforcing it is up to the host, so the adapter is
**observation-only** from LOOPFIX's side.

## OpenCode (planned)

OpenCode loads JS/TS plugins from `.opencode/plugins/` and `~/.config/opencode/plugins/`.
The plugin event API (e.g. tool before/after hooks, blocking semantics) has **not**
been verified yet. Plan: a thin TS plugin that pipes events to `loopfix hook generic`,
with capabilities reported only after testing.

## Codex CLI (planned)

Codex documents command hooks (`hooks.json` or `[hooks]` in `config.toml`, under
`~/.codex/` or `<repo>/.codex/`) with PreToolUse/PostToolUse/Stop etc. Non-managed
hooks must be reviewed/trusted via `/hooks`. Reported current limits include tool
events only for shell and no Windows support. The payload schema and decision output
are not yet verified, so no Codex support is claimed.
