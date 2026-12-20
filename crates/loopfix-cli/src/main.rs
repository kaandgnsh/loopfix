//! `loopfix` command-line interface and agent hook entry point.
//!
//! Exit codes: 0 success · 1 runtime error · 2 usage error (clap) ·
//! 3 `replay --fail-on-findings` found findings · 4 `doctor` found problems.

use clap::{Parser, Subcommand, ValueEnum};
use loopfix_core::adapters::{self, antigravity, claude_code};
use loopfix_core::engine::Engine;
use loopfix_core::event::EventType;
use loopfix_core::install;
use loopfix_core::policy::{
    project_config_path, user_config_path, Action, ActionKind, Config, LoadedConfig, Profile,
};
use loopfix_core::replay::{self, AdapterKind, Labels};
use loopfix_core::report;
use loopfix_core::state::SessionState;
use loopfix_core::store::Store;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const MAX_STDIN: u64 = 16 * 1024 * 1024;

#[derive(Parser)]
#[command(
    name = "loopfix",
    version,
    about = "LOOPFIX — detect the loop, preserve the progress, recover intelligently."
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Clone, Copy, ValueEnum)]
enum Scope {
    User,
    Project,
    Local,
}

#[derive(Subcommand)]
enum Cmd {
    /// Hook entry point: read one event from stdin, print the platform response. Never fails the agent.
    Hook {
        /// Adapter: claude-code, antigravity (agy), generic
        adapter: String,
    },
    /// Replay a recorded JSON-lines trace through the engine (no persistence).
    Replay {
        file: PathBuf,
        #[arg(long, default_value = "claude-code")]
        adapter: String,
        #[arg(long)]
        profile: Option<String>,
        #[arg(long)]
        json: bool,
        /// Print every normalized event and response, not just findings.
        #[arg(long)]
        verbose: bool,
        #[arg(long)]
        fail_on_findings: bool,
    },
    /// Show the most recent (or given) session summary.
    Status {
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Full report for a session: stats, progress, findings with evidence, interventions.
    Report {
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// List recorded sessions.
    History {
        #[arg(long)]
        json: bool,
    },
    /// Explain one finding (by id, key or detector name).
    Explain {
        finding: String,
        #[arg(long)]
        session: Option<String>,
    },
    /// Print the observed-facts checkpoint used for context restoration.
    Checkpoint {
        #[arg(long)]
        session: Option<String>,
    },
    /// Follow the latest session and print new findings/interventions.
    Watch {
        #[arg(long, default_value_t = 1000)]
        interval_ms: u64,
    },
    /// Reset detection state (findings, breakers, window) for a session.
    Reset {
        #[arg(long)]
        session: Option<String>,
    },
    /// Diagnose installation, configuration, storage and a hook round-trip.
    Doctor {
        #[arg(long)]
        json: bool,
    },
    /// Register LOOPFIX hooks with an agent (currently: claude-code).
    Install {
        target: String,
        #[arg(long, value_enum, default_value_t = Scope::User)]
        scope: Scope,
        #[arg(long)]
        dry_run: bool,
        /// Command to register (default: this executable).
        #[arg(long)]
        command: Option<String>,
    },
    /// Remove only LOOPFIX's hook entries.
    Uninstall {
        target: String,
        #[arg(long, value_enum, default_value_t = Scope::User)]
        scope: Scope,
        #[arg(long)]
        dry_run: bool,
        /// Also delete all locally recorded LOOPFIX data.
        #[arg(long)]
        purge_data: bool,
    },
    /// Create a project config file (.loopfix.json) with defaults.
    Init {
        #[arg(long)]
        force: bool,
    },
    /// Enable interventions in a config scope.
    Enable {
        #[arg(long, value_enum, default_value_t = Scope::User)]
        scope: Scope,
    },
    /// Disable LOOPFIX entirely in a config scope (hooks become no-ops).
    Disable {
        #[arg(long, value_enum, default_value_t = Scope::User)]
        scope: Scope,
    },
    /// List profiles or show one.
    Profile { name: Option<String> },
    /// Show effective configuration and its sources.
    Config {
        #[arg(long)]
        json: bool,
    },
    /// Show adapter capability matrix.
    Adapters {
        #[arg(long)]
        json: bool,
    },
    /// Run labeled fixtures and report precision/recall/false positives/latency.
    Benchmark {
        #[arg(long, default_value = "fixtures")]
        fixtures: PathBuf,
        #[arg(long)]
        labels: Option<PathBuf>,
        /// Profiles to compare (comma-separated).
        #[arg(long, default_value = "observe,conservative,balanced,aggressive")]
        profiles: String,
        #[arg(long)]
        json: bool,
    },
    /// Audit past Claude Code sessions from their transcripts with every detector; no hook needed.
    Audit {
        /// Transcript files or directories (default: ~/.claude/projects).
        paths: Vec<PathBuf>,
        /// Only transcripts modified in the last N days.
        #[arg(long, default_value_t = 7)]
        days: u32,
        /// At most this many sessions, newest first.
        #[arg(long, default_value_t = 200)]
        limit: usize,
        #[arg(long)]
        profile: Option<String>,
        #[arg(long)]
        json: bool,
        /// Exit 3 if any finding reaches this level (1 advisory, 2 nudge, 3 strategy reset): a CI gate.
        #[arg(long)]
        fail_on: Option<u8>,
        /// Also print the operations behind each finding.
        #[arg(long)]
        verbose: bool,
    },
    /// One-line loop indicator for the Claude Code status line (reads its JSON on stdin).
    Statusline {
        /// Print "loop: ok" when nothing is open (default: print nothing).
        #[arg(long)]
        always: bool,
        /// Plain text, no ANSI colors.
        #[arg(long)]
        no_color: bool,
    },
    /// Delete sessions older than N days (default: configured retention).
    Purge {
        #[arg(long)]
        older_than_days: Option<u32>,
    },
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("loopfix: {e}");
            ExitCode::from(1)
        }
    }
}

type R = Result<u8, String>;

fn store() -> Result<Store, String> {
    Store::resolve().map_err(|e| e.to_string())
}

fn pick_session(store: &Store, id: Option<String>) -> Result<SessionState, String> {
    match id {
        Some(id) => store
            .load(&id)
            .ok_or_else(|| format!("no recorded session `{id}`")),
        None => store
            .latest()
            .ok_or_else(|| "no recorded sessions yet".to_string()),
    }
}

fn print_json(v: &impl serde::Serialize) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}

fn run(cli: Cli) -> R {
    match cli.cmd {
        Cmd::Hook { adapter } => Ok(hook(&adapter)),
        Cmd::Replay {
            file,
            adapter,
            profile,
            json,
            verbose,
            fail_on_findings,
        } => replay_cmd(&file, &adapter, profile, json, verbose, fail_on_findings),
        Cmd::Status { session, json } => {
            let st = pick_session(&store()?, session)?;
            let calls_since = st.calls_since_progress();
            let open: Vec<_> = st.findings.iter().filter(|f| f.level >= 1).collect();
            if json {
                print_json(&json!({
                    "session_id": st.session_id, "provider": st.provider, "tool_calls": st.stats.tool_calls,
                    "failures": st.stats.failures, "calls_since_progress": calls_since,
                    "findings": open.len(), "nudges": st.stats.nudges, "blocks_requested": st.stats.denials,
                    "ended": st.ended,
                }));
            } else {
                println!(
                    "Session {} ({}){}",
                    st.session_id,
                    st.provider,
                    if st.ended { " — ended" } else { "" }
                );
                println!(
                    "  {} tool calls, {} failures, {} since last progress signal",
                    st.stats.tool_calls, st.stats.failures, calls_since
                );
                println!(
                    "  {} findings at advisory level or above; {} nudges, {} blocks requested",
                    open.len(),
                    st.stats.nudges,
                    st.stats.denials
                );
                for f in open.iter().rev().take(5) {
                    println!(
                        "  [{}] {:.2} {}",
                        f.detector.code(),
                        f.confidence,
                        f.summary
                    );
                }
            }
            Ok(0)
        }
        Cmd::Report { session, json } => {
            let st = pick_session(&store()?, session)?;
            if json {
                print_json(&st);
            } else {
                print!("{}", report::human_report(&st));
            }
            Ok(0)
        }
        Cmd::History { json } => {
            let list = store()?.list();
            if json {
                print_json(&list);
            } else if list.is_empty() {
                println!("No recorded sessions.");
            } else {
                println!(
                    "{:<40} {:<10} {:>6} {:>8} {:>6}  last activity",
                    "session", "provider", "calls", "findings", "emitted"
                );
                for s in list {
                    println!(
                        "{:<40} {:<10} {:>6} {:>8} {:>6}  {}s ago",
                        s.session_id,
                        s.provider,
                        s.tool_calls,
                        s.findings,
                        s.interventions_emitted,
                        (now_ms() - s.last_ms) / 1000
                    );
                }
            }
            Ok(0)
        }
        Cmd::Explain { finding, session } => {
            let st = pick_session(&store()?, session)?;
            let hits: Vec<_> = st
                .findings
                .iter()
                .filter(|f| f.id == finding || f.key == finding || f.detector.name() == finding)
                .collect();
            if hits.is_empty() {
                return Err(format!(
                    "no finding matching `{finding}` in session {}",
                    st.session_id
                ));
            }
            for f in hits {
                print!("{}", report::explain(f));
                for seq in &f.evidence {
                    if let Some(e) = st.window.iter().find(|e| e.seq == *seq) {
                        println!(
                            "        #{seq} {:?} {} {}",
                            e.status,
                            e.label(),
                            e.error_class.as_deref().unwrap_or("")
                        );
                    }
                }
            }
            Ok(0)
        }
        Cmd::Checkpoint { session } => {
            let st = pick_session(&store()?, session)?;
            println!(
                "{}",
                report::checkpoint_text(&st).unwrap_or_else(|| {
                    "Nothing to checkpoint: no repeated failures or open findings.".into()
                })
            );
            Ok(0)
        }
        Cmd::Watch { interval_ms } => watch(interval_ms),
        Cmd::Reset { session } => {
            let s = store()?;
            let st = pick_session(&s, session)?;
            s.with_session(&st.session_id, |st| st.reset_detection())
                .map_err(|e| e.to_string())?;
            println!("Detection state reset for session {}.", st.session_id);
            Ok(0)
        }
        Cmd::Doctor { json } => doctor(json),
        Cmd::Install {
            target,
            scope,
            dry_run,
            command,
        } => install_cmd(&target, scope, dry_run, command),
        Cmd::Uninstall {
            target,
            scope,
            dry_run,
            purge_data,
        } => uninstall_cmd(&target, scope, dry_run, purge_data),
        Cmd::Init { force } => {
            let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
            let p = project_config_path(&cwd);
            if p.exists() && !force {
                return Err(format!(
                    "{} already exists (use --force to overwrite)",
                    p.display()
                ));
            }
            let cfg = json!({"config_version": 1, "profile": "balanced", "task_mode": "coding", "exemptions": {"operations": [], "tools": Config::default().exemptions.tools}});
            std::fs::write(&p, serde_json::to_string_pretty(&cfg).unwrap() + "\n")
                .map_err(|e| e.to_string())?;
            println!("Wrote {}", p.display());
            Ok(0)
        }
        Cmd::Enable { scope } => set_config_flag(
            scope,
            &[
                ("enabled", json!(true)),
                ("interventions_enabled", json!(true)),
            ],
        ),
        Cmd::Disable { scope } => set_config_flag(scope, &[("enabled", json!(false))]),
        Cmd::Profile { name } => {
            match name {
                None => {
                    for n in Profile::names() {
                        let p = Profile::by_name(n).unwrap();
                        println!("{n:<13} blocking={:<5} nudge≥{:.2} reset≥{:.2} exact_repeat_min={} no_progress_calls={}", p.allow_blocking, p.nudge_confidence, p.reset_confidence, p.exact_repeat_min, p.no_progress_calls);
                    }
                }
                Some(n) => print_json(
                    &Profile::by_name(&n).ok_or_else(|| format!("unknown profile `{n}`"))?,
                ),
            }
            Ok(0)
        }
        Cmd::Config { json } => {
            let l = LoadedConfig::load(std::env::current_dir().ok().as_deref());
            if json {
                print_json(&l);
            } else {
                println!("Sources (low → high precedence): {}", l.sources.join(" < "));
                println!(
                    "User config path:    {}",
                    user_config_path()
                        .map(|p| p.display().to_string())
                        .unwrap_or("-".into())
                );
                for w in &l.warnings {
                    println!("WARNING: {w}");
                }
                print_json(&l.config);
                println!("Effective profile: {}", l.profile.name);
            }
            Ok(0)
        }
        Cmd::Adapters { json } => {
            let caps = adapters::capabilities();
            if json {
                print_json(&caps);
            } else {
                for c in caps {
                    println!("{}: {}", c.adapter, c.status);
                    println!("  observe tools={} pre-exec control={} block={} stop control={} subagents={} usage metrics={}", c.tool_observation, c.pre_execution_control, c.action_blocking, c.stop_control, c.subagent_telemetry, c.usage_metrics);
                    println!("  {}", c.notes);
                }
                println!("opencode, codex: planned (see docs/adapters/README.md)");
            }
            Ok(0)
        }
        Cmd::Benchmark {
            fixtures,
            labels,
            profiles,
            json,
        } => benchmark_cmd(&fixtures, labels, &profiles, json),
        Cmd::Audit {
            paths,
            days,
            limit,
            profile,
            json,
            fail_on,
            verbose,
        } => audit_cmd(paths, days, limit, profile, json, fail_on, verbose),
        Cmd::Statusline { always, no_color } => {
            if let Some(line) = statusline(always, !no_color) {
                println!("{line}");
            }
            Ok(0)
        }
        Cmd::Purge { older_than_days } => {
            let days = older_than_days
                .unwrap_or_else(|| LoadedConfig::load(None).config.privacy.retention_days);
            let n = store()?.purge_older_than(days);
            println!("Removed {n} session(s) older than {days} day(s).");
            Ok(0)
        }
    }
}

// ---------------------------------------------------------------- statusline

/// Findings only count as "open" while they are recent: within the last N events.
const STATUS_RECENT_EVENTS: u64 = 40;

/// Never fails: a broken status line would be worse than an empty one.
fn statusline(always: bool, color: bool) -> Option<String> {
    let mut buf = Vec::new();
    std::io::stdin()
        .take(1024 * 1024)
        .read_to_end(&mut buf)
        .ok()?;
    let v: Value = serde_json::from_slice(&buf).unwrap_or(Value::Null);
    let st =
        Store::resolve()
            .ok()
            .and_then(|s| match v.get("session_id").and_then(Value::as_str) {
                Some(id) => s.load(id),
                None => None,
            });
    let open = st.as_ref().and_then(|st| {
        st.findings
            .iter()
            .filter(|f| f.level >= 1 && st.seq.saturating_sub(f.last_seq) <= STATUS_RECENT_EVENTS)
            .max_by(|a, b| a.level.cmp(&b.level).then(a.last_seq.cmp(&b.last_seq)))
    });
    let paint = |code: &str, s: String| {
        if color {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s
        }
    };
    match open {
        Some(f) => {
            let blocked = st.as_ref().is_some_and(|s| s.stats.denials > 0) && f.level >= 3;
            let text = format!(
                "⟲ loop {}×{} {}{}",
                f.detector.code(),
                f.count,
                f.detector.name().replace('_', " "),
                if blocked { " · blocking" } else { "" }
            );
            Some(paint(
                if f.level >= 3 {
                    "31"
                } else if f.level == 2 {
                    "33"
                } else {
                    "2"
                },
                text,
            ))
        }
        None if always => Some(paint("2", "⟲ loop: ok".into())),
        None => None,
    }
}

// ---------------------------------------------------------------- hook

/// Never propagate an error to the agent: on any failure, print nothing and exit 0.
fn hook(adapter: &str) -> u8 {
    let started = Instant::now();
    let result = std::panic::catch_unwind(|| hook_inner(adapter, started));
    match result {
        Ok(Ok(Some(out))) => {
            let mut so = std::io::stdout().lock();
            let _ = so.write_all(out.as_bytes());
            let _ = so.write_all(b"\n");
        }
        Ok(Ok(None)) if adapter == "antigravity" || adapter == "agy" => println!("{{}}"),
        Ok(Ok(None)) => {}
        Ok(Err(e)) => {
            if adapter == "antigravity" || adapter == "agy" {
                println!("{{}}");
            }
            if let Ok(s) = Store::resolve() {
                s.log_error(&format!("hook {adapter}: {e}"));
            }
        }
        Err(_) => {
            if adapter == "antigravity" || adapter == "agy" {
                println!("{{}}");
            }
            if let Ok(s) = Store::resolve() {
                s.log_error(&format!("hook {adapter}: internal panic (fail-open)"));
            }
        }
    }
    0
}

fn hook_inner(adapter: &str, started: Instant) -> Result<Option<String>, String> {
    let kind = match adapter {
        "claude-code" => AdapterKind::ClaudeCode,
        "antigravity" | "agy" => AdapterKind::Antigravity,
        "generic" => AdapterKind::Generic,
        other => return Err(format!("unknown adapter `{other}`")),
    };
    let mut buf = Vec::new();
    std::io::stdin()
        .take(MAX_STDIN + 1)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    if buf.len() as u64 > MAX_STDIN {
        return Err("payload exceeds 16 MiB; ignored".into());
    }
    let raw: Value =
        serde_json::from_slice(&buf).map_err(|e| format!("invalid JSON payload: {e}"))?;
    let cwd = raw.get("cwd").and_then(Value::as_str).map(PathBuf::from);
    let loaded = LoadedConfig::load(cwd.as_deref());
    if !loaded.config.enabled {
        return Ok(None);
    }
    let store_events = loaded.config.privacy.store_events;
    let store_previews = loaded.config.privacy.store_previews;
    let ev = replay::normalize(kind, &raw, now_ms())?;
    drop(raw);
    let engine = Engine::new(loaded);
    let store = store()?;
    let session = ev.session_id.clone();
    let et = ev.event_type;
    let mut agy_pending: Vec<Action> = Vec::new();
    let (outcome, persisted) = store
        .with_session(&session, |st| {
            let o = engine.process(st, ev.clone());
            // Antigravity PostToolUse output cannot carry a message to the agent: queue it
            // and inject it on the next event whose output can (PreInvocation, SessionStart).
            if kind == AdapterKind::Antigravity {
                match et {
                    EventType::PostToolUse | EventType::PostToolUseFailure => {
                        for a in &o.actions {
                            if matches!(
                                a.kind,
                                ActionKind::Nudge
                                    | ActionKind::StrategyReset
                                    | ActionKind::ContextRestore
                                    | ActionKind::Advisory
                                    | ActionKind::Escalate
                            ) {
                                st.agy_push(a.clone());
                            }
                        }
                    }
                    EventType::UserPrompt | EventType::Other | EventType::SessionStart => {
                        agy_pending = st.agy_drain();
                    }
                    _ => {}
                }
            }
            let lat = started.elapsed().as_micros() as u64;
            st.stats.hook_latency_us.push_back(lat);
            while st.stats.hook_latency_us.len() > 64 {
                st.stats.hook_latency_us.pop_front();
            }
            let mut e = ev.clone();
            e.seq = o.seq;
            e.epoch = o.epoch;
            e.turn = o.turn;
            e.context_epoch = o.context_epoch;
            (o, e)
        })
        .map_err(|e| e.to_string())?;
    if store_events && !outcome.duplicate {
        let mut e = persisted;
        if !store_previews {
            e.normalized_operation = None;
            e.target_path = e
                .target_path
                .map(|p| loopfix_core::text::hash(&["path", &p]));
            e.cwd = None;
        }
        let _ = store.append_event(&session, &e);
    }
    let resp = match kind {
        AdapterKind::ClaudeCode => claude_code::render(et, &outcome.actions),
        AdapterKind::Antigravity => {
            // Queued messages first (they are older), then this event's own actions.
            let mut actions = agy_pending;
            actions.extend(outcome.actions);
            antigravity::render(et, &actions).or(Some(json!({})))
        }
        _ => {
            if outcome.actions.is_empty() {
                None
            } else {
                Some(json!({"actions": outcome.actions, "findings": outcome.findings}))
            }
        }
    };
    Ok(resp.map(|v| v.to_string()))
}

// ---------------------------------------------------------------- replay / benchmark

fn replay_cmd(
    file: &Path,
    adapter: &str,
    profile: Option<String>,
    json_out: bool,
    verbose: bool,
    fail: bool,
) -> R {
    let kind = AdapterKind::parse(adapter)
        .ok_or_else(|| format!("unknown adapter `{adapter}` (claude-code, generic, normalized)"))?;
    let content = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let mut loaded = LoadedConfig::load(None);
    if let Some(p) = profile {
        loaded.profile = Profile::by_name(&p).ok_or_else(|| format!("unknown profile `{p}`"))?;
    }
    let engine = Engine::new(loaded);
    let r = replay::replay(&engine, kind, &content);
    let total_findings: usize = r
        .sessions
        .values()
        .map(|s| s.findings.iter().filter(|f| f.level >= 1).count())
        .sum();
    if json_out {
        print_json(&json!({
            "steps": if verbose { serde_json::to_value(&r.steps).unwrap() } else { Value::Null },
            "sessions": r.sessions,
        }));
    } else {
        for s in &r.steps {
            if let Some(err) = &s.error {
                println!("line {:>4}: REJECTED {err}", s.line);
                continue;
            }
            let ev = s.event.as_ref().unwrap();
            if verbose {
                println!(
                    "line {:>4} #{:<3} {:<20} {:<9?} {}{}",
                    s.line,
                    ev.seq,
                    format!("{:?}", ev.event_type),
                    ev.status,
                    ev.label(),
                    ev.error_class
                        .as_ref()
                        .map(|c| format!("  [{c}]"))
                        .unwrap_or_default()
                );
            }
            for f in &s.outcome.findings {
                println!(
                    "  ⚑ #{} [{}] {} conf {:.2} L{}: {}",
                    ev.seq,
                    f.detector.code(),
                    f.detector.name(),
                    f.confidence,
                    f.level,
                    f.summary
                );
            }
            if let Some(resp) = &s.response {
                println!(
                    "  ↳ response to agent: {}",
                    loopfix_core::text::preview(&resp.to_string(), 220)
                );
            }
        }
        for st in r.sessions.values() {
            println!();
            print!("{}", report::human_report(st));
        }
    }
    Ok(if fail && total_findings > 0 { 3 } else { 0 })
}

fn collect_transcripts(dir: &Path, out: &mut Vec<(PathBuf, SystemTime)>, depth: u32) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(md) = e.metadata() else { continue };
        if md.is_dir() {
            // Subagent transcripts are separate sessions of their own; depth bounds symlink games.
            if depth < 4 {
                collect_transcripts(&p, out, depth + 1);
            }
        } else if p.extension().is_some_and(|x| x == "jsonl") {
            if let Ok(m) = md.modified() {
                out.push((p, m));
            }
        }
    }
}

fn audit_cmd(
    paths: Vec<PathBuf>,
    days: u32,
    limit: usize,
    profile: Option<String>,
    json_out: bool,
    fail_on: Option<u8>,
    verbose: bool,
) -> R {
    let roots = if paths.is_empty() {
        let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
        vec![PathBuf::from(home).join(".claude/projects")]
    } else {
        paths
    };
    let cutoff = SystemTime::now() - std::time::Duration::from_secs(u64::from(days) * 86_400);
    let mut files = Vec::new();
    for r in &roots {
        if r.is_dir() {
            collect_transcripts(r, &mut files, 0);
        } else if let Ok(m) = std::fs::metadata(r).and_then(|m| m.modified()) {
            files.push((r.clone(), m));
        }
    }
    files.retain(|(_, m)| *m >= cutoff);
    files.sort_by_key(|a| std::cmp::Reverse(a.1));
    files.truncate(limit);

    let mut loaded = LoadedConfig::load(None);
    if let Some(p) = profile {
        loaded.profile = Profile::by_name(&p).ok_or_else(|| format!("unknown profile `{p}`"))?;
    }
    let engine = Engine::new(loaded);
    let mut rows = Vec::new();
    let mut per_detector: std::collections::BTreeMap<char, (String, usize)> = Default::default();
    let mut worst = 0u8;
    for (path, _) in &files {
        let Ok(content) = std::fs::read_to_string(path) else {
            continue;
        };
        let (sid, hooks) = loopfix_core::transcript::to_hook_lines(&content);
        if hooks.len() < 2 {
            continue;
        }
        let lines: String = hooks.iter().map(|h| h.to_string() + "\n").collect();
        let r = replay::replay(&engine, AdapterKind::ClaudeCode, &lines);
        let Some(st) = r.sessions.into_values().next() else {
            continue;
        };
        let findings: Vec<_> = st.findings.iter().filter(|f| f.level >= 1).collect();
        for f in &findings {
            let e = per_detector
                .entry(f.detector.code())
                .or_insert((f.detector.name(), 0));
            e.1 += 1;
            worst = worst.max(f.level);
        }
        rows.push(json!({
            "file": path, "session_id": sid,
            "project": path.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()),
            "tool_calls": st.stats.tool_calls, "failures": st.stats.failures,
            "findings": findings.iter().map(|f| json!({
                "detector": f.detector.name(), "code": f.detector.code().to_string(), "level": f.level,
                "confidence": f.confidence, "count": f.count, "summary": f.summary,
                "evidence": f.evidence.iter().filter_map(|s| st.window.iter().find(|e| e.seq == *s))
                    .map(|e| format!("#{} {:?} {}", e.seq, e.status, e.label())).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        }));
    }
    let flagged = rows
        .iter()
        .filter(|r| r["findings"].as_array().is_some_and(|a| !a.is_empty()))
        .count();
    if json_out {
        print_json(
            &json!({"sessions": rows, "flagged_sessions": flagged, "by_detector": per_detector.iter()
            .map(|(c, (n, k))| json!({"code": c.to_string(), "detector": n, "findings": k})).collect::<Vec<_>>()}),
        );
    } else {
        println!(
            "LOOPFIX audit — {} session(s) from the last {days} day(s); {flagged} with findings.\n",
            rows.len()
        );
        for r in rows
            .iter()
            .filter(|r| r["findings"].as_array().is_some_and(|a| !a.is_empty()))
        {
            let sid = r["session_id"].as_str().unwrap_or("?");
            println!(
                "{}  {}  {} calls, {} failed",
                &sid[..sid.len().min(8)],
                r["project"].as_str().unwrap_or(""),
                r["tool_calls"],
                r["failures"]
            );
            for f in r["findings"].as_array().into_iter().flatten() {
                println!(
                    "    [{}] L{} {:.2}  {}",
                    f["code"].as_str().unwrap_or("?"),
                    f["level"],
                    f["confidence"].as_f64().unwrap_or(0.0),
                    loopfix_core::text::preview(f["summary"].as_str().unwrap_or(""), 160)
                );
                if verbose {
                    for e in f["evidence"].as_array().into_iter().flatten() {
                        println!(
                            "        {}",
                            loopfix_core::text::preview(e.as_str().unwrap_or(""), 150)
                        );
                    }
                }
            }
        }
        if !per_detector.is_empty() {
            println!("\nBy detector:");
            for (c, (n, k)) in &per_detector {
                println!("  [{c}] {n:<22} {k}");
            }
        }
    }
    Ok(match fail_on {
        Some(l) if worst >= l && l > 0 => 3,
        _ => 0,
    })
}

fn benchmark_cmd(fixtures: &Path, labels: Option<PathBuf>, profiles: &str, json_out: bool) -> R {
    let labels_path = labels.unwrap_or_else(|| fixtures.join("labels.json"));
    let content = std::fs::read_to_string(&labels_path)
        .map_err(|e| format!("{}: {e}", labels_path.display()))?;
    let labels: Labels =
        serde_json::from_str(&content).map_err(|e| format!("{}: {e}", labels_path.display()))?;
    let base = LoadedConfig::from_config(Config::default());
    let mut reports = Vec::new();
    for name in profiles.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let p = Profile::by_name(name).ok_or_else(|| format!("unknown profile `{name}`"))?;
        reports.push(replay::benchmark(fixtures, &labels, p, &base)?);
    }
    if json_out {
        print_json(&reports);
        return Ok(0);
    }
    println!("LOOPFIX offline benchmark — SYNTHETIC labeled traces ({} fixtures). Offline replay cannot measure task success, real token savings or agent behavior change.\n", labels.fixtures.len());
    println!(
        "{:<13} {:>9} {:>9} {:>11} {:>13} {:>12} {:>10} {:>10}",
        "profile",
        "precision",
        "recall",
        "loops det.",
        "legit flagged",
        "unnecessary",
        "p50 µs",
        "p99 µs"
    );
    for r in &reports {
        println!(
            "{:<13} {:>9} {:>9} {:>11} {:>13} {:>12} {:>10.1} {:>10.1}",
            r.profile,
            r.precision.map(|v| format!("{v:.3}")).unwrap_or("-".into()),
            r.recall.map(|v| format!("{v:.3}")).unwrap_or("-".into()),
            format!("{}/{}", r.loop_traces_detected, r.loop_traces),
            format!("{}/{}", r.legitimate_traces_flagged, r.legitimate_traces),
            r.unnecessary_interventions,
            r.ingest_p50_us,
            r.ingest_p99_us
        );
    }
    if let Some(r) = reports
        .iter()
        .find(|r| r.profile == "balanced")
        .or(reports.first())
    {
        println!("\nPer-fixture ({}):", r.profile);
        for f in &r.fixtures {
            println!(
                "  {} {:<45} {:<10} detected=[{}]{}{} emitted={} blocks={}",
                if f.pass { "PASS" } else { "FAIL" },
                f.file,
                f.label,
                f.detected.join(","),
                if f.missed.is_empty() {
                    String::new()
                } else {
                    format!(" missed=[{}]", f.missed.join(","))
                },
                if f.unexpected.is_empty() || f.label == "legitimate" {
                    String::new()
                } else {
                    format!(" also=[{}]", f.unexpected.join(","))
                },
                f.interventions_emitted,
                f.blocks_requested
            );
        }
    }
    Ok(0)
}

// ---------------------------------------------------------------- install / config

fn settings_path(scope: Scope) -> Result<PathBuf, String> {
    Ok(match scope {
        Scope::User => {
            let home = std::env::var_os("CLAUDE_CONFIG_DIR")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".claude")))
                .ok_or("cannot determine home directory")?;
            home.join("settings.json")
        }
        Scope::Project => std::env::current_dir()
            .map_err(|e| e.to_string())?
            .join(".claude")
            .join("settings.json"),
        Scope::Local => std::env::current_dir()
            .map_err(|e| e.to_string())?
            .join(".claude")
            .join("settings.local.json"),
    })
}

fn read_settings(p: &Path) -> Result<Value, String> {
    match std::fs::read_to_string(p) {
        Ok(s) if s.trim().is_empty() => Ok(json!({})),
        Ok(s) => serde_json::from_str(&s).map_err(|e| {
            format!(
                "{} is not valid JSON ({e}); refusing to modify it",
                p.display()
            )
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(format!("{}: {e}", p.display())),
    }
}

fn write_atomic(p: &Path, v: &Value) -> Result<(), String> {
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    if p.exists() {
        let bak = p.with_extension(format!("json.loopfix-bak-{}", now_ms() / 1000));
        std::fs::copy(p, &bak).map_err(|e| format!("backup failed: {e}"))?;
        println!("Backup: {}", bak.display());
    }
    let tmp = p.with_extension("json.loopfix-tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(v).unwrap() + "\n")
        .map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, p).map_err(|e| e.to_string())
}

fn install_cmd(target: &str, scope: Scope, dry_run: bool, command: Option<String>) -> R {
    if target != "claude-code" {
        return Err(format!(
            "unsupported target `{target}` (supported: claude-code)"
        ));
    }
    let path = settings_path(scope)?;
    let mut settings = read_settings(&path)?;
    let cmd = match command {
        Some(c) => c,
        None => {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let exe = exe.canonicalize().unwrap_or(exe);
            format!(
                "{} {}",
                install::quote(&exe.to_string_lossy()),
                install::MARKER
            )
        }
    };
    if !(cmd.contains("loopfix") && cmd.contains(install::MARKER)) {
        return Err(format!(
            "command must invoke loopfix with `{}`",
            install::MARKER
        ));
    }
    let n = install::install(&mut settings, &cmd, 10)?;
    if dry_run {
        println!(
            "Would write {} with {n} LOOPFIX hook handlers:",
            path.display()
        );
        print_json(&settings["hooks"]);
        return Ok(0);
    }
    write_atomic(&path, &settings)?;
    println!("Registered {n} LOOPFIX hook handlers in {}", path.display());
    println!("Command: {cmd}");
    println!("Claude Code reads hooks at session start; restart running sessions. Verify with `loopfix doctor`.");
    Ok(0)
}

fn uninstall_cmd(target: &str, scope: Scope, dry_run: bool, purge: bool) -> R {
    if target != "claude-code" {
        return Err(format!(
            "unsupported target `{target}` (supported: claude-code)"
        ));
    }
    let path = settings_path(scope)?;
    if !path.exists() {
        println!("{} does not exist; nothing to remove.", path.display());
    } else {
        let mut settings = read_settings(&path)?;
        let n = install::uninstall(&mut settings);
        if n == 0 {
            println!("No LOOPFIX handlers found in {}.", path.display());
        } else if dry_run {
            println!("Would remove {n} LOOPFIX handlers from {}", path.display());
        } else {
            write_atomic(&path, &settings)?;
            println!(
                "Removed {n} LOOPFIX handlers from {} (other settings untouched).",
                path.display()
            );
        }
    }
    if purge && !dry_run {
        let s = store()?;
        if s.root.exists() {
            std::fs::remove_dir_all(&s.root).map_err(|e| e.to_string())?;
            println!("Deleted LOOPFIX data at {}", s.root.display());
        }
    }
    Ok(0)
}

fn set_config_flag(scope: Scope, kv: &[(&str, Value)]) -> R {
    let path = match scope {
        Scope::User => user_config_path().ok_or("cannot determine config path")?,
        Scope::Project | Scope::Local => {
            project_config_path(&std::env::current_dir().map_err(|e| e.to_string())?)
        }
    };
    let mut v = read_settings(&path)?;
    let obj = v
        .as_object_mut()
        .ok_or("config top level is not an object")?;
    for (k, val) in kv {
        obj.insert(k.to_string(), val.clone());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, serde_json::to_string_pretty(&v).unwrap() + "\n")
        .map_err(|e| e.to_string())?;
    println!("Updated {}", path.display());
    Ok(0)
}

// ---------------------------------------------------------------- doctor / watch

fn doctor(json_out: bool) -> R {
    let mut checks: Vec<(String, bool, String)> = Vec::new();
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    checks.push((
        "binary".into(),
        true,
        format!("loopfix {} at {exe}", loopfix_core::VERSION),
    ));
    let cwd = std::env::current_dir().ok();
    let l = LoadedConfig::load(cwd.as_deref());
    checks.push((
        "config".into(),
        l.warnings.is_empty(),
        if l.warnings.is_empty() {
            format!(
                "profile {} (sources: {})",
                l.profile.name,
                l.sources.join(" < ")
            )
        } else {
            l.warnings.join("; ")
        },
    ));
    checks.push((
        "enabled".into(),
        l.config.enabled,
        if l.config.enabled {
            "enabled".into()
        } else {
            "disabled by configuration".into()
        },
    ));
    match Store::resolve() {
        Ok(s) => {
            let probe = Store::at(s.root.join(".doctor-probe"));
            let ok = probe.with_session("doctor", |_| ()).is_ok();
            let _ = std::fs::remove_dir_all(&probe.root);
            checks.push((
                "storage".into(),
                ok,
                format!(
                    "{} ({})",
                    s.root.display(),
                    if ok {
                        "writable, locking works"
                    } else {
                        "NOT writable"
                    }
                ),
            ));
        }
        Err(e) => checks.push(("storage".into(), false, e.to_string())),
    }
    // Engine round-trip on the documented Claude Code payload.
    let sample = json!({"session_id": "doctor", "cwd": "/tmp/p", "hook_event_name": "PostToolUseFailure", "tool_name": "Bash",
        "tool_input": {"command": "npm test"}, "tool_use_id": "t1", "error": "Exit code 1\nError: Cannot find module 'x'"});
    let rt = claude_code::normalize(&sample, 0).map(|ev| {
        let mut st = SessionState::new("doctor");
        Engine::new(l.clone()).process(&mut st, ev);
        st.stats.tool_calls == 1
    });
    checks.push((
        "engine".into(),
        matches!(rt, Ok(true)),
        "normalize + ingest of documented PostToolUseFailure payload".into(),
    ));
    let claude = std::process::Command::new("claude")
        .arg("--version")
        .output();
    match claude {
        Ok(o) if o.status.success() => checks.push((
            "claude-code".into(),
            true,
            String::from_utf8_lossy(&o.stdout).trim().to_string(),
        )),
        _ => checks.push((
            "claude-code".into(),
            false,
            "`claude` not found on PATH (only needed for the Claude Code adapter)".into(),
        )),
    }
    let mut any_installed = false;
    for sc in [Scope::User, Scope::Project, Scope::Local] {
        if let Ok(p) = settings_path(sc) {
            if let Ok(v) = read_settings(&p) {
                let n = install::installed_count(&v);
                if n > 0 {
                    any_installed = true;
                    let full = n == install::HOOK_EVENTS.len();
                    checks.push((
                        format!("hooks:{}", p.display()),
                        full,
                        format!("{n}/{} handlers registered", install::HOOK_EVENTS.len()),
                    ));
                    // check the registered binary exists
                    if let Some(cmd) = v["hooks"]["PreToolUse"].as_array().and_then(|a| {
                        a.iter().find_map(|g| {
                            g["hooks"]
                                .as_array()?
                                .iter()
                                .find(|h| install::is_loopfix_handler(h))?
                                .get("command")?
                                .as_str()
                                .map(String::from)
                        })
                    }) {
                        let bin = cmd
                            .split(" hook ")
                            .next()
                            .unwrap_or("")
                            .trim_matches('\'')
                            .to_string();
                        checks.push((
                            "hook-binary".into(),
                            Path::new(&bin).exists() || bin == "loopfix",
                            bin,
                        ));
                    }
                }
            }
        }
    }
    if !any_installed {
        checks.push((
            "hooks".into(),
            false,
            "no LOOPFIX hooks registered (run `loopfix install claude-code`)".into(),
        ));
    }
    let ok = checks.iter().all(|c| c.1);
    if json_out {
        print_json(
            &checks
                .iter()
                .map(|(n, ok, d)| json!({"check": n, "ok": ok, "detail": d}))
                .collect::<Vec<_>>(),
        );
    } else {
        for (n, okc, d) in &checks {
            println!("{} {:<14} {d}", if *okc { "✔" } else { "✘" }, n);
        }
    }
    Ok(if ok { 0 } else { 4 })
}

fn watch(interval_ms: u64) -> R {
    let s = store()?;
    let mut seen = 0usize;
    let mut sid = String::new();
    println!("Watching for LOOPFIX activity (Ctrl-C to stop)…");
    loop {
        if let Some(st) = s.latest() {
            if st.session_id != sid {
                sid = st.session_id.clone();
                seen = 0;
                println!("— session {sid}");
            }
            for i in st.interventions.iter().skip(seen) {
                println!(
                    "#{:<4} L{} {:?} [{:?}] {}",
                    i.seq,
                    i.level,
                    i.kind,
                    i.status,
                    loopfix_core::text::preview(i.message.lines().next().unwrap_or(""), 160)
                );
            }
            seen = st.interventions.len();
        }
        std::thread::sleep(std::time::Duration::from_millis(interval_ms));
    }
}
