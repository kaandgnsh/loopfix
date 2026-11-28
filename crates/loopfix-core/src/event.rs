//! Versioned, provider-independent normalized event contract (schema v1).
//!
//! Adapters translate raw platform payloads into [`Event`]. Detectors only ever
//! see `Event`, never raw hook JSON. Raw content (commands, outputs, file bodies)
//! is reduced to fingerprints; at most a short redacted preview is kept.

use serde::{Deserialize, Serialize};

pub const SCHEMA_VERSION: u32 = 1;
const MAX_ID_LEN: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, Hash)]
#[serde(rename_all = "snake_case")]
pub enum EventType {
    SessionStart,
    UserPrompt,
    PreToolUse,
    PostToolUse,
    PostToolUseFailure,
    Stop,
    SubagentStart,
    SubagentStop,
    PreCompact,
    SessionEnd,
    #[default]
    Other,
}

impl EventType {
    pub fn is_completed_tool(self) -> bool {
        matches!(self, EventType::PostToolUse | EventType::PostToolUseFailure)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, Hash)]
#[serde(rename_all = "snake_case")]
pub enum OpCategory {
    Shell,
    FileRead,
    FileWrite,
    FileEdit,
    Search,
    WebSearch,
    WebFetch,
    Delegate,
    Plan,
    #[default]
    Other,
}

impl OpCategory {
    pub fn is_mutation(self) -> bool {
        matches!(self, OpCategory::FileWrite | OpCategory::FileEdit)
    }
    pub fn is_research(self) -> bool {
        matches!(
            self,
            OpCategory::Search | OpCategory::WebSearch | OpCategory::WebFetch
        )
    }
}

/// Heuristic classification of a shell command's effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ShellKind {
    /// Runs tests/builds/linters: expected to be re-run between changes.
    Verify,
    /// Read-only inspection.
    Read,
    /// Known to change workspace or environment.
    Mutate,
    /// Not classified. Treated as a possible mutation when it succeeds.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ExecStatus {
    Pending,
    Success,
    Failure,
    Interrupted,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Event {
    pub schema_version: u32,
    pub event_id: String,
    /// Monotonic per-session sequence, assigned by the engine at ingest.
    #[serde(default)]
    pub seq: u64,
    /// Workspace/context epoch at ingest. Changes when the workspace is mutated
    /// or the user sends a new prompt; repetition is only compared within an epoch.
    #[serde(default)]
    pub epoch: u64,
    /// Number of context compactions observed before this event.
    #[serde(default)]
    pub context_epoch: u64,
    /// User-turn counter at ingest.
    #[serde(default)]
    pub turn: u64,
    pub timestamp_ms: i64,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    pub provider: String,
    pub adapter: String,
    pub event_type: EventType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(
        default,
        rename = "operation_category",
        skip_serializing_if = "Option::is_none"
    )]
    pub category: Option<OpCategory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell_kind: Option<ShellKind>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub polling: bool,
    #[serde(
        default,
        rename = "tool_arguments_fingerprint",
        skip_serializing_if = "Option::is_none"
    )]
    pub args_fp: Option<String>,
    #[serde(
        default,
        rename = "operation_fingerprint",
        skip_serializing_if = "Option::is_none"
    )]
    pub op_fp: Option<String>,
    /// Redacted, truncated human-readable form of the operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normalized_operation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_path: Option<String>,
    #[serde(
        default,
        rename = "content_fingerprint",
        skip_serializing_if = "Option::is_none"
    )]
    pub content_fp: Option<String>,
    #[serde(
        default,
        rename = "inverse_content_fingerprint",
        skip_serializing_if = "Option::is_none"
    )]
    pub inverse_fp: Option<String>,
    #[serde(
        default,
        rename = "working_directory",
        skip_serializing_if = "Option::is_none"
    )]
    pub cwd: Option<String>,
    #[serde(
        default,
        rename = "repository_identifier",
        skip_serializing_if = "Option::is_none"
    )]
    pub repo: Option<String>,
    #[serde(default, rename = "execution_status")]
    pub status: ExecStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_class: Option<String>,
    #[serde(
        default,
        rename = "error_fingerprint",
        skip_serializing_if = "Option::is_none"
    )]
    pub error_fp: Option<String>,
    #[serde(
        default,
        rename = "output_fingerprint",
        skip_serializing_if = "Option::is_none"
    )]
    pub output_fp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(
        default,
        rename = "token_usage",
        skip_serializing_if = "Option::is_none"
    )]
    pub tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_identifier: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub progress_indicators: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_hook_active: Option<bool>,
    /// Small event-specific detail (e.g. SessionStart source). Never raw content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(
        default,
        rename = "source_event_reference",
        skip_serializing_if = "Option::is_none"
    )]
    pub source_ref: Option<String>,
    #[serde(default = "default_privacy", rename = "privacy_classification")]
    pub privacy: String,
}

fn default_privacy() -> String {
    "fingerprint_and_redacted_preview".into()
}

impl Event {
    pub fn new(session_id: &str, provider: &str, adapter: &str, event_type: EventType) -> Self {
        Event {
            schema_version: SCHEMA_VERSION,
            session_id: session_id.into(),
            provider: provider.into(),
            adapter: adapter.into(),
            event_type,
            privacy: default_privacy(),
            ..Default::default()
        }
    }

    /// Structural validation of an event coming from an untrusted source.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(format!(
                "unsupported schema_version {} (supported: {SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        if self.session_id.is_empty() {
            return Err("session_id is empty".into());
        }
        for (name, v) in [
            ("session_id", Some(&self.session_id)),
            ("event_id", Some(&self.event_id)),
            ("tool_name", self.tool_name.as_ref()),
            ("tool_call_id", self.tool_call_id.as_ref()),
            ("agent_id", self.agent_id.as_ref()),
        ] {
            if let Some(v) = v {
                if v.len() > MAX_ID_LEN {
                    return Err(format!("{name} longer than {MAX_ID_LEN} bytes"));
                }
                if v.chars().any(|c| c.is_control()) {
                    return Err(format!("{name} contains control characters"));
                }
            }
        }
        if let Some(p) = &self.normalized_operation {
            if p.len() > 4096 {
                return Err("normalized_operation too long".into());
            }
        }
        Ok(())
    }

    /// Short label for reports.
    pub fn label(&self) -> String {
        let tool = self.tool_name.as_deref().unwrap_or("?");
        match &self.normalized_operation {
            Some(op) => format!("{tool}: {op}"),
            None => tool.to_string(),
        }
    }

    /// Outcome signature used to decide whether two attempts ended "the same way".
    pub fn outcome_sig(&self) -> String {
        match self.status {
            ExecStatus::Failure => format!("F:{}", self.error_fp.as_deref().unwrap_or("")),
            ExecStatus::Success => format!("S:{}", self.output_fp.as_deref().unwrap_or("")),
            ExecStatus::Interrupted => "I".into(),
            ExecStatus::Pending => "P".into(),
            ExecStatus::Unknown => "U".into(),
        }
    }
}
