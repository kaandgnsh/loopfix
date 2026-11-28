//! Labeled-fixture acceptance, state bounds, and worst-case input tests.

use loopfix_core::adapters::claude_code;
use loopfix_core::engine::Engine;
use loopfix_core::policy::{Config, LoadedConfig, Profile};
use loopfix_core::replay::{benchmark, Labels};
use loopfix_core::state::{SessionState, WINDOW_CAP};
use serde_json::json;
use std::path::PathBuf;
use std::time::Instant;

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

fn labels() -> Labels {
    serde_json::from_str(&std::fs::read_to_string(fixtures().join("labels.json")).unwrap()).unwrap()
}

#[test]
fn balanced_profile_meets_fixture_acceptance() {
    let base = LoadedConfig::from_config(Config::default());
    let r = benchmark(&fixtures(), &labels(), Profile::balanced(), &base).unwrap();
    let failed: Vec<_> = r
        .fixtures
        .iter()
        .filter(|f| !f.pass)
        .map(|f| (&f.file, &f.detected, &f.missed))
        .collect();
    assert!(failed.is_empty(), "failing fixtures: {failed:?}");
    assert_eq!(r.legitimate_traces_flagged, 0);
    assert_eq!(r.unnecessary_interventions, 0);
}

#[test]
fn no_profile_flags_legitimate_traces() {
    let base = LoadedConfig::from_config(Config::default());
    for p in ["observe", "conservative", "balanced", "aggressive"] {
        let r = benchmark(&fixtures(), &labels(), Profile::by_name(p).unwrap(), &base).unwrap();
        assert_eq!(
            r.legitimate_traces_flagged, 0,
            "profile {p} flagged legitimate traces"
        );
        assert_eq!(
            r.unnecessary_interventions, 0,
            "profile {p} intervened on legitimate traces"
        );
    }
}

#[test]
fn observe_profile_never_emits_to_agent() {
    let base = LoadedConfig::from_config(Config::default());
    let r = benchmark(&fixtures(), &labels(), Profile::observe(), &base).unwrap();
    // StopAdvisory is user-facing only; nothing agent-facing or blocking is allowed.
    assert!(r.fixtures.iter().all(|f| f.blocks_requested == 0));
}

fn failing_event(i: usize, sid: &str) -> serde_json::Value {
    json!({"session_id": sid, "cwd": "/w", "hook_event_name": "PostToolUseFailure", "tool_name": "Bash",
           "tool_input": {"command": format!("./step_{} --x {}", i % 7, i)}, "tool_use_id": format!("t{i}"),
           "error": format!("Exit code 1\nerror: case {} failed at 2026-01-01T00:00:{:02}Z", i % 5, i % 60)})
}

#[test]
fn state_stays_bounded_over_long_sessions() {
    let engine = Engine::new(LoadedConfig::from_config(Config::default()));
    let mut st = SessionState::new("long");
    let start = Instant::now();
    let n = 20_000;
    for i in 0..n {
        let ev = claude_code::normalize(&failing_event(i, "long"), i as i64 * 1000).unwrap();
        engine.process(&mut st, ev);
    }
    let elapsed = start.elapsed();
    assert!(st.window.len() <= WINDOW_CAP);
    assert!(st.seen_ids.len() <= 512);
    assert!(st.findings.len() <= 200);
    assert!(st.interventions.len() <= 200);
    assert!(st.op_last.len() <= 1024);
    let size = serde_json::to_vec(&st).unwrap().len();
    assert!(
        size < 2 * 1024 * 1024,
        "serialized state too large: {size} bytes"
    );
    eprintln!(
        "20k events: {:?} total, {:.1} µs/event, state {} KiB",
        elapsed,
        elapsed.as_micros() as f64 / n as f64,
        size / 1024
    );
}

#[test]
fn huge_payload_is_bounded() {
    let engine = Engine::new(LoadedConfig::from_config(Config::default()));
    let mut st = SessionState::new("huge");
    let big = "x".repeat(8 * 1024 * 1024);
    let raw = json!({"session_id": "huge", "hook_event_name": "PostToolUseFailure", "tool_name": "Bash",
        "tool_input": {"command": big.clone()}, "error": big});
    let start = Instant::now();
    let ev = claude_code::normalize(&raw, 0).unwrap();
    engine.process(&mut st, ev);
    assert!(
        start.elapsed().as_millis() < 2000,
        "8 MiB payload took {:?}",
        start.elapsed()
    );
    assert!(serde_json::to_vec(&st).unwrap().len() < 64 * 1024);
}

#[test]
fn intervention_budget_holds_under_pathological_loop() {
    let engine = Engine::new(LoadedConfig::from_config(Config::default()));
    let p = Profile::balanced();
    let mut st = SessionState::new("patho");
    for i in 0..500 {
        let pre = json!({"session_id": "patho", "hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_input": {"command": "./x"}, "tool_use_id": format!("t{i}")});
        engine.process(&mut st, claude_code::normalize(&pre, 0).unwrap());
        let post = json!({"session_id": "patho", "hook_event_name": "PostToolUseFailure", "tool_name": "Bash", "tool_input": {"command": "./x"}, "tool_use_id": format!("t{i}"), "error": "Exit code 1\nboom"});
        engine.process(&mut st, claude_code::normalize(&post, 0).unwrap());
    }
    assert!(st.stats.nudges <= p.max_nudges_per_session);
    assert!(st.stats.denials <= p.max_denials_per_operation);
}

#[test]
fn user_repeat_request_only_covers_the_requested_count() {
    let engine = Engine::new(LoadedConfig::from_config(Config::default()));
    let mut st = SessionState::new("ask3");
    let prompt = json!({"session_id": "ask3", "hook_event_name": "UserPromptSubmit", "prompt": "run ./x 3 times"});
    engine.process(&mut st, claude_code::normalize(&prompt, 0).unwrap());
    let mut first_denied_attempt = None;
    for i in 0..8 {
        let pre = json!({"session_id": "ask3", "hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_input": {"command": "./x"}, "tool_use_id": format!("t{i}")});
        let before = st.stats.denials;
        engine.process(&mut st, claude_code::normalize(&pre, 0).unwrap());
        if st.stats.denials > before && first_denied_attempt.is_none() {
            first_denied_attempt = Some(i + 1);
        }
        let post = json!({"session_id": "ask3", "hook_event_name": "PostToolUseFailure", "tool_name": "Bash", "tool_input": {"command": "./x"}, "tool_use_id": format!("t{i}"), "error": "Exit code 1\nboom"});
        engine.process(&mut st, claude_code::normalize(&post, 0).unwrap());
    }
    let denied = first_denied_attempt.expect("repeats beyond the requested 3 must be blocked");
    assert!(
        denied > 3,
        "attempt {denied} was blocked although the user asked for 3"
    );
    assert!(!st.findings.is_empty());
}
