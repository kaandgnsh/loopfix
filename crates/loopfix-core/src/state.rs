//! Bounded per-session state. Every collection has a hard cap so state size
//! and per-event work are O(1) in session length.

use crate::event::*;
use crate::policy::Action;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub const STATE_VERSION: u32 = 1;
pub const WINDOW_CAP: usize = 256;
/// Identical attempts allowed when the user asked for repetition without stating a count
/// ("fix it and retry"). Beyond this, the normal detectors and the circuit breaker apply again.
pub const USER_REPEAT_BUDGET: u32 = 10;

fn default_repeat_budget() -> u32 {
    USER_REPEAT_BUDGET
}
const SEEN_CAP: usize = 512;
const FILE_CAP: usize = 512;
const FILE_HIST_CAP: usize = 16;
const OP_CAP: usize = 1024;
const OUTPUT_CAP: usize = 1024;
const FINDING_CAP: usize = 200;
const INTERVENTION_CAP: usize = 200;
const BREAKER_CAP: usize = 256;
const PENDING_CAP: usize = 128;
const PROGRESS_CAP: usize = 50;
/// Antigravity agent-message queue bound (oldest dropped beyond this).
pub const AGY_PENDING_CAP: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Detector {
    ExactRepetition,
    SemanticRepetition,
    RepeatedFailure,
    NoProgress,
    CircularWorkflow,
    PlanningParalysis,
    ResearchRecursion,
    ToolSwitching,
    SubagentRecursion,
    ContextDegradation,
    ErrorFixError,
    ResourceExhaustion,
    OscillatingEdits,
    PrematureCompletion,
    EditThrashing,
    StopLoop,
    CompactionLoop,
    StalePolling,
    FailureStreak,
}

impl Detector {
    pub fn code(self) -> char {
        use Detector::*;
        match self {
            ExactRepetition => 'A',
            SemanticRepetition => 'B',
            RepeatedFailure => 'C',
            NoProgress => 'D',
            CircularWorkflow => 'E',
            PlanningParalysis => 'F',
            ResearchRecursion => 'G',
            ToolSwitching => 'H',
            SubagentRecursion => 'I',
            ContextDegradation => 'J',
            ErrorFixError => 'K',
            ResourceExhaustion => 'L',
            OscillatingEdits => 'M',
            PrematureCompletion => 'N',
            EditThrashing => 'O',
            StopLoop => 'P',
            CompactionLoop => 'Q',
            StalePolling => 'R',
            FailureStreak => 'S',
        }
    }
    pub fn name(self) -> String {
        serde_json::to_value(self)
            .ok()
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_default()
    }
    pub fn all() -> &'static [Detector] {
        use Detector::*;
        &[
            ExactRepetition,
            SemanticRepetition,
            RepeatedFailure,
            NoProgress,
            CircularWorkflow,
            PlanningParalysis,
            ResearchRecursion,
            ToolSwitching,
            SubagentRecursion,
            ContextDegradation,
            ErrorFixError,
            ResourceExhaustion,
            OscillatingEdits,
            PrematureCompletion,
            EditThrashing,
            StopLoop,
            CompactionLoop,
            StalePolling,
            FailureStreak,
        ]
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Finding {
    pub id: String,
    /// Dedup key: detector + subject + episode.
    pub key: String,
    pub detector: Detector,
    pub confidence: f32,
    /// Intervention level the policy assigned (0-6).
    pub level: u8,
    pub count: u32,
    pub first_seq: u64,
    pub last_seq: u64,
    pub summary: String,
    /// Sequence numbers of supporting events (bounded).
    pub evidence: Vec<u64>,
    pub progress_note: String,
    pub false_positive_notes: Vec<String>,
    pub recommendations: Vec<String>,
    /// Arguments fingerprint the finding is about, when it concerns one operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(default)]
    pub nudges: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterventionStatus {
    /// Kept in the local record only.
    Recorded,
    /// Message emitted to the platform as advisory feedback.
    Emitted,
    /// A platform-supported block was requested (e.g. PreToolUse deny).
    BlockRequested,
    /// The platform later reported the blocked call ran anyway.
    BlockNotHonored,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Intervention {
    pub seq: u64,
    pub level: u8,
    pub kind: crate::policy::ActionKind,
    pub status: InterventionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finding_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BreakerState {
    Closed,
    Open,
    HalfOpen,
    /// Budget exhausted: never block this operation again in this session.
    Disabled,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Breaker {
    pub state: BreakerState,
    pub opened_seq: u64,
    pub opened_epoch: u64,
    pub trips: u32,
    pub denials: u32,
    pub error_fp: Option<String>,
    pub last_seq: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProgressItem {
    pub seq: u64,
    /// `observed` (verified by tool results) or `estimated` (heuristic).
    pub kind: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Progress {
    pub last_observed_seq: u64,
    pub last_estimated_seq: u64,
    pub observed_count: u64,
    pub estimated_count: u64,
    /// Stop events while the latest verification was failing.
    pub unverified_claims: u64,
    pub items: VecDeque<ProgressItem>,
}

impl Progress {
    pub fn last_any(&self) -> u64 {
        self.last_observed_seq.max(self.last_estimated_seq)
    }
    pub fn record(&mut self, seq: u64, observed: bool, description: String) {
        if observed {
            self.last_observed_seq = seq;
            self.observed_count += 1;
        } else {
            self.last_estimated_seq = seq;
            self.estimated_count += 1;
        }
        self.items.push_back(ProgressItem {
            seq,
            kind: if observed { "observed" } else { "estimated" }.into(),
            description,
        });
        while self.items.len() > PROGRESS_CAP {
            self.items.pop_front();
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct OpResult {
    pub status: ExecStatus,
    pub error_fp: Option<String>,
    pub seq: u64,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Pending {
    pub seq: u64,
    pub denied: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Stats {
    pub events: u64,
    pub tool_calls: u64,
    pub failures: u64,
    pub duplicates: u64,
    pub tool_duration_ms: u64,
    pub reported_tokens: u64,
    pub nudges: u32,
    pub denials: u32,
    pub escalations: u32,
    pub stop_advisories: u32,
    /// Rolling hook latency samples (microseconds), bounded.
    #[serde(default)]
    pub hook_latency_us: VecDeque<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct SessionState {
    pub version: u32,
    pub session_id: String,
    pub provider: String,
    pub adapter: String,
    pub created_ms: i64,
    pub last_ms: i64,
    pub seq: u64,
    pub epoch: u64,
    pub context_epoch: u64,
    pub turn: u64,
    pub window: VecDeque<Event>,
    pub seen_ids: VecDeque<String>,
    pub file_history: BTreeMap<String, VecDeque<String>>,
    pub last_write_seq: BTreeMap<String, u64>,
    pub op_last: BTreeMap<String, OpResult>,
    pub seen_outputs: VecDeque<String>,
    #[serde(skip)]
    seen_outputs_set: BTreeSet<String>,
    pub progress: Progress,
    pub stats: Stats,
    pub findings: Vec<Finding>,
    pub interventions: Vec<Intervention>,
    pub breakers: BTreeMap<String, Breaker>,
    pub pending: BTreeMap<String, Pending>,
    pub last_nudge_seq: u64,
    pub last_stop_block_turn: Option<u64>,
    /// Turn in which the user explicitly asked for repetition.
    #[serde(default)]
    pub repeat_requested_turn: Option<u64>,
    /// Identical attempts per operation allowed in that turn before normal detection resumes.
    #[serde(default = "default_repeat_budget")]
    pub repeat_budget: u32,
    /// Sequence numbers of recent context compactions (bounded), for detector Q.
    #[serde(default)]
    pub compactions: VecDeque<u64>,
    /// Antigravity: agent-facing messages produced on PostToolUse(Failure), which cannot
    /// carry them, queued for injection on the next event that can (PreInvocation,
    /// SessionStart). Bounded to [`AGY_PENDING_CAP`]; oldest first.
    #[serde(default)]
    pub agy_pending: Vec<Action>,
    pub ended: bool,
}

fn evict_lowest<V, F: Fn(&V) -> u64>(m: &mut BTreeMap<String, V>, cap: usize, key: F) {
    while m.len() > cap {
        let victim = m.iter().min_by_key(|(_, v)| key(v)).map(|(k, _)| k.clone());
        match victim {
            Some(k) => {
                m.remove(&k);
            }
            None => break,
        }
    }
}

impl SessionState {
    pub fn new(session_id: &str) -> Self {
        SessionState {
            version: STATE_VERSION,
            session_id: session_id.into(),
            ..Default::default()
        }
    }

    /// Whether the user's repetition request in `turn` still covers this attempt of operation
    /// `args_fp`: at most `repeat_budget` attempts of it in that turn.
    pub fn user_repeat_covers(
        &self,
        args_fp: Option<&str>,
        turn: u64,
        include_pending: bool,
    ) -> bool {
        if self.repeat_requested_turn != Some(turn) {
            return false;
        }
        let Some(fp) = args_fp else {
            return true;
        };
        let done = self
            .tool_events()
            .filter(|x| x.turn == turn && x.args_fp.as_deref() == Some(fp))
            .count();
        // A pending (pre-tool) attempt is not in the window yet; a judged result already is.
        let attempts = done + usize::from(include_pending);
        attempts <= self.repeat_budget as usize
    }

    /// Rebuild derived indexes after deserialization.
    pub fn rehydrate(&mut self) {
        self.seen_outputs_set = self.seen_outputs.iter().cloned().collect();
    }

    pub fn is_duplicate(&mut self, id: &str) -> bool {
        if id.is_empty() {
            return false;
        }
        if self.seen_ids.iter().any(|x| x == id) {
            return true;
        }
        self.seen_ids.push_back(id.to_string());
        while self.seen_ids.len() > SEEN_CAP {
            self.seen_ids.pop_front();
        }
        false
    }

    pub fn push_window(&mut self, ev: Event) {
        self.window.push_back(ev);
        while self.window.len() > WINDOW_CAP {
            self.window.pop_front();
        }
    }

    /// Completed tool events in the window, oldest first.
    pub fn tool_events(&self) -> impl DoubleEndedIterator<Item = &Event> {
        self.window
            .iter()
            .filter(|e| e.event_type.is_completed_tool())
    }

    pub fn note_output(&mut self, fp: &str) -> bool {
        if self.seen_outputs_set.contains(fp) {
            return false;
        }
        self.seen_outputs_set.insert(fp.to_string());
        self.seen_outputs.push_back(fp.to_string());
        while self.seen_outputs.len() > OUTPUT_CAP {
            if let Some(old) = self.seen_outputs.pop_front() {
                self.seen_outputs_set.remove(&old);
            }
        }
        true
    }

    pub fn note_write(&mut self, path: &str, content_fp: &str, seq: u64) {
        let h = self.file_history.entry(path.to_string()).or_default();
        h.push_back(content_fp.to_string());
        while h.len() > FILE_HIST_CAP {
            h.pop_front();
        }
        self.last_write_seq.insert(path.to_string(), seq);
        while self.file_history.len() > FILE_CAP {
            let victim = self
                .last_write_seq
                .iter()
                .min_by_key(|(_, s)| **s)
                .map(|(k, _)| k.clone());
            match victim {
                Some(v) => {
                    self.file_history.remove(&v);
                    self.last_write_seq.remove(&v);
                }
                None => break,
            }
        }
    }

    /// A shell command wrote `path` (content unknown): later reads of it are fresh.
    pub fn note_shell_write(&mut self, path: &str, seq: u64) {
        self.last_write_seq.insert(path.to_string(), seq);
        evict_lowest(&mut self.last_write_seq, FILE_CAP, |v| *v);
    }

    pub fn note_compaction(&mut self, seq: u64) {
        self.compactions.push_back(seq);
        while self.compactions.len() > 16 {
            self.compactions.pop_front();
        }
    }

    pub fn set_op(&mut self, op: &str, r: OpResult) {
        self.op_last.insert(op.to_string(), r);
        evict_lowest(&mut self.op_last, OP_CAP, |v| v.seq);
    }

    pub fn upsert_finding(&mut self, f: Finding) -> (bool, u8) {
        if let Some(existing) = self.findings.iter_mut().find(|x| x.key == f.key) {
            let prev_level = existing.level;
            existing.confidence = existing.confidence.max(f.confidence);
            existing.count = existing.count.max(f.count);
            existing.last_seq = f.last_seq;
            existing.summary = f.summary;
            existing.evidence = f.evidence;
            existing.progress_note = f.progress_note;
            existing.recommendations = f.recommendations;
            existing.level = existing.level.max(f.level);
            return (false, prev_level);
        }
        self.findings.push(f);
        if self.findings.len() > FINDING_CAP {
            self.findings.remove(0);
        }
        (true, 0)
    }

    pub fn add_intervention(&mut self, i: Intervention) {
        self.interventions.push(i);
        if self.interventions.len() > INTERVENTION_CAP {
            self.interventions.remove(0);
        }
    }

    pub fn breaker_mut(&mut self, fp: &str) -> &mut Breaker {
        if !self.breakers.contains_key(fp) && self.breakers.len() >= BREAKER_CAP {
            evict_lowest(&mut self.breakers, BREAKER_CAP - 1, |b| b.last_seq);
        }
        self.breakers.entry(fp.to_string()).or_insert(Breaker {
            state: BreakerState::Closed,
            opened_seq: 0,
            opened_epoch: 0,
            trips: 0,
            denials: 0,
            error_fp: None,
            last_seq: 0,
        })
    }

    pub fn add_pending(&mut self, id: &str, p: Pending) {
        self.pending.insert(id.to_string(), p);
        evict_lowest(&mut self.pending, PENDING_CAP, |v| v.seq);
    }

    /// Queue an Antigravity agent-facing message for the next injectable event;
    /// bounded to [`AGY_PENDING_CAP`], dropping the oldest.
    pub fn agy_push(&mut self, a: Action) {
        self.agy_pending.push(a);
        while self.agy_pending.len() > AGY_PENDING_CAP {
            self.agy_pending.remove(0);
        }
    }

    /// Take all queued Antigravity messages, oldest first, leaving the queue empty.
    pub fn agy_drain(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.agy_pending)
    }

    /// Tool calls since the last observed-or-estimated progress signal.
    pub fn calls_since_progress(&self) -> usize {
        let p = self.progress.last_any();
        self.tool_events().filter(|e| e.seq > p).count()
    }

    pub fn reset_detection(&mut self) {
        let keep_id = self.session_id.clone();
        let stats = self.stats.clone();
        *self = SessionState::new(&keep_id);
        self.stats = stats;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::ActionKind;

    fn action(msg: &str) -> Action {
        Action {
            kind: ActionKind::Nudge,
            level: 2,
            message: msg.into(),
            finding_key: None,
        }
    }

    #[test]
    fn old_state_json_without_agy_pending_deserializes() {
        // Simulate a state file written before the field existed: serialize, drop the key.
        let mut st = SessionState::new("s");
        st.seq = 7;
        st.agy_pending.push(action("queued"));
        let mut v = serde_json::to_value(&st).unwrap();
        v.as_object_mut().unwrap().remove("agy_pending");
        let back: SessionState = serde_json::from_value(v).unwrap();
        assert_eq!(back.seq, 7);
        assert!(back.agy_pending.is_empty());
    }

    #[test]
    fn agy_queue_is_bounded_and_drains() {
        let mut st = SessionState::new("s");
        for i in 0..(AGY_PENDING_CAP + 3) {
            st.agy_push(action(&format!("m{i}")));
        }
        assert_eq!(st.agy_pending.len(), AGY_PENDING_CAP);
        let drained = st.agy_drain();
        assert_eq!(drained.len(), AGY_PENDING_CAP);
        assert_eq!(drained[0].message, "m3"); // oldest kept, m0..m2 dropped
        assert_eq!(
            drained[AGY_PENDING_CAP - 1].message,
            format!("m{}", AGY_PENDING_CAP + 2)
        );
        assert!(st.agy_pending.is_empty());
    }
}
