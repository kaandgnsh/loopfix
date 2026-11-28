//! Claude Code session transcripts (`~/.claude/projects/<project>/<session>.jsonl`) →
//! the hook payloads the live adapter receives. This lets `loopfix audit` run every
//! detector over past sessions without any hook installed.
//!
//! Mapping: a user prompt → `UserPromptSubmit`; an assistant `tool_use` block →
//! `PreToolUse`; its `tool_result` → `PostToolUse` or `PostToolUseFailure`; a
//! `compact_boundary` → `PreCompact`; an assistant message that ends the turn → `Stop`.
//! Subagent (sidechain) records are skipped. Unknown record types are ignored.

use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

/// Milliseconds since the Unix epoch for an RFC 3339 UTC timestamp
/// (`2026-11-28T02:35:44.950Z`). Returns `None` for anything else.
pub fn parse_ts_ms(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, sec) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let mut ms = 0;
    if b.get(19) == Some(&b'.') {
        let frac: String = s[20..].chars().take_while(char::is_ascii_digit).collect();
        let f3 = format!("{:0<3}", &frac[..frac.len().min(3)]);
        ms = f3.parse::<i64>().ok()?;
    }
    // Days from civil (Howard Hinnant's algorithm).
    let yy = if mo <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 24 + h) * 60 + mi) * 60_000 + sec * 1000 + ms)
}

fn text_of(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Converts one transcript's JSON lines into hook payload lines (with `_loopfix_ts_ms`).
/// Returns `(session_id, lines)`; the session id is empty if none was found.
pub fn to_hook_lines(content: &str) -> (String, Vec<Value>) {
    let mut out = Vec::new();
    let mut session = String::new();
    // tool_use_id → (tool name, input) for pairing results with their calls
    let mut pending: BTreeMap<String, (String, Value)> = BTreeMap::new();
    let mut started = false;
    // One Stop per assistant message: Claude Code writes each content block as its own record.
    let mut stopped_msg = String::new();
    for line in content.lines() {
        let Ok(o) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if o.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let ty = o.get("type").and_then(Value::as_str).unwrap_or("");
        if !matches!(ty, "user" | "assistant" | "system") {
            continue;
        }
        let Some(ts) = o
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_ts_ms)
        else {
            continue;
        };
        if session.is_empty() {
            if let Some(s) = o.get("sessionId").and_then(Value::as_str) {
                session = s.to_string();
            }
        }
        let cwd = o.get("cwd").and_then(Value::as_str).unwrap_or("");
        let base = |hook: &str| -> Map<String, Value> {
            let mut m = Map::new();
            m.insert("session_id".into(), json!(session));
            m.insert("cwd".into(), json!(cwd));
            m.insert("hook_event_name".into(), json!(hook));
            m.insert("_loopfix_ts_ms".into(), json!(ts));
            m
        };
        if !started {
            let mut m = base("SessionStart");
            m.insert("source".into(), json!("startup"));
            out.push(Value::Object(m));
            started = true;
        }
        let msg = o.get("message");
        let content = msg.and_then(|m| m.get("content"));
        match ty {
            "system" => {
                match o.get("subtype").and_then(Value::as_str) {
                    Some("compact_boundary") => {
                        let mut m = base("PreCompact");
                        m.insert("trigger".into(), json!("auto"));
                        out.push(Value::Object(m));
                    }
                    // A slash command typed by the user is user input too.
                    Some("local_command") => {
                        let mut m = base("UserPromptSubmit");
                        m.insert("prompt".into(), json!(""));
                        out.push(Value::Object(m));
                    }
                    _ => {}
                }
            }
            "assistant" => {
                let mut used_tool = false;
                if let Some(Value::Array(blocks)) = content {
                    for b in blocks {
                        if b.get("type").and_then(Value::as_str) != Some("tool_use") {
                            continue;
                        }
                        used_tool = true;
                        let id = b
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let name = b
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let input = b.get("input").cloned().unwrap_or(Value::Null);
                        let mut m = base("PreToolUse");
                        m.insert("tool_name".into(), json!(name));
                        m.insert("tool_input".into(), input.clone());
                        m.insert("tool_use_id".into(), json!(id));
                        out.push(Value::Object(m));
                        pending.insert(id, (name, input));
                    }
                }
                // `stop_sequence` marks synthetic replies (e.g. after a local command), not a turn end.
                let ended = msg
                    .and_then(|m| m.get("stop_reason"))
                    .and_then(Value::as_str)
                    == Some("end_turn");
                let id = msg
                    .and_then(|m| m.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if ended && !used_tool && (id.is_empty() || id != stopped_msg) {
                    stopped_msg = id.to_string();
                    let mut m = base("Stop");
                    m.insert("stop_hook_active".into(), json!(false));
                    out.push(Value::Object(m));
                }
            }
            "user" => {
                if o.get("isMeta").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                match content {
                    Some(Value::String(s)) => {
                        // Command wrappers and notifications are input too, but their text is not a prompt.
                        let mut m = base("UserPromptSubmit");
                        m.insert(
                            "prompt".into(),
                            json!(if s.starts_with('<') { "" } else { s.as_str() }),
                        );
                        out.push(Value::Object(m));
                    }
                    Some(Value::Array(blocks)) => {
                        let mut prompt = Vec::new();
                        for b in blocks {
                            match b.get("type").and_then(Value::as_str) {
                                Some("tool_result") => {
                                    let id =
                                        b.get("tool_use_id").and_then(Value::as_str).unwrap_or("");
                                    let Some((name, input)) = pending.remove(id) else {
                                        continue;
                                    };
                                    let failed =
                                        b.get("is_error").and_then(Value::as_bool) == Some(true);
                                    let text = text_of(b.get("content").unwrap_or(&Value::Null));
                                    let mut m = base(if failed {
                                        "PostToolUseFailure"
                                    } else {
                                        "PostToolUse"
                                    });
                                    m.insert("tool_name".into(), json!(name));
                                    m.insert("tool_input".into(), input);
                                    m.insert("tool_use_id".into(), json!(id));
                                    if failed {
                                        m.insert("error".into(), json!(text));
                                    } else {
                                        let resp = match o.get("toolUseResult") {
                                            Some(r @ Value::Object(_)) => r.clone(),
                                            _ => json!({ "stdout": text, "content": text }),
                                        };
                                        m.insert("tool_response".into(), resp);
                                    }
                                    out.push(Value::Object(m));
                                }
                                Some("text") => {
                                    if let Some(t) = b.get("text").and_then(Value::as_str) {
                                        prompt.push(if t.starts_with('<') {
                                            String::new()
                                        } else {
                                            t.to_string()
                                        });
                                    }
                                }
                                _ => {}
                            }
                        }
                        if !prompt.is_empty() {
                            let mut m = base("UserPromptSubmit");
                            m.insert("prompt".into(), json!(prompt.join("\n").trim()));
                            out.push(Value::Object(m));
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    (session, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_parse() {
        assert_eq!(parse_ts_ms("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(
            parse_ts_ms("2026-11-28T02:35:44.950Z"),
            Some(1_795_833_344_950)
        );
        assert_eq!(parse_ts_ms("2000-03-01T00:00:01Z"), Some(951_868_801_000));
        assert_eq!(parse_ts_ms("yesterday"), None);
    }

    #[test]
    fn transcript_maps_to_hook_events() {
        let t = [
            r#"{"type":"user","sessionId":"s1","cwd":"/p","timestamp":"2026-01-01T00:00:00.000Z","message":{"role":"user","content":"run the tests"}}"#,
            r#"{"type":"assistant","sessionId":"s1","cwd":"/p","timestamp":"2026-01-01T00:00:01.000Z","message":{"stop_reason":"tool_use","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"npm test"}}]}}"#,
            r#"{"type":"user","sessionId":"s1","cwd":"/p","timestamp":"2026-01-01T00:00:02.000Z","message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":true,"content":"Exit code 1\nboom"}]}}"#,
            r#"{"type":"assistant","isSidechain":true,"sessionId":"s1","timestamp":"2026-01-01T00:00:02.500Z","message":{"content":[{"type":"tool_use","id":"x","name":"Bash","input":{}}]}}"#,
            r#"{"type":"system","subtype":"compact_boundary","sessionId":"s1","cwd":"/p","timestamp":"2026-01-01T00:00:03.000Z"}"#,
            r#"{"type":"assistant","sessionId":"s1","cwd":"/p","timestamp":"2026-01-01T00:00:04.000Z","message":{"stop_reason":"end_turn","content":[{"type":"text","text":"done"}]}}"#,
        ]
        .join("\n");
        let (sid, lines) = to_hook_lines(&t);
        assert_eq!(sid, "s1");
        let hooks: Vec<&str> = lines
            .iter()
            .map(|l| l["hook_event_name"].as_str().unwrap())
            .collect();
        assert_eq!(
            hooks,
            [
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PostToolUseFailure",
                "PreCompact",
                "Stop"
            ]
        );
        assert_eq!(lines[3]["error"], "Exit code 1\nboom");
        assert_eq!(lines[3]["tool_input"]["command"], "npm test");
    }
}
