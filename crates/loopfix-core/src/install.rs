//! Claude Code settings.json registration. Only handlers LOOPFIX added
//! (identified by their command) are ever touched; all other settings are preserved.

use serde_json::{json, Map, Value};

pub const HOOK_EVENTS: &[(&str, bool)] = &[
    // (event, is_tool_event -> uses matcher)
    ("SessionStart", false),
    ("UserPromptSubmit", false),
    ("PreToolUse", true),
    ("PostToolUse", true),
    ("PostToolUseFailure", true),
    ("Stop", false),
    ("SubagentStop", false),
    ("PreCompact", false),
    ("SessionEnd", false),
];

pub const MARKER: &str = "hook claude-code";

pub fn is_loopfix_handler(h: &Value) -> bool {
    h.get("command")
        .and_then(Value::as_str)
        .is_some_and(|c| c.contains("loopfix") && c.contains(MARKER))
}

/// Shell-quote a path for the `command` string.
pub fn quote(path: &str) -> String {
    if path
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-+:".contains(c))
    {
        path.to_string()
    } else {
        format!("'{}'", path.replace('\'', "'\\''"))
    }
}

/// Remove LOOPFIX handlers; drop matcher groups / events that become empty
/// only if LOOPFIX emptied them. Returns number of handlers removed.
pub fn uninstall(settings: &mut Value) -> usize {
    let Some(hooks) = settings.get_mut("hooks").and_then(Value::as_object_mut) else {
        return 0;
    };
    let mut removed = 0;
    let events: Vec<String> = hooks.keys().cloned().collect();
    for ev in events {
        let Some(groups) = hooks.get_mut(&ev).and_then(Value::as_array_mut) else {
            continue;
        };
        let mut emptied_groups = false;
        for g in groups.iter_mut() {
            if let Some(hs) = g.get_mut("hooks").and_then(Value::as_array_mut) {
                let before = hs.len();
                hs.retain(|h| !is_loopfix_handler(h));
                let r = before - hs.len();
                if r > 0 && hs.is_empty() {
                    emptied_groups = true;
                }
                removed += r;
            }
        }
        if emptied_groups {
            groups.retain(|g| {
                g.get("hooks")
                    .and_then(Value::as_array)
                    .is_none_or(|h| !h.is_empty())
            });
            if groups.is_empty() {
                hooks.remove(&ev);
            }
        }
    }
    if hooks.is_empty() {
        if let Some(o) = settings.as_object_mut() {
            o.remove("hooks");
        }
    }
    removed
}

/// Idempotently register LOOPFIX for all supported hook events.
pub fn install(settings: &mut Value, command: &str, timeout_s: u64) -> Result<usize, String> {
    if !settings.is_object() {
        return Err("settings file top level is not a JSON object".into());
    }
    uninstall(settings);
    let obj = settings.as_object_mut().unwrap();
    let hooks = obj
        .entry("hooks")
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(hooks) = hooks.as_object_mut() else {
        return Err("`hooks` in settings is not an object".into());
    };
    let mut added = 0;
    for (ev, tool) in HOOK_EVENTS {
        let entry = hooks.entry(*ev).or_insert_with(|| Value::Array(vec![]));
        let Some(arr) = entry.as_array_mut() else {
            return Err(format!("`hooks.{ev}` is not an array"));
        };
        let handler = json!({"type": "command", "command": command, "timeout": timeout_s});
        let group = if *tool {
            json!({"matcher": "*", "hooks": [handler]})
        } else {
            json!({"hooks": [handler]})
        };
        arr.push(group);
        added += 1;
    }
    Ok(added)
}

pub fn installed_count(settings: &Value) -> usize {
    settings
        .get("hooks")
        .and_then(Value::as_object)
        .map(|h| {
            h.values()
                .filter_map(Value::as_array)
                .flatten()
                .filter_map(|g| g.get("hooks").and_then(Value::as_array))
                .flatten()
                .filter(|x| is_loopfix_handler(x))
                .count()
        })
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_preserves_and_uninstall_restores() {
        let original = json!({
            "model": "opus",
            "permissions": {"allow": ["Bash(ls:*)"]},
            "hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "/x/guard.sh"}]}]}
        });
        let mut s = original.clone();
        install(&mut s, "/usr/bin/loopfix hook claude-code", 10).unwrap();
        install(&mut s, "/usr/bin/loopfix hook claude-code", 10).unwrap(); // idempotent
        assert_eq!(installed_count(&s), HOOK_EVENTS.len());
        assert_eq!(s["permissions"], original["permissions"]);
        assert_eq!(
            s["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
            "/x/guard.sh"
        );
        let removed = uninstall(&mut s);
        assert_eq!(removed, HOOK_EVENTS.len());
        assert_eq!(s, original);
    }

    #[test]
    fn uninstall_on_empty_is_noop() {
        let mut s = json!({"a": 1});
        assert_eq!(uninstall(&mut s), 0);
        assert_eq!(s, json!({"a": 1}));
    }

    #[test]
    fn rejects_non_object() {
        assert!(install(&mut json!([1]), "loopfix hook claude-code", 10).is_err());
        assert!(install(&mut json!({"hooks": 3}), "loopfix hook claude-code", 10).is_err());
    }

    #[test]
    fn quoting() {
        assert_eq!(quote("/usr/bin/loopfix"), "/usr/bin/loopfix");
        assert_eq!(quote("/home/a b/loopfix"), "'/home/a b/loopfix'");
    }
}
