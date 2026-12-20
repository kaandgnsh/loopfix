//! Platform adapters: raw payload -> normalized [`Event`], and engine
//! [`Action`] -> platform response.
//!
//! Each adapter advertises its capabilities explicitly so observation-only
//! integrations are never presented as prevention.

use crate::event::*;
use crate::policy::{Action, ActionKind};
use crate::text::{self, analyze_shell, hash, preview};
use serde::Serialize;
use serde_json::{json, Value};

const PREVIEW_LEN: usize = 160;

/// User-prompt detail: "repeat_requested" or "repeat_requested:N" when a count is stated.
fn repeat_detail(prompt: &str) -> Option<String> {
    if !text::requests_repetition(prompt) {
        return None;
    }
    Some(match text::requested_repetitions(prompt) {
        Some(n) => format!("repeat_requested:{n}"),
        None => "repeat_requested".into(),
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct Capabilities {
    pub adapter: &'static str,
    pub tool_observation: bool,
    pub pre_execution_control: bool,
    pub post_execution_observation: bool,
    pub lifecycle_events: bool,
    pub subagent_telemetry: bool,
    pub usage_metrics: bool,
    pub recommendations_to_agent: bool,
    pub action_blocking: bool,
    pub stop_control: bool,
    pub persistent_session_ids: bool,
    pub status: &'static str,
    pub notes: &'static str,
}

pub fn capabilities() -> Vec<Capabilities> {
    vec![
        Capabilities {
            adapter: "claude-code",
            tool_observation: true,
            pre_execution_control: true,
            post_execution_observation: true,
            lifecycle_events: true,
            subagent_telemetry: true,
            usage_metrics: false,
            recommendations_to_agent: true,
            action_blocking: true,
            stop_control: true,
            persistent_session_ids: true,
            status: "implemented; payload contract tested with documented examples; live-session test pending",
            notes: "Command hooks (PreToolUse deny, PostToolUse/PostToolUseFailure decision=block feedback, Stop advisory). Token usage is not present in tool hook payloads.",
        },
        Capabilities {
            adapter: "antigravity",
            tool_observation: true,
            pre_execution_control: true,
            post_execution_observation: true,
            lifecycle_events: true,
            subagent_telemetry: false,
            usage_metrics: false,
            recommendations_to_agent: true,
            action_blocking: true,
            stop_control: true,
            persistent_session_ids: true,
            status: "implemented; payload contract tested; live-session test pending",
            notes: "Antigravity hooks expose tool arguments, lifecycle events, and stop control; prompts are reduced to repetition metadata and tool output is unavailable.",
        },
        Capabilities {
            adapter: "generic",
            tool_observation: true,
            pre_execution_control: false,
            post_execution_observation: true,
            lifecycle_events: true,
            subagent_telemetry: false,
            usage_metrics: true,
            recommendations_to_agent: false,
            action_blocking: false,
            stop_control: false,
            persistent_session_ids: true,
            status: "implemented (observation-only by default)",
            notes: "JSON-lines ingestion for custom agents. A host that consults `decision` in the response can implement blocking itself.",
        },
    ]
}

#[derive(Debug)]
pub enum AdapterError {
    NotAnObject,
    Missing(&'static str),
    Invalid(String),
}

impl std::fmt::Display for AdapterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AdapterError::NotAnObject => write!(f, "payload is not a JSON object"),
            AdapterError::Missing(k) => write!(f, "missing required field `{k}`"),
            AdapterError::Invalid(s) => write!(f, "invalid payload: {s}"),
        }
    }
}

fn s<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

fn rel_path(path: &str, cwd: Option<&str>) -> String {
    if let Some(c) = cwd {
        let c = c.trim_end_matches('/');
        if let Some(rest) = path.strip_prefix(c) {
            if let Some(r) = rest.strip_prefix('/') {
                return r.to_string();
            }
        }
    }
    path.to_string()
}

fn canonical_json(v: &Value) -> String {
    // serde_json without `preserve_order` sorts object keys -> canonical.
    let s = serde_json::to_string(v).unwrap_or_default();
    text::cap(&s, text::MAX_TEXT).to_string()
}

/// Which canonical tool semantics to apply.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ToolKind {
    Shell,
    Read,
    Write,
    Edit,
    MultiEdit,
    NotebookEdit,
    Search,
    WebSearch,
    WebFetch,
    Delegate,
    Plan,
    Other,
}

pub fn tool_kind_for_name(name: &str) -> ToolKind {
    match name {
        "Bash" | "PowerShell" | "bash" | "shell" | "run_command" => ToolKind::Shell,
        "Read" | "read" | "view_file" | "read_file" => ToolKind::Read,
        "Write" | "write" | "write_to_file" | "write_file" => ToolKind::Write,
        "Edit" | "edit" | "replace_file_content" | "edit_file" => ToolKind::Edit,
        "MultiEdit" | "multi_replace_file_content" => ToolKind::MultiEdit,
        "NotebookEdit" => ToolKind::NotebookEdit,
        "Grep" | "Glob" | "grep" | "glob" | "LS" | "list" | "grep_search" | "list_dir"
        | "find_by_name" => ToolKind::Search,
        "WebSearch" | "websearch" => ToolKind::WebSearch,
        "WebFetch" | "webfetch" | "read_url_content" => ToolKind::WebFetch,
        "search_web" => ToolKind::WebSearch,
        "Task" | "Agent" | "task" => ToolKind::Delegate,
        "TodoWrite" | "TaskCreate" | "TaskUpdate" | "ExitPlanMode" | "EnterPlanMode"
        | "todowrite" => ToolKind::Plan,
        _ => ToolKind::Other,
    }
}

pub fn tool_kind_from_hint(hint: &str) -> Option<ToolKind> {
    Some(match hint {
        "shell" => ToolKind::Shell,
        "read" => ToolKind::Read,
        "write" => ToolKind::Write,
        "edit" => ToolKind::Edit,
        "search" => ToolKind::Search,
        "web_search" => ToolKind::WebSearch,
        "web_fetch" => ToolKind::WebFetch,
        "delegate" => ToolKind::Delegate,
        "plan" => ToolKind::Plan,
        "other" => ToolKind::Other,
        _ => return None,
    })
}

/// Fill operation features (category, fingerprints, preview) from tool input.
pub fn apply_tool_input(ev: &mut Event, kind: ToolKind, tool: &str, input: &Value) {
    let cwd = ev.cwd.clone();
    let cwd_s = cwd.as_deref().unwrap_or("");
    let path_of = |keys: &[&str]| -> String {
        keys.iter()
            .find_map(|k| s(input, k))
            .map(|p| rel_path(p, cwd.as_deref()))
            .unwrap_or_default()
    };
    match kind {
        ToolKind::Shell => {
            let cmd = s(input, "command")
                .or(s(input, "CommandLine"))
                .unwrap_or("");
            let a = analyze_shell(cmd);
            let eff_cwd = match &a.cd_target {
                Some(t) if t.starts_with('/') => t.clone(),
                Some(t) => format!("{cwd_s}/{t}"),
                None => cwd_s.to_string(),
            };
            let bg = input
                .get("run_in_background")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            ev.category = Some(OpCategory::Shell);
            ev.args_fp = Some(hash(&[
                "shell",
                &eff_cwd,
                &a.canonical,
                if bg { "bg" } else { "fg" },
            ]));
            ev.op_fp = Some(hash(&["shell-sem", &eff_cwd, &a.semantic]));
            ev.normalized_operation = Some(preview(&a.semantic, PREVIEW_LEN));
            ev.shell_kind = Some(a.kind);
            ev.polling = a.polling;
            // A shell write (redirect, tee, sed -i) is a file mutation of its first target.
            if let Some(w) = a.write_targets.first() {
                let abs = if w.starts_with('/') {
                    w.clone()
                } else {
                    format!(
                        "{}/{}",
                        eff_cwd.trim_end_matches('/'),
                        w.trim_start_matches("./")
                    )
                };
                // Same convention as Edit/Write targets: relative to the session cwd.
                ev.target_path = Some(rel_path(&abs, cwd.as_deref()));
            }
        }
        ToolKind::Read => {
            let p = path_of(&[
                "file_path",
                "filePath",
                "path",
                "AbsolutePath",
                "TargetFile",
            ]);
            let off = input
                .get("offset")
                .map(|v| v.to_string())
                .unwrap_or_default();
            let lim = input
                .get("limit")
                .map(|v| v.to_string())
                .unwrap_or_default();
            ev.category = Some(OpCategory::FileRead);
            ev.args_fp = Some(hash(&["read", &p, &off, &lim]));
            ev.op_fp = Some(hash(&["read", &p]));
            ev.normalized_operation = Some(preview(&p, PREVIEW_LEN));
            ev.target_path = Some(p);
        }
        ToolKind::Write => {
            let p = path_of(&["file_path", "filePath", "path", "TargetFile"]);
            let content = s(input, "content").unwrap_or("");
            let cfp = hash(&["content", content]);
            ev.category = Some(OpCategory::FileWrite);
            ev.args_fp = Some(hash(&["write", &p, &cfp]));
            ev.op_fp = Some(hash(&["write", &p]));
            ev.content_fp = Some(cfp);
            ev.normalized_operation = Some(preview(&format!("write {p}"), PREVIEW_LEN));
            ev.target_path = Some(p);
        }
        ToolKind::Edit | ToolKind::MultiEdit | ToolKind::NotebookEdit => {
            let p = path_of(&[
                "file_path",
                "filePath",
                "notebook_path",
                "path",
                "TargetFile",
            ]);
            let pairs: Vec<(String, String)> = if kind == ToolKind::MultiEdit {
                input
                    .get("edits")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .map(|e| {
                                (
                                    s(e, "old_string").unwrap_or("").into(),
                                    s(e, "new_string").unwrap_or("").into(),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            } else if kind == ToolKind::NotebookEdit {
                vec![(
                    s(input, "cell_id").unwrap_or("").into(),
                    s(input, "new_source").unwrap_or("").into(),
                )]
            } else {
                vec![(
                    s(input, "old_string")
                        .or(s(input, "oldString"))
                        .unwrap_or("")
                        .into(),
                    s(input, "new_string")
                        .or(s(input, "newString"))
                        .unwrap_or("")
                        .into(),
                )]
            };
            let fwd: Vec<String> = pairs.iter().map(|(o, n)| hash(&[o, n])).collect();
            let inv: Vec<String> = pairs.iter().rev().map(|(o, n)| hash(&[n, o])).collect();
            let cfp = hash(&["edit", &fwd.join(",")]);
            let ifp = hash(&["edit", &inv.join(",")]);
            ev.category = Some(OpCategory::FileEdit);
            ev.args_fp = Some(hash(&["edit", &p, &cfp]));
            ev.op_fp = Some(hash(&["edit", &p]));
            ev.content_fp = Some(cfp);
            ev.inverse_fp = Some(ifp);
            ev.normalized_operation = Some(preview(&format!("edit {p}"), PREVIEW_LEN));
            ev.target_path = Some(p);
        }
        ToolKind::Search => {
            let pat = s(input, "pattern").or(s(input, "query")).unwrap_or("");
            let p = path_of(&["path"]);
            ev.category = Some(OpCategory::Search);
            ev.args_fp = Some(hash(&["search", tool, &canonical_json(input)]));
            ev.op_fp = Some(hash(&["search", &pat.to_lowercase(), &p]));
            ev.normalized_operation = Some(preview(&format!("{pat} {p}"), PREVIEW_LEN));
        }
        ToolKind::WebSearch => {
            let q = s(input, "query").unwrap_or("");
            let norm = q
                .to_lowercase()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            ev.category = Some(OpCategory::WebSearch);
            ev.args_fp = Some(hash(&["websearch", &canonical_json(input)]));
            ev.op_fp = Some(hash(&["websearch", &norm]));
            ev.normalized_operation = Some(preview(q, PREVIEW_LEN));
        }
        ToolKind::WebFetch => {
            let url = s(input, "url").unwrap_or("");
            ev.category = Some(OpCategory::WebFetch);
            ev.args_fp = Some(hash(&["webfetch", &canonical_json(input)]));
            ev.op_fp = Some(hash(&["webfetch", url.trim_end_matches('/')]));
            ev.normalized_operation = Some(preview(url, PREVIEW_LEN));
        }
        ToolKind::Delegate => {
            let st = s(input, "subagent_type").unwrap_or("general");
            let prompt = s(input, "prompt").unwrap_or("");
            let norm = text::normalize_volatile(prompt)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            ev.category = Some(OpCategory::Delegate);
            ev.args_fp = Some(hash(&["delegate", st, &norm]));
            ev.op_fp = Some(hash(&["delegate", st, &norm.to_lowercase()]));
            let d = s(input, "description").unwrap_or("");
            ev.normalized_operation = Some(preview(&format!("{st}: {d}"), PREVIEW_LEN));
        }
        ToolKind::Plan => {
            ev.category = Some(OpCategory::Plan);
            let c = canonical_json(input);
            ev.args_fp = Some(hash(&["plan", tool, &c]));
            ev.op_fp = Some(hash(&["plan", tool]));
            ev.normalized_operation = Some(tool.to_string());
        }
        ToolKind::Other => {
            let c = canonical_json(input);
            ev.category = Some(OpCategory::Other);
            ev.args_fp = Some(hash(&["tool", tool, &c]));
            ev.op_fp = ev.args_fp.clone();
            ev.normalized_operation = Some(tool.to_string());
        }
    }
}

/// Text that represents a successful tool result, for output fingerprints.
fn response_text(resp: &Value) -> String {
    if let Some(sv) = resp.as_str() {
        return text::cap(sv, text::MAX_TEXT).to_string();
    }
    if let Some(c) = resp.pointer("/file/content").and_then(Value::as_str) {
        return text::cap(c, text::MAX_TEXT).to_string();
    }
    let out = s(resp, "stdout").unwrap_or("");
    let err = s(resp, "stderr").unwrap_or("");
    if !out.is_empty() || !err.is_empty() {
        return format!(
            "{}\n{}",
            text::cap(out, text::MAX_TEXT / 2),
            text::cap(err, text::MAX_TEXT / 2)
        );
    }
    canonical_json(resp)
}

fn response_failure(resp: &Value) -> Option<String> {
    if resp.get("is_error").and_then(Value::as_bool) == Some(true)
        || resp.get("isError").and_then(Value::as_bool) == Some(true)
    {
        return Some(response_text(resp));
    }
    for k in ["exit_code", "exitCode", "returnCode"] {
        if let Some(code) = resp.get(k).and_then(Value::as_i64) {
            if code != 0 {
                let stderr = s(resp, "stderr").unwrap_or("");
                return Some(format!(
                    "Exit code {code}\n{}",
                    text::cap(stderr, text::MAX_TEXT)
                ));
            }
        }
    }
    None
}

pub fn set_failure(ev: &mut Event, err: &str) {
    ev.status = ExecStatus::Failure;
    ev.exit_code = text::parse_exit_code(err);
    ev.error_class = Some(text::classify_error(err).to_string());
    let class = text::classify_error(err);
    ev.error_fp = Some(
        if class == "tool_denied" || text::error_signature(err).is_empty() {
            // A bare "Exit code N" (grep with no match, kill of a missing pid) or a permission-system
            // refusal says nothing about a shared cause; scope it to the operation so unrelated
            // commands never share a "root error". Repeating the same call is still detected.
            text::hash(&[
                "err-bare",
                &format!("{:?}", ev.exit_code),
                ev.op_fp.as_deref().unwrap_or(""),
            ])
        } else {
            text::error_fingerprint(err)
        },
    );
}

fn event_id(raw: &Value, session: &str, hook: &str) -> String {
    hash(&["evt", session, hook, &canonical_json(raw)])
}

// ---------------------------------------------------------------- Claude Code

pub mod claude_code {
    use super::*;

    pub const PROVIDER: &str = "anthropic";
    pub const ADAPTER: &str = "claude-code";

    /// Normalize one Claude Code hook stdin payload.
    pub fn normalize(raw: &Value, now_ms: i64) -> Result<Event, AdapterError> {
        if !raw.is_object() {
            return Err(AdapterError::NotAnObject);
        }
        let hook = s(raw, "hook_event_name").ok_or(AdapterError::Missing("hook_event_name"))?;
        let session = s(raw, "session_id").ok_or(AdapterError::Missing("session_id"))?;
        let et = match hook {
            "SessionStart" => EventType::SessionStart,
            "UserPromptSubmit" => EventType::UserPrompt,
            "PreToolUse" => EventType::PreToolUse,
            "PostToolUse" => EventType::PostToolUse,
            "PostToolUseFailure" => EventType::PostToolUseFailure,
            "Stop" => EventType::Stop,
            "SubagentStart" => EventType::SubagentStart,
            "SubagentStop" => EventType::SubagentStop,
            "PreCompact" => EventType::PreCompact,
            "SessionEnd" => EventType::SessionEnd,
            _ => EventType::Other,
        };
        let mut ev = Event::new(session, PROVIDER, ADAPTER, et);
        ev.event_id = event_id(raw, session, hook);
        ev.timestamp_ms = now_ms;
        ev.cwd = s(raw, "cwd").map(str::to_string);
        ev.agent_id = s(raw, "agent_id").map(str::to_string);
        ev.agent_type = s(raw, "agent_type").map(str::to_string);
        ev.tool_call_id = s(raw, "tool_use_id").map(str::to_string);
        ev.duration_ms = raw.get("duration_ms").and_then(Value::as_u64);
        ev.source_ref = s(raw, "transcript_path").map(|_| format!("claude-code:{hook}"));
        match et {
            EventType::SessionStart => ev.detail = s(raw, "source").map(str::to_string),
            EventType::SessionEnd => ev.detail = s(raw, "reason").map(str::to_string),
            EventType::PreCompact => ev.detail = s(raw, "trigger").map(str::to_string),
            EventType::UserPrompt => {
                // Only a flag and the requested count are derived; the prompt text is never stored.
                ev.detail = s(raw, "prompt").and_then(repeat_detail);
            }
            EventType::Stop | EventType::SubagentStop => {
                ev.stop_hook_active = raw.get("stop_hook_active").and_then(Value::as_bool);
                if let Some(m) = s(raw, "last_assistant_message") {
                    ev.output_fp = Some(text::output_fingerprint(m));
                }
            }
            _ => {}
        }
        if let Some(tool) = s(raw, "tool_name") {
            ev.tool_name = Some(tool.to_string());
            let input = raw.get("tool_input").cloned().unwrap_or(Value::Null);
            apply_tool_input(&mut ev, tool_kind_for_name(tool), tool, &input);
        }
        match et {
            EventType::PreToolUse => ev.status = ExecStatus::Pending,
            EventType::PostToolUse => {
                let resp = raw.get("tool_response").cloned().unwrap_or(Value::Null);
                if let Some(err) = response_failure(&resp) {
                    set_failure(&mut ev, &err);
                } else if resp.get("interrupted").and_then(Value::as_bool) == Some(true) {
                    ev.status = ExecStatus::Interrupted;
                } else {
                    ev.status = ExecStatus::Success;
                    ev.output_fp = Some(text::output_fingerprint(&response_text(&resp)));
                }
                if let Some(t) = resp.get("totalTokens").and_then(Value::as_u64) {
                    ev.tokens = Some(t);
                }
            }
            EventType::PostToolUseFailure => {
                if raw.get("is_interrupt").and_then(Value::as_bool) == Some(true) {
                    ev.status = ExecStatus::Interrupted;
                } else {
                    let err = s(raw, "error").unwrap_or("");
                    set_failure(&mut ev, err);
                }
            }
            _ => {}
        }
        ev.validate().map_err(AdapterError::Invalid)?;
        Ok(ev)
    }

    /// Render the engine decision as Claude Code hook stdout JSON.
    /// Returns `None` when nothing should be printed (pure observation).
    pub fn render(event_type: EventType, actions: &[Action]) -> Option<Value> {
        let mut out = serde_json::Map::new();
        let mut agent_msgs: Vec<&str> = Vec::new();
        let mut user_msgs: Vec<&str> = Vec::new();
        let mut deny: Option<&str> = None;
        let mut stop_block: Option<&str> = None;
        let mut context: Option<&str> = None;
        for a in actions {
            match a.kind {
                ActionKind::Nudge | ActionKind::StrategyReset => agent_msgs.push(&a.message),
                ActionKind::Deny => deny = Some(&a.message),
                ActionKind::StopBlock => stop_block = Some(&a.message),
                ActionKind::Advisory | ActionKind::StopAdvisory | ActionKind::Escalate => {
                    user_msgs.push(&a.message)
                }
                ActionKind::ContextRestore => context = Some(&a.message),
                ActionKind::Observe => {}
            }
        }
        match event_type {
            EventType::PreToolUse => {
                if let Some(reason) = deny {
                    out.insert(
                        "hookSpecificOutput".into(),
                        json!({"hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": reason}),
                    );
                }
            }
            EventType::PostToolUse | EventType::PostToolUseFailure => {
                if !agent_msgs.is_empty() {
                    // Documented: the tool already ran; `block` only feeds `reason` back to Claude.
                    out.insert("decision".into(), json!("block"));
                    out.insert("reason".into(), json!(agent_msgs.join("\n\n")));
                }
            }
            EventType::Stop | EventType::SubagentStop => {
                if let Some(reason) = stop_block {
                    out.insert("decision".into(), json!("block"));
                    out.insert("reason".into(), json!(reason));
                }
            }
            EventType::SessionStart => {
                if let Some(c) = context {
                    out.insert(
                        "hookSpecificOutput".into(),
                        json!({"hookEventName": "SessionStart", "additionalContext": c}),
                    );
                }
            }
            _ => {}
        }
        if !user_msgs.is_empty() {
            out.insert("systemMessage".into(), json!(user_msgs.join("\n")));
        }
        if out.is_empty() {
            None
        } else {
            Some(Value::Object(out))
        }
    }
}

// ---------------------------------------------------------------- Antigravity

pub mod antigravity {
    use super::*;

    pub const PROVIDER: &str = "google";
    pub const ADAPTER: &str = "antigravity";

    pub fn normalize(raw: &Value, now_ms: i64) -> Result<Event, AdapterError> {
        if !raw.is_object() {
            return Err(AdapterError::NotAnObject);
        }
        let hook = s(raw, "hookEventName").ok_or(AdapterError::Missing("hookEventName"))?;
        let session = s(raw, "conversationId").ok_or(AdapterError::Missing("conversationId"))?;
        let et = match hook {
            "SessionStart" => EventType::SessionStart,
            "PreToolUse" => EventType::PreToolUse,
            "PostToolUse" if s(raw, "error").is_some_and(|e| !e.is_empty()) => {
                EventType::PostToolUseFailure
            }
            "PostToolUse" => EventType::PostToolUse,
            "PreInvocation" if raw.get("invocationNum").and_then(Value::as_u64) == Some(0) => {
                EventType::UserPrompt
            }
            "PreInvocation" | "PostInvocation" => EventType::Other,
            "Stop" => EventType::Stop,
            _ => EventType::Other,
        };
        let mut ev = Event::new(session, PROVIDER, ADAPTER, et);
        ev.event_id = event_id(raw, session, hook);
        ev.timestamp_ms = now_ms;
        ev.cwd = s(raw, "cwd").map(str::to_string);
        ev.source_ref = s(raw, "transcriptPath").map(|_| format!("antigravity:{hook}"));
        if et == EventType::UserPrompt {
            ev.detail = s(raw, "lastUserInput").and_then(repeat_detail);
        }
        if et == EventType::Stop {
            ev.stop_hook_active = raw.get("continuationActive").and_then(Value::as_bool);
        }
        if let Some(call) = raw.get("toolCall") {
            if let Some(tool) = s(call, "name") {
                ev.tool_name = Some(tool.to_string());
                ev.tool_call_id = s(call, "id").map(str::to_string);
                let input = call.get("args").cloned().unwrap_or(Value::Null);
                apply_tool_input(&mut ev, tool_kind_for_name(tool), tool, &input);
            }
        }
        match et {
            EventType::PreToolUse => ev.status = ExecStatus::Pending,
            EventType::PostToolUse => ev.status = ExecStatus::Success,
            EventType::PostToolUseFailure => set_failure(&mut ev, s(raw, "error").unwrap_or("")),
            _ => {}
        }
        ev.validate().map_err(AdapterError::Invalid)?;
        Ok(ev)
    }

    pub fn render(event_type: EventType, actions: &[Action]) -> Option<Value> {
        let mut deny = None;
        let mut stop = None;
        let mut messages = Vec::new();
        let mut errors = Vec::new();
        for a in actions {
            match a.kind {
                ActionKind::Deny => deny = Some(a.message.as_str()),
                ActionKind::StopBlock => stop = Some(a.message.as_str()),
                ActionKind::Escalate => errors.push(a.message.as_str()),
                ActionKind::Nudge
                | ActionKind::StrategyReset
                | ActionKind::ContextRestore
                | ActionKind::Advisory => messages.push(a.message.as_str()),
                ActionKind::StopAdvisory | ActionKind::Observe => {}
            }
        }
        match event_type {
            EventType::PreToolUse => {
                deny.map(|m| json!({"decision":"deny","reason":m}))
                    .or_else(|| {
                        if messages.is_empty() {
                            None
                        } else {
                            Some(json!({"decision":"allow","reason":messages.join("\n\n")}))
                        }
                    })
            }
            EventType::Stop => stop.map(|m| json!({"decision":"continue","reason":m})),
            EventType::SessionStart | EventType::UserPrompt | EventType::Other => {
                if !errors.is_empty() {
                    Some(
                        json!({"injectSteps":[{"errorMessage":{"userMessage":errors.join("\n\n")}}]}),
                    )
                } else if !messages.is_empty() {
                    Some(
                        json!({"injectSteps":[{"systemMessage":{"systemMessage":messages.join("\n\n")}}]}),
                    )
                } else {
                    None
                }
            }
            EventType::PostToolUse | EventType::PostToolUseFailure => None,
            _ => None,
        }
    }
}

#[cfg(test)]
mod antigravity_tests {
    use super::antigravity::{normalize, render};
    use super::*;
    fn action(kind: ActionKind, message: &str) -> Action {
        Action {
            kind,
            level: 1,
            message: message.into(),
            finding_key: None,
        }
    }
    #[test]
    fn normalizes_contract_events_and_never_keeps_prompt() {
        let base = json!({"conversationId":"c","cwd":"/w","hookEventName":"SessionStart"});
        assert_eq!(
            normalize(&base, 1).unwrap().event_type,
            EventType::SessionStart
        );
        let pre = json!({"conversationId":"c","hookEventName":"PreToolUse","toolCall":{"id":"i","name":"run_command","args":{"CommandLine":"npm test","Cwd":"/w"}}});
        let e = normalize(&pre, 2).unwrap();
        assert_eq!(e.event_type, EventType::PreToolUse);
        assert_eq!(e.category, Some(OpCategory::Shell));
        let edit = json!({"conversationId":"c","cwd":"/w","hookEventName":"PreToolUse","toolCall":{"name":"edit_file","args":{"TargetFile":"/w/a.rs"}}});
        assert_eq!(
            normalize(&edit, 2).unwrap().target_path.as_deref(),
            Some("a.rs")
        );
        let view = json!({"conversationId":"c","cwd":"/w","hookEventName":"PreToolUse","toolCall":{"name":"view_file","args":{"AbsolutePath":"/w/b"}}});
        assert_eq!(
            normalize(&view, 2).unwrap().category,
            Some(OpCategory::FileRead)
        );
        let post = json!({"conversationId":"c","hookEventName":"PostToolUse","toolCall":{"name":"run_command","args":{"CommandLine":"true"}}});
        let e = normalize(&post, 2).unwrap();
        assert_eq!(e.status, ExecStatus::Success);
        assert!(e.output_fp.is_none());
        let fail =
            json!({"conversationId":"c","hookEventName":"PostToolUse","error":"exit status 1"});
        assert_eq!(
            normalize(&fail, 2).unwrap().event_type,
            EventType::PostToolUseFailure
        );
        let prompt = json!({"conversationId":"c","hookEventName":"PreInvocation","invocationNum":0,"lastUserInput":"run this 3 times"});
        let e = normalize(&prompt, 3).unwrap();
        assert_eq!(e.event_type, EventType::UserPrompt);
        assert_eq!(e.detail.as_deref(), Some("repeat_requested:3"));
        assert!(!serde_json::to_string(&e).unwrap().contains("run this"));
        let other =
            json!({"conversationId":"c","hookEventName":"PostInvocation","invocationNum":1});
        assert_eq!(normalize(&other, 4).unwrap().event_type, EventType::Other);
        let stop = json!({"conversationId":"c","hookEventName":"Stop","continuationActive":true});
        assert_eq!(normalize(&stop, 5).unwrap().stop_hook_active, Some(true));
        assert!(normalize(&json!(null), 1).is_err());
    }
    #[test]
    fn renders_only_contract_keys() {
        assert_eq!(
            render(
                EventType::PreToolUse,
                &[action(ActionKind::Deny, "blocked")]
            )
            .unwrap(),
            json!({"decision":"deny","reason":"blocked"})
        );
        assert_eq!(
            render(
                EventType::UserPrompt,
                &[
                    action(ActionKind::Nudge, "one"),
                    action(ActionKind::Advisory, "two")
                ]
            )
            .unwrap(),
            json!({"injectSteps":[{"systemMessage":{"systemMessage":"one\n\ntwo"}}]})
        );
        assert_eq!(
            render(
                EventType::Stop,
                &[action(ActionKind::StopBlock, "continue")]
            )
            .unwrap(),
            json!({"decision":"continue","reason":"continue"})
        );
        assert!(render(EventType::PostToolUse, &[action(ActionKind::Nudge, "x")]).is_none());
    }
}

// ---------------------------------------------------------------- Generic

/// Generic JSON-lines adapter for custom agents and other CLIs.
///
/// Input (one object per line):
/// `{"session_id", "event": "session_start|user_prompt|tool_start|tool_end|stop|subagent_stop|compact|session_end",
///   "tool": "name", "kind": "shell|read|write|edit|search|web_search|web_fetch|delegate|plan|other",
///   "input": {...}, "status": "success|failure|interrupted", "error": "...", "output": "...",
///   "cwd": "...", "call_id": "...", "duration_ms": n, "tokens": n, "id": "..."}`
pub mod generic {
    use super::*;

    pub const ADAPTER: &str = "generic";

    pub fn normalize(raw: &Value, now_ms: i64) -> Result<Event, AdapterError> {
        if !raw.is_object() {
            return Err(AdapterError::NotAnObject);
        }
        let session = s(raw, "session_id").ok_or(AdapterError::Missing("session_id"))?;
        let kind = s(raw, "event").ok_or(AdapterError::Missing("event"))?;
        let et = match kind {
            "session_start" => EventType::SessionStart,
            "user_prompt" => EventType::UserPrompt,
            "tool_start" => EventType::PreToolUse,
            "tool_end" => match s(raw, "status") {
                Some("failure") => EventType::PostToolUseFailure,
                _ => EventType::PostToolUse,
            },
            "stop" => EventType::Stop,
            "subagent_start" => EventType::SubagentStart,
            "subagent_stop" => EventType::SubagentStop,
            "compact" => EventType::PreCompact,
            "session_end" => EventType::SessionEnd,
            other => return Err(AdapterError::Invalid(format!("unknown event `{other}`"))),
        };
        let provider = s(raw, "provider").unwrap_or("custom");
        let mut ev = Event::new(session, provider, ADAPTER, et);
        ev.event_id = match s(raw, "id") {
            Some(id) => hash(&["gid", session, id]),
            None => event_id(raw, session, kind),
        };
        ev.timestamp_ms = raw
            .get("timestamp_ms")
            .and_then(Value::as_i64)
            .unwrap_or(now_ms);
        ev.cwd = s(raw, "cwd").map(str::to_string);
        ev.tool_call_id = s(raw, "call_id").map(str::to_string);
        ev.duration_ms = raw.get("duration_ms").and_then(Value::as_u64);
        ev.tokens = raw.get("tokens").and_then(Value::as_u64);
        ev.agent_id = s(raw, "agent_id").map(str::to_string);
        ev.parent_session_id = s(raw, "parent_session_id").map(str::to_string);
        ev.task_identifier = s(raw, "task_id").map(str::to_string);
        if et == EventType::UserPrompt {
            ev.detail = s(raw, "prompt").and_then(repeat_detail);
            if ev.detail.is_none()
                && raw.get("repeat_requested").and_then(Value::as_bool) == Some(true)
            {
                ev.detail = Some("repeat_requested".into());
            }
        }
        if let Some(tool) = s(raw, "tool") {
            ev.tool_name = Some(tool.to_string());
            let tk = s(raw, "kind")
                .and_then(tool_kind_from_hint)
                .unwrap_or_else(|| tool_kind_for_name(tool));
            let input = raw.get("input").cloned().unwrap_or(Value::Null);
            apply_tool_input(&mut ev, tk, tool, &input);
        }
        match et {
            EventType::PreToolUse => ev.status = ExecStatus::Pending,
            EventType::PostToolUse => {
                if s(raw, "status") == Some("interrupted") {
                    ev.status = ExecStatus::Interrupted;
                } else {
                    ev.status = ExecStatus::Success;
                    ev.output_fp = Some(text::output_fingerprint(s(raw, "output").unwrap_or("")));
                }
            }
            EventType::PostToolUseFailure => set_failure(&mut ev, s(raw, "error").unwrap_or("")),
            EventType::SubagentStop => {
                ev.output_fp = s(raw, "output").map(text::output_fingerprint);
                ev.agent_type = s(raw, "agent_type").map(str::to_string);
            }
            _ => {}
        }
        ev.validate().map_err(AdapterError::Invalid)?;
        Ok(ev)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_post_failure_documented_example() {
        let raw = json!({
            "session_id": "abc123", "cwd": "/home/user/my-project", "hook_event_name": "PostToolUseFailure",
            "tool_name": "Bash", "tool_input": {"command": "npm test", "description": "Run test suite"},
            "tool_use_id": "toolu_01ABC123", "error": "Exit code 1\nError: Cannot find module 'express'",
            "is_interrupt": false, "duration_ms": 4187
        });
        let ev = claude_code::normalize(&raw, 0).unwrap();
        assert_eq!(ev.event_type, EventType::PostToolUseFailure);
        assert_eq!(ev.status, ExecStatus::Failure);
        assert_eq!(ev.exit_code, Some(1));
        assert_eq!(ev.error_class.as_deref(), Some("module_not_found"));
        assert_eq!(ev.shell_kind, Some(ShellKind::Verify));
        assert_eq!(ev.duration_ms, Some(4187));
    }

    #[test]
    fn claude_write_and_edit() {
        let w = json!({"session_id":"s","cwd":"/p","hook_event_name":"PostToolUse","tool_name":"Write",
            "tool_input":{"file_path":"/p/a.txt","content":"x"},"tool_response":{"filePath":"/p/a.txt","type":"create"}});
        let ev = claude_code::normalize(&w, 0).unwrap();
        assert_eq!(ev.target_path.as_deref(), Some("a.txt"));
        assert_eq!(ev.category, Some(OpCategory::FileWrite));
        let e1 = json!({"session_id":"s","cwd":"/p","hook_event_name":"PostToolUse","tool_name":"Edit",
            "tool_input":{"file_path":"/p/a.rs","old_string":"A","new_string":"B"},"tool_response":{}});
        let e2 = json!({"session_id":"s","cwd":"/p","hook_event_name":"PostToolUse","tool_name":"Edit",
            "tool_input":{"file_path":"/p/a.rs","old_string":"B","new_string":"A"},"tool_response":{}});
        let a = claude_code::normalize(&e1, 0).unwrap();
        let b = claude_code::normalize(&e2, 0).unwrap();
        assert_eq!(a.inverse_fp, b.content_fp);
    }

    #[test]
    fn bare_exit_codes_do_not_share_a_root_error() {
        let f = |cmd: &str| {
            let raw = json!({"session_id":"s","cwd":"/p","hook_event_name":"PostToolUseFailure","tool_name":"Bash",
                "tool_input":{"command":cmd},"error":"Exit code 1"});
            claude_code::normalize(&raw, 0).unwrap().error_fp
        };
        assert_ne!(f("grep -r foo src"), f("pkill -f bar"));
        assert_eq!(f("grep -r foo src"), f("grep -r foo src"));
    }

    #[test]
    fn shell_write_targets_match_edit_paths() {
        let sh = json!({"session_id":"s","cwd":"/p","hook_event_name":"PostToolUse","tool_name":"Bash",
            "tool_input":{"command":"cd src && sed -i 's/a/b/' a.rs"},"tool_response":{}});
        let ev = claude_code::normalize(&sh, 0).unwrap();
        assert_eq!(ev.target_path.as_deref(), Some("src/a.rs"));
        assert_eq!(ev.shell_kind, Some(ShellKind::Mutate));
        let ed = json!({"session_id":"s","cwd":"/p","hook_event_name":"PostToolUse","tool_name":"Edit",
            "tool_input":{"file_path":"/p/src/a.rs","old_string":"A","new_string":"B"},"tool_response":{}});
        assert_eq!(
            claude_code::normalize(&ed, 0).unwrap().target_path,
            ev.target_path
        );
    }

    #[test]
    fn rejects_malformed() {
        assert!(claude_code::normalize(&json!([1, 2]), 0).is_err());
        assert!(claude_code::normalize(&json!({"session_id": "x"}), 0).is_err());
        let ctrl = json!({"session_id": "a\u{0007}b", "hook_event_name": "Stop"});
        assert!(claude_code::normalize(&ctrl, 0).is_err());
    }

    #[test]
    fn secrets_not_in_preview() {
        let raw = json!({"session_id":"s","hook_event_name":"PreToolUse","tool_name":"Bash",
            "tool_input":{"command":"curl -H 'Authorization: Bearer SUPERSECRET' https://api.x"}});
        let ev = claude_code::normalize(&raw, 0).unwrap();
        let ser = serde_json::to_string(&ev).unwrap();
        assert!(!ser.contains("SUPERSECRET"));
    }
}
