//! End-to-end tests of the `loopfix` binary: hook protocol, persistence,
//! concurrency, fail-open behavior, install/uninstall and replay.

use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_loopfix");

fn tmpdir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("loopfix-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn cmd(home: &Path) -> Command {
    let mut c = Command::new(BIN);
    c.env("LOOPFIX_HOME", home.join("data"))
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env_remove("LOOPFIX_PROFILE")
        .env_remove("LOOPFIX_DISABLE")
        .env_remove("LOOPFIX_CONFIG")
        .env_remove("CLAUDE_CONFIG_DIR");
    c
}

fn hook(home: &Path, payload: &str) -> (i32, String, String) {
    let mut child = cmd(home)
        .args(["hook", "claude-code"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into(),
        String::from_utf8_lossy(&out.stderr).into(),
    )
}

fn pre(sid: &str, id: &str, cmdline: &str) -> String {
    json!({"session_id": sid, "cwd": "/w", "hook_event_name": "PreToolUse", "tool_name": "Bash",
           "tool_input": {"command": cmdline}, "tool_use_id": id})
    .to_string()
}
fn fail(sid: &str, id: &str, cmdline: &str, ts: &str) -> String {
    json!({"session_id": sid, "cwd": "/w", "hook_event_name": "PostToolUseFailure", "tool_name": "Bash",
           "tool_input": {"command": cmdline}, "tool_use_id": id,
           "error": format!("Exit code 1\n[{ts}] Error: Cannot find module 'express'")}).to_string()
}

#[test]
fn hook_detects_nudges_then_blocks_then_lifts_after_change() {
    let home = tmpdir("flow");
    let sid = "sess-flow";
    let mut responses = Vec::new();
    for i in 0..4 {
        let id = format!("t{i}");
        let (c, o, _) = hook(&home, &pre(sid, &id, "npm test"));
        assert_eq!(c, 0);
        assert!(o.trim().is_empty(), "attempt {i} must not be blocked: {o}");
        let (c, o, _) = hook(&home, &fail(sid, &id, "npm test", &format!("10:0{i}:00")));
        assert_eq!(c, 0);
        responses.push(o);
    }
    // 3rd identical failure -> advisory nudge through PostToolUseFailure decision/reason
    let nudge: Value = serde_json::from_str(responses[2].trim()).expect("nudge json");
    assert_eq!(nudge["decision"], "block");
    assert!(nudge["reason"]
        .as_str()
        .unwrap()
        .contains("exact_repetition"));

    // 5th attempt is denied before execution
    let (_, o, _) = hook(&home, &pre(sid, "t4", "npm test"));
    let deny: Value = serde_json::from_str(o.trim()).expect("deny json");
    assert_eq!(deny["hookSpecificOutput"]["permissionDecision"], "deny");
    assert_eq!(deny["hookSpecificOutput"]["hookEventName"], "PreToolUse");

    // A different command is never blocked
    let (_, o, _) = hook(&home, &pre(sid, "t5", "cat package.json"));
    assert!(o.trim().is_empty());

    // Changing the workspace (installing the dependency) lifts the block
    let install = json!({"session_id": sid, "cwd": "/w", "hook_event_name": "PostToolUse", "tool_name": "Bash",
        "tool_input": {"command": "npm install express"}, "tool_use_id": "t6", "tool_response": {"stdout": "added 1 package"}}).to_string();
    hook(&home, &install);
    let (_, o, _) = hook(&home, &pre(sid, "t7", "npm test"));
    assert!(
        o.trim().is_empty(),
        "block must lift after a workspace change: {o}"
    );

    // State persisted with fingerprints, not raw error text
    let report = cmd(&home)
        .args(["report", "--session", sid, "--json"])
        .output()
        .unwrap();
    assert!(report.status.success());
    let st: Value = serde_json::from_slice(&report.stdout).unwrap();
    assert_eq!(st["stats"]["denials"], 1);
    let events =
        std::fs::read_to_string(home.join("data/sessions").join(sid).join("events.jsonl")).unwrap();
    assert!(
        !events.contains("Cannot find module"),
        "raw error text must not be persisted"
    );
}

#[test]
fn breaker_budget_is_bounded_and_escalates() {
    let home = tmpdir("budget");
    let sid = "sess-budget";
    let mut denies = 0;
    let mut escalated = false;
    for i in 0..12 {
        let id = format!("t{i}");
        let (_, o, _) = hook(&home, &pre(sid, &id, "./run.sh"));
        if o.contains("\"deny\"") {
            denies += 1;
            continue; // a denied call does not run
        }
        if o.contains("systemMessage") {
            escalated = true;
        }
        hook(&home, &fail(sid, &id, "./run.sh", "10:00:00"));
    }
    assert!(
        (1..=2).contains(&denies),
        "denials must respect max_denials_per_operation, got {denies}"
    );
    assert!(
        escalated,
        "after the budget is exhausted the user must be told"
    );
}

#[test]
fn stop_is_never_blocked_in_balanced_and_never_when_stop_hook_active() {
    let home = tmpdir("stop");
    let sid = "sess-stop";
    let f = json!({"session_id": sid, "cwd": "/w", "hook_event_name": "PostToolUseFailure", "tool_name": "Bash",
        "tool_input": {"command": "cargo test"}, "tool_use_id": "a", "error": "Exit code 101\ntest result: FAILED. 1 failed"}).to_string();
    hook(&home, &f);
    let (_, o, _) = hook(
        &home,
        &json!({"session_id": sid, "hook_event_name": "Stop", "stop_hook_active": false})
            .to_string(),
    );
    let v: Value = serde_json::from_str(o.trim()).unwrap();
    assert!(
        v.get("decision").is_none(),
        "balanced profile must not block Stop"
    );
    assert!(v["systemMessage"].as_str().unwrap().contains("premature"));

    // aggressive: blocks once, never when stop_hook_active, never twice per turn
    let home2 = tmpdir("stop2");
    let run = |payload: String| {
        let mut c = cmd(&home2);
        c.env("LOOPFIX_PROFILE", "aggressive")
            .args(["hook", "claude-code"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let mut ch = c.spawn().unwrap();
        ch.stdin
            .take()
            .unwrap()
            .write_all(payload.as_bytes())
            .unwrap();
        String::from_utf8(ch.wait_with_output().unwrap().stdout).unwrap()
    };
    run(f.clone());
    let o1 = run(
        json!({"session_id": sid, "hook_event_name": "Stop", "stop_hook_active": false})
            .to_string(),
    );
    assert!(o1.contains("\"decision\":\"block\""));
    let o2 = run(
        json!({"session_id": sid, "hook_event_name": "Stop", "stop_hook_active": true}).to_string(),
    );
    assert!(
        !o2.contains("\"decision\""),
        "must not block when stop_hook_active"
    );
    let o3 = run(
        json!({"session_id": sid, "hook_event_name": "Stop", "stop_hook_active": false, "x": 1})
            .to_string(),
    );
    assert!(
        !o3.contains("\"decision\""),
        "must not block twice in one turn"
    );
}

#[test]
fn malformed_input_fails_open() {
    let home = tmpdir("malformed");
    for bad in [
        "",
        "{",
        "[1,2]",
        "{\"hook_event_name\":\"Stop\"}",
        "null",
        "{\"session_id\":\"../../etc\",\"hook_event_name\":\"Stop\"}",
    ] {
        let (c, o, e) = hook(&home, bad);
        assert_eq!(c, 0, "must exit 0 for {bad:?}");
        assert!(o.trim().is_empty(), "no output for {bad:?}: {o}");
        assert!(e.trim().is_empty(), "no stderr noise for {bad:?}: {e}");
    }
    // path traversal in session id must stay inside the data dir
    assert!(!home.join("etc").exists());
    let entries: Vec<_> = std::fs::read_dir(home.join("data/sessions"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().into_string().unwrap())
        .collect();
    assert!(
        entries
            .iter()
            .all(|n| !n.contains('/') && !n.contains("..")),
        "{entries:?}"
    );
}

#[test]
fn disabled_config_is_a_noop() {
    let home = tmpdir("disabled");
    std::fs::create_dir_all(home.join("config/loopfix")).unwrap();
    std::fs::write(
        home.join("config/loopfix/config.json"),
        r#"{"enabled": false}"#,
    )
    .unwrap();
    for i in 0..6 {
        hook(&home, &fail("s", &format!("t{i}"), "npm test", "10:00:00"));
    }
    let (_, o, _) = hook(&home, &pre("s", "t9", "npm test"));
    assert!(o.trim().is_empty());
    assert!(!home.join("data/sessions/s").exists());
}

#[test]
fn concurrent_hooks_do_not_lose_events() {
    let home = tmpdir("concurrent");
    let n = 24;
    let handles: Vec<_> = (0..n)
        .map(|i| {
            let home = home.clone();
            std::thread::spawn(move || {
                let p = json!({"session_id": "par", "cwd": "/w", "hook_event_name": "PostToolUse", "tool_name": "Read",
                    "tool_input": {"file_path": format!("/w/f{i}.rs")}, "tool_use_id": format!("t{i}"),
                    "tool_response": {"file": {"content": format!("c{i}")}}}).to_string();
                hook(&home, &p).0
            })
        })
        .collect();
    for h in handles {
        assert_eq!(h.join().unwrap(), 0);
    }
    let out = cmd(&home)
        .args(["report", "--session", "par", "--json"])
        .output()
        .unwrap();
    let st: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        st["stats"]["tool_calls"], n,
        "every concurrent event must be recorded exactly once"
    );
}

#[test]
fn duplicate_delivery_is_deduplicated() {
    let home = tmpdir("dup");
    let p = fail("d", "t1", "npm test", "10:00:00");
    for _ in 0..3 {
        hook(&home, &p);
    }
    let out = cmd(&home)
        .args(["report", "--session", "d", "--json"])
        .output()
        .unwrap();
    let st: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(st["stats"]["tool_calls"], 1);
    assert_eq!(st["stats"]["duplicates"], 2);
}

#[test]
fn corrupt_state_is_quarantined_not_fatal() {
    let home = tmpdir("corrupt");
    let dir = home.join("data/sessions/c");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("state.json"), "{garbage").unwrap();
    let (c, _, _) = hook(&home, &fail("c", "t1", "npm test", "10:00:00"));
    assert_eq!(c, 0);
    let names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().into_string().unwrap())
        .collect();
    assert!(
        names.iter().any(|n| n.starts_with("state.corrupt-")),
        "{names:?}"
    );
    assert!(names.contains(&"state.json".to_string()));
}

#[cfg(unix)]
#[test]
fn storage_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let home = tmpdir("perms");
    hook(&home, &fail("p", "t1", "npm test", "10:00:00"));
    let d = std::fs::metadata(home.join("data/sessions/p"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    let f = std::fs::metadata(home.join("data/sessions/p/state.json"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(d, 0o700);
    assert_eq!(f, 0o600);
}

#[test]
fn install_and_uninstall_preserve_user_settings() {
    let home = tmpdir("install");
    let claude = home.join(".claude");
    std::fs::create_dir_all(&claude).unwrap();
    let original = json!({"model": "opus", "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "notify.sh"}]}]}});
    std::fs::write(
        claude.join("settings.json"),
        serde_json::to_string_pretty(&original).unwrap(),
    )
    .unwrap();
    let out = cmd(&home)
        .args(["install", "claude-code", "--scope", "user"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value =
        serde_json::from_str(&std::fs::read_to_string(claude.join("settings.json")).unwrap())
            .unwrap();
    assert_eq!(v["model"], "opus");
    assert_eq!(v["hooks"]["Stop"][0]["hooks"][0]["command"], "notify.sh");
    assert!(v["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap()
        .ends_with("hook claude-code"));
    let out = cmd(&home)
        .args(["uninstall", "claude-code", "--scope", "user"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: Value =
        serde_json::from_str(&std::fs::read_to_string(claude.join("settings.json")).unwrap())
            .unwrap();
    assert_eq!(v, original);
    // invalid JSON settings are never overwritten
    std::fs::write(claude.join("settings.json"), "{ broken").unwrap();
    let out = cmd(&home)
        .args(["install", "claude-code"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert_eq!(
        std::fs::read_to_string(claude.join("settings.json")).unwrap(),
        "{ broken"
    );
}

#[test]
fn replay_fail_on_findings_exit_code() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    let home = tmpdir("replay");
    let loop_ = cmd(&home)
        .args(["replay", "--fail-on-findings"])
        .arg(root.join("loops/exact_retry_failure.jsonl"))
        .output()
        .unwrap();
    assert_eq!(loop_.status.code(), Some(3));
    let legit = cmd(&home)
        .args(["replay", "--fail-on-findings"])
        .arg(root.join("legitimate-iterations/tdd_iteration.jsonl"))
        .output()
        .unwrap();
    assert_eq!(legit.status.code(), Some(0));
}

#[test]
fn audit_reads_claude_transcripts_without_hooks() {
    let home = tmpdir("audit");
    let proj = home.join(".claude/projects/-work-demo");
    std::fs::create_dir_all(&proj).unwrap();
    let mut lines = vec![
        json!({"type":"user","sessionId":"aud1","cwd":"/work/demo","timestamp":"2026-11-28T10:00:00.000Z",
        "message":{"role":"user","content":"make the build pass"}}),
    ];
    for i in 0..5 {
        let id = format!("t{i}");
        lines.push(json!({"type":"assistant","sessionId":"aud1","cwd":"/work/demo","timestamp":format!("2026-11-28T10:00:{:02}.000Z", 2 * i + 1),
            "message":{"id":format!("m{i}"),"stop_reason":"tool_use","content":[{"type":"tool_use","id":id,"name":"Bash","input":{"command":"make"}}]}}));
        lines.push(json!({"type":"user","sessionId":"aud1","cwd":"/work/demo","timestamp":format!("2026-11-28T10:00:{:02}.000Z", 2 * i + 2),
            "message":{"content":[{"type":"tool_result","tool_use_id":id,"is_error":true,"content":"Exit code 2\nmake: *** [all] Error 1"}]}}));
    }
    let body: String = lines.iter().map(|l| l.to_string() + "\n").collect();
    std::fs::write(proj.join("aud1.jsonl"), body).unwrap();

    let out = cmd(&home).args(["audit", "--json"]).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["flagged_sessions"], 1);
    let codes: Vec<&str> = v["sessions"][0]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&"A"), "findings: {codes:?}");
    // CI gate
    let gate = cmd(&home)
        .args(["audit", "--fail-on", "1"])
        .output()
        .unwrap();
    assert_eq!(gate.status.code(), Some(3));
    // Nothing is recorded: audit is read-only.
    assert!(!home.join("data/sessions").exists());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn statusline_shows_open_loop_and_stays_quiet_otherwise() {
    let home = tmpdir("statusline");
    let status = |input: &str, extra: &[&str]| {
        let mut args = vec!["statusline", "--no-color"];
        args.extend_from_slice(extra);
        let mut child = cmd(&home)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let sl = json!({"session_id": "sl1", "model": {"display_name": "x"}}).to_string();
    assert_eq!(status(&sl, &[]), "");
    assert_eq!(status(&sl, &["--always"]).trim(), "⟲ loop: ok");
    assert_eq!(status("not json", &[]), "");
    for i in 0..4 {
        let p = json!({"session_id":"sl1","cwd":"/w","hook_event_name":"PostToolUseFailure","tool_name":"Bash",
            "tool_input":{"command":"make"},"tool_use_id":format!("t{i}"),"error":"Exit code 2\nmake: *** [all] Error 1"});
        hook(&home, &p.to_string());
    }
    let line = status(&sl, &[]);
    assert!(line.starts_with("⟲ loop A×"), "got {line:?}");
    let _ = std::fs::remove_dir_all(&home);
}
