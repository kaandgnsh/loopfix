//! Detection profiles, configuration (with scope precedence) and the
//! intervention action vocabulary.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Profile {
    pub name: String,
    pub exact_repeat_min: u32,
    pub semantic_repeat_min: u32,
    pub repeated_failure_min: u32,
    pub error_fix_error_min: u32,
    pub cycle_min_reps: u32,
    pub no_progress_calls: u32,
    pub reread_min: u32,
    pub search_repeat_min: u32,
    pub delegate_repeat_min: u32,
    pub planning_streak: u32,
    pub tool_switch_min: u32,
    pub oscillation_min: u32,
    pub resource_calls_budget: u32,
    /// O: mutations of one file since the last observed progress, with failing checks between.
    pub edit_thrash_min: u32,
    /// P: consecutive Stops with no tool use in between (stop-hook re-prompt / monologue loop).
    pub stop_loop_min: u32,
    /// Q: context compactions since the last observed progress.
    pub compaction_loop_min: u32,
    /// R: identical polling results since the last progress signal.
    pub stale_poll_min: u32,
    /// S: consecutive failed tool calls across at least two different operations.
    pub failure_streak_min: u32,
    /// Confidence at which an advisory nudge is sent to the agent (level 2).
    pub nudge_confidence: f32,
    /// Confidence at which a strategy reset is recommended (level 3).
    pub reset_confidence: f32,
    /// Allow level-4 pre-execution blocking where the platform supports it.
    pub allow_blocking: bool,
    /// Identical failed attempts (same args, same workspace, same error) before blocking the next one.
    pub block_after_identical_failures: u32,
    pub breaker_cooldown_calls: u32,
    pub max_denials_per_operation: u32,
    pub max_denials_per_session: u32,
    pub max_nudges_per_session: u32,
    pub max_nudges_per_finding: u32,
    pub nudge_cooldown_calls: u32,
    /// Block a Stop once per turn when the latest verification failed.
    pub stop_block: bool,
}

impl Default for Profile {
    fn default() -> Self {
        Profile::balanced()
    }
}

impl Profile {
    pub fn balanced() -> Self {
        Profile {
            name: "balanced".into(),
            exact_repeat_min: 3,
            semantic_repeat_min: 3,
            repeated_failure_min: 3,
            error_fix_error_min: 3,
            cycle_min_reps: 3,
            no_progress_calls: 30,
            reread_min: 4,
            search_repeat_min: 3,
            delegate_repeat_min: 3,
            planning_streak: 6,
            tool_switch_min: 3,
            oscillation_min: 2,
            resource_calls_budget: 80,
            edit_thrash_min: 5,
            stop_loop_min: 3,
            compaction_loop_min: 3,
            stale_poll_min: 20,
            failure_streak_min: 8,
            nudge_confidence: 0.7,
            reset_confidence: 0.85,
            allow_blocking: true,
            block_after_identical_failures: 4,
            breaker_cooldown_calls: 8,
            max_denials_per_operation: 2,
            max_denials_per_session: 8,
            max_nudges_per_session: 12,
            max_nudges_per_finding: 2,
            nudge_cooldown_calls: 4,
            stop_block: false,
        }
    }
    pub fn conservative() -> Self {
        Profile {
            name: "conservative".into(),
            exact_repeat_min: 4,
            semantic_repeat_min: 4,
            repeated_failure_min: 4,
            error_fix_error_min: 4,
            cycle_min_reps: 4,
            no_progress_calls: 50,
            reread_min: 5,
            search_repeat_min: 4,
            delegate_repeat_min: 4,
            planning_streak: 10,
            tool_switch_min: 4,
            oscillation_min: 3,
            resource_calls_budget: 150,
            edit_thrash_min: 7,
            stop_loop_min: 4,
            compaction_loop_min: 4,
            stale_poll_min: 30,
            failure_streak_min: 12,
            nudge_confidence: 0.8,
            reset_confidence: 0.92,
            allow_blocking: false,
            block_after_identical_failures: 6,
            max_nudges_per_session: 6,
            max_nudges_per_finding: 1,
            nudge_cooldown_calls: 8,
            ..Profile::balanced()
        }
    }
    pub fn aggressive() -> Self {
        Profile {
            name: "aggressive".into(),
            exact_repeat_min: 3,
            semantic_repeat_min: 3,
            repeated_failure_min: 3,
            // 2 was tried and flagged a normal two-step fix (fixture same_error_while_fixing).
            error_fix_error_min: 3,
            cycle_min_reps: 2,
            no_progress_calls: 20,
            reread_min: 3,
            search_repeat_min: 3,
            delegate_repeat_min: 2,
            planning_streak: 5,
            tool_switch_min: 3,
            oscillation_min: 2,
            resource_calls_budget: 50,
            edit_thrash_min: 4,
            stop_loop_min: 3,
            compaction_loop_min: 2,
            stale_poll_min: 12,
            failure_streak_min: 6,
            nudge_confidence: 0.6,
            reset_confidence: 0.8,
            allow_blocking: true,
            block_after_identical_failures: 3,
            breaker_cooldown_calls: 12,
            max_denials_per_operation: 3,
            max_denials_per_session: 12,
            max_nudges_per_session: 20,
            max_nudges_per_finding: 3,
            nudge_cooldown_calls: 2,
            stop_block: true,
        }
    }
    /// Observe-only: detection runs, nothing is ever sent to the agent.
    pub fn observe() -> Self {
        Profile {
            name: "observe".into(),
            nudge_confidence: 2.0,
            reset_confidence: 2.0,
            allow_blocking: false,
            stop_block: false,
            max_nudges_per_session: 0,
            ..Profile::balanced()
        }
    }
    pub fn by_name(name: &str) -> Option<Profile> {
        match name {
            "balanced" => Some(Self::balanced()),
            "conservative" => Some(Self::conservative()),
            "aggressive" => Some(Self::aggressive()),
            "observe" => Some(Self::observe()),
            _ => None,
        }
    }
    pub fn names() -> &'static [&'static str] {
        &["conservative", "balanced", "aggressive", "observe"]
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct Exemptions {
    /// Regexes matched against the normalized (redacted) operation preview.
    pub operations: Vec<String>,
    /// Tool names never analysed.
    pub tools: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PrivacyConfig {
    /// Persist normalized events (fingerprints + redacted previews) to disk.
    pub store_events: bool,
    /// Keep redacted operation previews. If false, only fingerprints are stored.
    pub store_previews: bool,
    pub retention_days: u32,
}

impl Default for PrivacyConfig {
    fn default() -> Self {
        PrivacyConfig {
            store_events: true,
            store_previews: true,
            retention_days: 14,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    pub config_version: u32,
    pub enabled: bool,
    pub profile: String,
    /// Field-level overrides on top of the named profile.
    pub profile_overrides: Value,
    /// `coding` (default) or `planning`/`research` to exempt planning/research detectors.
    pub task_mode: String,
    pub interventions_enabled: bool,
    pub context_restore: bool,
    pub exemptions: Exemptions,
    pub privacy: PrivacyConfig,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            config_version: 1,
            enabled: true,
            profile: "balanced".into(),
            profile_overrides: Value::Object(Default::default()),
            task_mode: "coding".into(),
            interventions_enabled: true,
            context_restore: true,
            exemptions: Exemptions {
                operations: vec![],
                tools: vec![
                    "BashOutput".into(),
                    "TaskOutput".into(),
                    "Monitor".into(),
                    "TaskGet".into(),
                    "TaskList".into(),
                    "KillShell".into(),
                ],
            },
            privacy: PrivacyConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct LoadedConfig {
    pub config: Config,
    pub profile: Profile,
    pub sources: Vec<String>,
    pub warnings: Vec<String>,
}

fn merge(base: &mut Value, over: &Value) {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                merge(b.entry(k.clone()).or_insert(Value::Null), v);
            }
        }
        (b, o) => *b = o.clone(),
    }
}

pub fn user_config_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("LOOPFIX_CONFIG") {
        return Some(PathBuf::from(p));
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("loopfix").join("config.json"))
}

pub fn project_config_path(cwd: &Path) -> PathBuf {
    cwd.join(".loopfix.json")
}

impl LoadedConfig {
    /// Precedence (low -> high): defaults < user < project < environment.
    pub fn load(cwd: Option<&Path>) -> LoadedConfig {
        let mut merged =
            serde_json::to_value(Config::default()).expect("default config serializes");
        let mut sources = vec!["defaults".to_string()];
        let mut warnings = Vec::new();
        let mut paths = vec![];
        if let Some(p) = user_config_path() {
            paths.push(p);
        }
        if let Some(c) = cwd {
            paths.push(project_config_path(c));
        }
        for p in paths {
            match std::fs::read_to_string(&p) {
                Ok(s) => match serde_json::from_str::<Value>(&s) {
                    Ok(v) if v.is_object() => {
                        merge(&mut merged, &v);
                        sources.push(p.display().to_string());
                    }
                    Ok(_) => warnings.push(format!(
                        "{}: top level must be an object; ignored",
                        p.display()
                    )),
                    Err(e) => {
                        warnings.push(format!("{}: invalid JSON ({e}); ignored", p.display()))
                    }
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => warnings.push(format!("{}: {e}", p.display())),
            }
        }
        if let Ok(p) = std::env::var("LOOPFIX_PROFILE") {
            merge(&mut merged, &serde_json::json!({ "profile": p }));
            sources.push("env:LOOPFIX_PROFILE".into());
        }
        if std::env::var("LOOPFIX_DISABLE")
            .map(|v| v == "1" || v == "true")
            .unwrap_or(false)
        {
            merge(&mut merged, &serde_json::json!({ "enabled": false }));
            sources.push("env:LOOPFIX_DISABLE".into());
        }
        let config: Config = match serde_json::from_value(merged) {
            Ok(c) => c,
            Err(e) => {
                warnings.push(format!("configuration invalid ({e}); using defaults"));
                Config::default()
            }
        };
        Self::finish(config, sources, warnings)
    }

    pub fn from_config(config: Config) -> LoadedConfig {
        Self::finish(config, vec!["explicit".into()], vec![])
    }

    fn finish(config: Config, sources: Vec<String>, mut warnings: Vec<String>) -> LoadedConfig {
        let mut profile = Profile::by_name(&config.profile).unwrap_or_else(|| {
            warnings.push(format!(
                "unknown profile `{}`; using balanced",
                config.profile
            ));
            Profile::balanced()
        });
        if config
            .profile_overrides
            .as_object()
            .is_some_and(|o| !o.is_empty())
        {
            let mut pv = serde_json::to_value(&profile).expect("profile serializes");
            merge(&mut pv, &config.profile_overrides);
            match serde_json::from_value::<Profile>(pv) {
                Ok(p) => {
                    profile = p;
                    profile.name = format!("{}+custom", config.profile);
                }
                Err(e) => warnings.push(format!("profile_overrides invalid ({e}); ignored")),
            }
        }
        for r in &config.exemptions.operations {
            if regex::Regex::new(r).is_err() {
                warnings.push(format!("exemption regex `{r}` is invalid; ignored"));
            }
        }
        if !config.interventions_enabled {
            profile.allow_blocking = false;
            profile.stop_block = false;
            profile.max_nudges_per_session = 0;
        }
        LoadedConfig {
            config,
            profile,
            sources,
            warnings,
        }
    }
}

// ---------------------------------------------------------------- actions

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    /// L0: record only.
    Observe,
    /// L1: user-visible advisory (never sent to the agent).
    Advisory,
    /// L2: contextual feedback to the agent.
    Nudge,
    /// L3: stronger feedback asking the agent to re-check assumptions.
    StrategyReset,
    /// L4/L5: platform-supported pre-execution block (circuit breaker open).
    Deny,
    /// User-visible warning at Stop.
    StopAdvisory,
    /// Keep the agent working once (bounded) at Stop.
    StopBlock,
    /// L6: tell the user, stop intervening on this finding.
    Escalate,
    /// Inject observed facts after compaction/resume.
    ContextRestore,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Action {
    pub kind: ActionKind,
    pub level: u8,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finding_key: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overrides_apply_and_invalid_is_reported() {
        let c = Config {
            profile_overrides: serde_json::json!({"exact_repeat_min": 7}),
            ..Config::default()
        };
        let l = LoadedConfig::from_config(c);
        assert_eq!(l.profile.exact_repeat_min, 7);
        assert_eq!(l.profile.name, "balanced+custom");
        let c = Config {
            profile: "nope".into(),
            ..Config::default()
        };
        let l = LoadedConfig::from_config(c);
        assert_eq!(l.profile.name, "balanced");
        assert!(!l.warnings.is_empty());
    }
    #[test]
    fn disabling_interventions_disables_blocking() {
        let c = Config {
            interventions_enabled: false,
            ..Config::default()
        };
        let l = LoadedConfig::from_config(c);
        assert!(!l.profile.allow_blocking);
        assert_eq!(l.profile.max_nudges_per_session, 0);
    }
}
