//! Offline trace replay and the labeled-fixture benchmark harness.
//! Replay uses exactly the same engine as live hooks, with in-memory state.

use crate::adapters::{antigravity, claude_code, generic};
use crate::engine::{Engine, Outcome};
use crate::event::Event;
use crate::policy::{ActionKind, LoadedConfig, Profile};
use crate::state::{Detector, SessionState};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AdapterKind {
    ClaudeCode,
    Antigravity,
    Generic,
    Normalized,
}

impl AdapterKind {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "claude-code" | "claude" => Some(Self::ClaudeCode),
            "antigravity" | "agy" => Some(Self::Antigravity),
            "generic" => Some(Self::Generic),
            "normalized" => Some(Self::Normalized),
            _ => None,
        }
    }
}

pub fn normalize(adapter: AdapterKind, raw: &Value, now_ms: i64) -> Result<Event, String> {
    match adapter {
        AdapterKind::ClaudeCode => claude_code::normalize(raw, now_ms).map_err(|e| e.to_string()),
        AdapterKind::Antigravity => antigravity::normalize(raw, now_ms).map_err(|e| e.to_string()),
        AdapterKind::Generic => generic::normalize(raw, now_ms).map_err(|e| e.to_string()),
        AdapterKind::Normalized => {
            let ev: Event = serde_json::from_value(raw.clone()).map_err(|e| e.to_string())?;
            ev.validate()?;
            Ok(ev)
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Step {
    pub line: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event: Option<Event>,
    pub outcome: Outcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response: Option<Value>,
}

pub struct ReplayResult {
    pub sessions: BTreeMap<String, SessionState>,
    pub steps: Vec<Step>,
    pub process_ns: Vec<u128>,
}

/// Replay a JSON-lines trace. Lines may carry `_loopfix_ts_ms` for synthetic timing.
pub fn replay(engine: &Engine, adapter: AdapterKind, content: &str) -> ReplayResult {
    let mut sessions: BTreeMap<String, SessionState> = BTreeMap::new();
    let mut steps = Vec::new();
    let mut process_ns = Vec::new();
    let base = 1_800_000_000_000i64;
    for (i, line) in content.lines().enumerate() {
        let line_no = i + 1;
        let t = line.trim();
        if t.is_empty() || t.starts_with("//") {
            continue;
        }
        let raw: Value = match serde_json::from_str(t) {
            Ok(v) => v,
            Err(e) => {
                steps.push(Step {
                    line: line_no,
                    error: Some(format!("invalid JSON: {e}")),
                    event: None,
                    outcome: Outcome::default(),
                    response: None,
                });
                continue;
            }
        };
        let now = raw
            .get("_loopfix_ts_ms")
            .and_then(Value::as_i64)
            .unwrap_or(base + i as i64 * 2_000);
        let ev = match normalize(adapter, &raw, now) {
            Ok(e) => e,
            Err(e) => {
                steps.push(Step {
                    line: line_no,
                    error: Some(e),
                    event: None,
                    outcome: Outcome::default(),
                    response: None,
                });
                continue;
            }
        };
        let st = sessions
            .entry(ev.session_id.clone())
            .or_insert_with(|| SessionState::new(&ev.session_id));
        let et = ev.event_type;
        let start = Instant::now();
        let outcome = engine.process(st, ev.clone());
        process_ns.push(start.elapsed().as_nanos());
        let response = if adapter == AdapterKind::ClaudeCode {
            claude_code::render(et, &outcome.actions)
        } else if adapter == AdapterKind::Antigravity {
            antigravity::render(et, &outcome.actions)
        } else {
            None
        };
        let mut ev = ev;
        ev.seq = outcome.seq;
        ev.epoch = outcome.epoch;
        ev.turn = outcome.turn;
        ev.context_epoch = outcome.context_epoch;
        steps.push(Step {
            line: line_no,
            error: None,
            event: Some(ev),
            outcome,
            response,
        });
    }
    ReplayResult {
        sessions,
        steps,
        process_ns,
    }
}

// ---------------------------------------------------------------- benchmark

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FixtureLabel {
    pub file: String,
    /// `loop` or `legitimate`
    pub label: String,
    #[serde(default)]
    pub expected: Vec<Detector>,
    #[serde(default = "default_adapter")]
    pub adapter: String,
    #[serde(default)]
    pub description: String,
}
fn default_adapter() -> String {
    "claude-code".into()
}

#[derive(Debug, Deserialize)]
pub struct Labels {
    pub fixtures: Vec<FixtureLabel>,
}

#[derive(Debug, Serialize, Default, Clone)]
pub struct DetectorScore {
    pub tp: u32,
    pub fp: u32,
    pub fn_: u32,
}

#[derive(Debug, Serialize)]
pub struct FixtureResult {
    pub file: String,
    pub label: String,
    pub expected: Vec<String>,
    pub detected: Vec<String>,
    pub missed: Vec<String>,
    pub unexpected: Vec<String>,
    pub first_detection_event: Option<u64>,
    pub interventions_emitted: u32,
    pub blocks_requested: u32,
    pub events: usize,
    pub parse_errors: usize,
    pub pass: bool,
}

#[derive(Debug, Serialize)]
pub struct BenchReport {
    pub profile: String,
    pub synthetic: bool,
    pub fixtures: Vec<FixtureResult>,
    pub per_detector: BTreeMap<String, DetectorScore>,
    pub loop_traces: u32,
    pub loop_traces_detected: u32,
    pub legitimate_traces: u32,
    pub legitimate_traces_flagged: u32,
    pub unnecessary_interventions: u32,
    pub precision: Option<f64>,
    pub recall: Option<f64>,
    pub events_processed: usize,
    pub ingest_p50_us: f64,
    pub ingest_p99_us: f64,
    pub ingest_max_us: f64,
}

fn pct(v: &mut [u128], q: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_unstable();
    let idx = ((v.len() - 1) as f64 * q).round() as usize;
    v[idx] as f64 / 1000.0
}

pub fn benchmark(
    fixture_root: &Path,
    labels: &Labels,
    profile: Profile,
    base: &LoadedConfig,
) -> Result<BenchReport, String> {
    let mut cfg = base.clone();
    cfg.profile = profile.clone();
    let engine = Engine::new(cfg);
    let mut fixtures = Vec::new();
    let mut per: BTreeMap<String, DetectorScore> = BTreeMap::new();
    let (mut lt, mut ltd, mut gt, mut gtf, mut unnecessary) = (0, 0, 0, 0, 0);
    let mut all_ns = Vec::new();
    for fx in &labels.fixtures {
        let path = fixture_root.join(&fx.file);
        let content =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let adapter = AdapterKind::parse(&fx.adapter)
            .ok_or_else(|| format!("{}: unknown adapter {}", fx.file, fx.adapter))?;
        let r = replay(&engine, adapter, &content);
        all_ns.extend(r.process_ns.iter().copied());
        let mut detected: BTreeSet<Detector> = BTreeSet::new();
        let mut first: Option<u64> = None;
        let mut emitted = 0;
        let mut blocks = 0;
        let expected: BTreeSet<Detector> = fx.expected.iter().copied().collect();
        for st in r.sessions.values() {
            for f in st.findings.iter().filter(|f| f.level >= 1) {
                detected.insert(f.detector);
                if expected.contains(&f.detector) {
                    first = Some(first.map_or(f.first_seq.max(1), |x: u64| x.min(f.last_seq)));
                }
            }
            for i in &st.interventions {
                match i.kind {
                    ActionKind::Nudge
                    | ActionKind::StrategyReset
                    | ActionKind::StopBlock
                    | ActionKind::Escalate
                    | ActionKind::StopAdvisory => emitted += 1,
                    ActionKind::Deny => {
                        emitted += 1;
                        blocks += 1
                    }
                    _ => {}
                }
            }
        }
        // first detection = earliest last_seq of an expected finding (when it reached level>=1)
        let missed: Vec<Detector> = expected.difference(&detected).copied().collect();
        let unexpected: Vec<Detector> = detected.difference(&expected).copied().collect();
        for d in Detector::all() {
            let e = per.entry(d.name()).or_default();
            let exp = expected.contains(d);
            let got = detected.contains(d);
            match (exp, got) {
                (true, true) => e.tp += 1,
                (true, false) => e.fn_ += 1,
                (false, true) if fx.label == "legitimate" => e.fp += 1,
                _ => {}
            }
        }
        let pass = if fx.label == "legitimate" {
            gt += 1;
            if !detected.is_empty() {
                gtf += 1;
            }
            unnecessary += emitted;
            detected.is_empty() && emitted == 0
        } else {
            lt += 1;
            if !detected.is_disjoint(&expected) {
                ltd += 1;
            }
            missed.is_empty()
        };
        fixtures.push(FixtureResult {
            file: fx.file.clone(),
            label: fx.label.clone(),
            expected: expected.iter().map(|d| d.name()).collect(),
            detected: detected.iter().map(|d| d.name()).collect(),
            missed: missed.iter().map(|d| d.name()).collect(),
            unexpected: unexpected.iter().map(|d| d.name()).collect(),
            first_detection_event: first,
            interventions_emitted: emitted,
            blocks_requested: blocks,
            events: r.steps.len(),
            parse_errors: r.steps.iter().filter(|s| s.error.is_some()).count(),
            pass,
        });
    }
    let (tp, fp, fn_) = per
        .values()
        .fold((0, 0, 0), |a, s| (a.0 + s.tp, a.1 + s.fp, a.2 + s.fn_));
    let precision = if tp + fp > 0 {
        Some(tp as f64 / (tp + fp) as f64)
    } else {
        None
    };
    let recall = if tp + fn_ > 0 {
        Some(tp as f64 / (tp + fn_) as f64)
    } else {
        None
    };
    let n = all_ns.len();
    Ok(BenchReport {
        profile: profile.name.clone(),
        synthetic: true,
        fixtures,
        per_detector: per,
        loop_traces: lt,
        loop_traces_detected: ltd,
        legitimate_traces: gt,
        legitimate_traces_flagged: gtf,
        unnecessary_interventions: unnecessary,
        precision,
        recall,
        events_processed: n,
        ingest_p50_us: pct(&mut all_ns, 0.5),
        ingest_p99_us: pct(&mut all_ns, 0.99),
        ingest_max_us: pct(&mut all_ns, 1.0),
    })
}
