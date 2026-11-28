//! Engine: ingest one normalized event into session state, update progress,
//! run detectors, and decide bounded interventions.

use crate::detect::{self, Ctx};
use crate::event::*;
use crate::policy::{Action, ActionKind, LoadedConfig};
use crate::recovery;
use crate::report;
use crate::state::*;
use regex::Regex;
use serde::Serialize;

pub struct Engine {
    pub loaded: LoadedConfig,
    exempt: Vec<Regex>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Outcome {
    pub duplicate: bool,
    pub seq: u64,
    pub epoch: u64,
    pub turn: u64,
    pub context_epoch: u64,
    /// Findings that were new or escalated by this event.
    pub findings: Vec<Finding>,
    pub actions: Vec<Action>,
}

impl Engine {
    pub fn new(loaded: LoadedConfig) -> Self {
        let exempt = loaded
            .config
            .exemptions
            .operations
            .iter()
            .filter_map(|r| Regex::new(r).ok())
            .collect();
        Engine { loaded, exempt }
    }

    pub fn process(&self, st: &mut SessionState, mut ev: Event) -> Outcome {
        let mut out = Outcome::default();
        if st.session_id.is_empty() {
            st.session_id = ev.session_id.clone();
        }
        if st.provider.is_empty() {
            st.provider = ev.provider.clone();
            st.adapter = ev.adapter.clone();
            st.created_ms = ev.timestamp_ms;
        }
        if st.is_duplicate(&ev.event_id) {
            st.stats.duplicates += 1;
            out.duplicate = true;
            return out;
        }
        st.seq += 1;
        st.stats.events += 1;
        st.last_ms = st.last_ms.max(ev.timestamp_ms);
        ev.seq = st.seq;
        ev.epoch = st.epoch;
        ev.context_epoch = st.context_epoch;
        ev.turn = st.turn;
        out.seq = ev.seq;
        out.epoch = ev.epoch;
        out.turn = ev.turn;
        out.context_epoch = ev.context_epoch;

        match ev.event_type {
            EventType::UserPrompt => {
                // New user instruction: earlier repetition no longer counts against later attempts.
                st.epoch += 1;
                st.turn += 1;
                if let Some(d) = ev
                    .detail
                    .as_deref()
                    .filter(|d| d.starts_with("repeat_requested"))
                {
                    st.repeat_requested_turn = Some(st.turn);
                    st.repeat_budget = d
                        .strip_prefix("repeat_requested:")
                        .and_then(|n| n.parse().ok())
                        .unwrap_or(crate::state::USER_REPEAT_BUDGET);
                }
                st.push_window(ev);
            }
            EventType::PreCompact => {
                st.context_epoch += 1;
                st.note_compaction(ev.seq);
                st.push_window(ev);
                let cands: Vec<Finding> = {
                    let ctx = Ctx {
                        st,
                        p: &self.loaded.profile,
                        cfg: &self.loaded.config,
                        exempt: &self.exempt,
                    };
                    detect::compaction_loop(&ctx).into_iter().collect()
                };
                self.apply_findings(st, cands, &mut out);
            }
            EventType::SessionEnd => {
                st.ended = true;
                st.push_window(ev);
            }
            EventType::SessionStart => {
                let source = ev.detail.clone().unwrap_or_default();
                st.push_window(ev);
                if self.loaded.config.context_restore
                    && matches!(source.as_str(), "compact" | "resume")
                {
                    if let Some(text) = report::checkpoint_text(st) {
                        out.actions.push(Action {
                            kind: ActionKind::ContextRestore,
                            level: 0,
                            message: text.clone(),
                            finding_key: None,
                        });
                        st.add_intervention(Intervention {
                            seq: st.seq,
                            level: 0,
                            kind: ActionKind::ContextRestore,
                            status: InterventionStatus::Emitted,
                            finding_key: None,
                            tool_call_id: None,
                            message: "context checkpoint injected".into(),
                        });
                    }
                }
            }
            EventType::PreToolUse => self.pre_tool(st, ev, &mut out),
            EventType::PostToolUse | EventType::PostToolUseFailure => {
                self.post_tool(st, ev, &mut out)
            }
            EventType::Stop => self.stop(st, ev, &mut out),
            EventType::SubagentStop => {
                st.push_window(ev.clone());
                let ctx = Ctx {
                    st,
                    p: &self.loaded.profile,
                    cfg: &self.loaded.config,
                    exempt: &self.exempt,
                };
                let cands: Vec<Finding> = detect::subagent_stop(&ctx, &ev).into_iter().collect();
                self.apply_findings(st, cands, &mut out);
            }
            EventType::SubagentStart | EventType::Other => st.push_window(ev),
        }
        out
    }

    fn pre_tool(&self, st: &mut SessionState, ev: Event, out: &mut Outcome) {
        let p = &self.loaded.profile;
        let exempt = detect::is_exempt(&ev, &self.loaded.config, &self.exempt);
        let mut denied = false;
        if let Some(fp) = ev.args_fp.clone() {
            let user_asked = st.user_repeat_covers(Some(&fp), st.turn, true);
            if p.allow_blocking
                && !exempt
                && !user_asked
                && !ev.polling
                && ev.category != Some(OpCategory::Plan)
            {
                denied = self.breaker_check(st, &ev, &fp, out);
            }
        }
        if let Some(id) = &ev.tool_call_id {
            st.add_pending(
                id,
                Pending {
                    seq: ev.seq,
                    denied,
                },
            );
        }
        // Pre events are not added to the analysis window: detection runs on results.
    }

    /// Circuit breaker for one operation fingerprint. Returns true if a deny was issued.
    fn breaker_check(
        &self,
        st: &mut SessionState,
        ev: &Event,
        fp: &str,
        out: &mut Outcome,
    ) -> bool {
        let p = &self.loaded.profile;
        let calls = st.stats.tool_calls;
        let epoch = st.epoch;
        // Identical consecutive failures for this exact operation in the current workspace epoch.
        let identical: Vec<&Event> = st
            .tool_events()
            .filter(|x| x.args_fp.as_deref() == Some(fp) && x.epoch == epoch)
            .collect();
        let streak_err = identical
            .last()
            .filter(|x| x.status == ExecStatus::Failure)
            .and_then(|x| x.error_fp.clone());
        let streak = match &streak_err {
            Some(efp) => identical
                .iter()
                .rev()
                .take_while(|x| x.status == ExecStatus::Failure && x.error_fp.as_ref() == Some(efp))
                .count(),
            None => 0,
        };
        let last_fail = identical.last().map(|x| {
            (
                x.normalized_operation.clone().unwrap_or_else(|| x.label()),
                x.error_class.clone(),
            )
        });
        let session_budget_left = st.stats.denials < p.max_denials_per_session;
        let b = st.breaker_mut(fp);
        b.last_seq = ev.seq;
        let deny = match b.state {
            BreakerState::Disabled | BreakerState::HalfOpen => false,
            BreakerState::Open => {
                if b.opened_epoch != epoch
                    || calls.saturating_sub(b.opened_seq) >= p.breaker_cooldown_calls as u64
                {
                    b.state = BreakerState::HalfOpen; // allow one trial attempt
                    false
                } else if b.denials < p.max_denials_per_operation && session_budget_left {
                    true
                } else {
                    b.state = BreakerState::Disabled;
                    let msg = format!(
                        "LOOPFIX: the agent keeps retrying an operation that failed identically {} times; LOOPFIX has stopped blocking it (budget exhausted). You may want to step in. Run `loopfix report` for details.",
                        streak.max(1)
                    );
                    out.actions.push(Action {
                        kind: ActionKind::Escalate,
                        level: 6,
                        message: msg.clone(),
                        finding_key: None,
                    });
                    st.stats.escalations += 1;
                    st.add_intervention(Intervention {
                        seq: ev.seq,
                        level: 6,
                        kind: ActionKind::Escalate,
                        status: InterventionStatus::Emitted,
                        finding_key: None,
                        tool_call_id: ev.tool_call_id.clone(),
                        message: msg,
                    });
                    return false;
                }
            }
            BreakerState::Closed => {
                if streak >= p.block_after_identical_failures as usize
                    && session_budget_left
                    && b.denials < p.max_denials_per_operation
                {
                    b.state = BreakerState::Open;
                    b.opened_seq = calls;
                    b.opened_epoch = epoch;
                    b.trips += 1;
                    b.error_fp = streak_err.clone();
                    true
                } else {
                    false
                }
            }
        };
        if !deny {
            return false;
        }
        b.denials += 1;
        let remaining = p.max_denials_per_operation.saturating_sub(b.denials);
        st.stats.denials += 1;
        let (lbl, class) = last_fail.unwrap_or_default();
        let sugg = recovery::suggestions(class.as_deref());
        let msg = format!(
            "LOOPFIX blocked this repeated call (circuit breaker open): `{lbl}` already failed {streak} times in a row with the same error ({}) and nothing in the workspace changed between attempts, so an unchanged retry is very likely to fail again.\nNext: {}\nThe block lifts automatically after any file or environment change, a new user message, or {} other tool calls. Further blocks allowed for this call: {remaining}.",
            class.as_deref().unwrap_or("unknown"),
            sugg.join(" "),
            p.breaker_cooldown_calls
        );
        out.actions.push(Action {
            kind: ActionKind::Deny,
            level: 5,
            message: msg.clone(),
            finding_key: None,
        });
        st.add_intervention(Intervention {
            seq: ev.seq,
            level: 5,
            kind: ActionKind::Deny,
            status: InterventionStatus::BlockRequested,
            finding_key: None,
            tool_call_id: ev.tool_call_id.clone(),
            message: msg,
        });
        true
    }

    fn post_tool(&self, st: &mut SessionState, ev: Event, out: &mut Outcome) {
        st.stats.tool_calls += 1;
        if ev.status == ExecStatus::Failure {
            st.stats.failures += 1;
        }
        st.stats.tool_duration_ms += ev.duration_ms.unwrap_or(0);
        st.stats.reported_tokens += ev.tokens.unwrap_or(0);

        // Did a call we asked to block run anyway?
        if let Some(id) = &ev.tool_call_id {
            if let Some(pending) = st.pending.remove(id) {
                if pending.denied {
                    if let Some(i) = st.interventions.iter_mut().rev().find(|i| {
                        i.tool_call_id.as_deref() == Some(id) && i.kind == ActionKind::Deny
                    }) {
                        i.status = InterventionStatus::BlockNotHonored;
                    }
                }
            }
        }
        // Half-open breaker trial outcome.
        if let Some(fp) = &ev.args_fp {
            if let Some(b) = st.breakers.get_mut(fp) {
                if b.state == BreakerState::HalfOpen {
                    if ev.status == ExecStatus::Failure
                        && ev.error_fp == b.error_fp
                        && ev.epoch == b.opened_epoch
                    {
                        b.state = BreakerState::Open;
                        b.opened_seq = st.stats.tool_calls;
                        b.trips += 1;
                    } else {
                        b.state = BreakerState::Closed;
                    }
                }
            }
        }

        self.update_progress(st, &ev);
        st.push_window(ev.clone());

        let cands = {
            let ctx = Ctx {
                st,
                p: &self.loaded.profile,
                cfg: &self.loaded.config,
                exempt: &self.exempt,
            };
            detect::on_tool_result(&ctx, &ev)
        };
        self.apply_findings(st, cands, out);

        // Workspace epoch: anything that may have changed files or environment.
        let mutated = match (ev.status, ev.category, ev.shell_kind) {
            (ExecStatus::Success, Some(c), _) if c.is_mutation() => true,
            (_, _, Some(ShellKind::Mutate)) => ev.status != ExecStatus::Pending,
            (ExecStatus::Success, _, Some(ShellKind::Unknown)) => true,
            // Unknown tools (e.g. MCP) and subagents may have side effects: treat success as a change.
            (ExecStatus::Success, Some(OpCategory::Other | OpCategory::Delegate), None) => true,
            _ => false,
        };
        if mutated {
            st.epoch += 1;
        }
    }

    fn update_progress(&self, st: &mut SessionState, ev: &Event) {
        let seq = ev.seq;
        if let Some(op) = &ev.op_fp {
            if let Some(prev) = st.op_last.get(op).cloned() {
                if ev.status == ExecStatus::Success && prev.status == ExecStatus::Failure {
                    let observed = ev.shell_kind == Some(ShellKind::Verify);
                    st.progress.record(
                        seq,
                        observed,
                        format!("`{}` now succeeds (previously failed)", ev.label()),
                    );
                } else if ev.status == ExecStatus::Failure
                    && prev.status == ExecStatus::Failure
                    && prev.error_fp != ev.error_fp
                {
                    st.progress.record(
                        seq,
                        false,
                        format!("`{}` fails with a different error than before", ev.label()),
                    );
                }
            }
            st.set_op(
                op,
                OpResult {
                    status: ev.status,
                    error_fp: ev.error_fp.clone(),
                    seq,
                    label: ev.label(),
                },
            );
        }
        if ev.status == ExecStatus::Success {
            if let (Some(c), Some(path), Some(cfp)) = (ev.category, &ev.target_path, &ev.content_fp)
            {
                if c.is_mutation() {
                    let new_content = !st.file_history.get(path).is_some_and(|h| h.contains(cfp));
                    if new_content {
                        st.progress.record(seq, false, format!("changed `{path}`"));
                    }
                    st.note_write(path, cfp, seq);
                }
            }
            if ev.category == Some(OpCategory::Shell) && ev.shell_kind == Some(ShellKind::Mutate) {
                if let Some(path) = &ev.target_path {
                    st.note_shell_write(path, seq);
                }
            }
            let info = ev
                .category
                .is_some_and(|c| c.is_research() || c == OpCategory::FileRead)
                || ev.shell_kind == Some(ShellKind::Read);
            if info {
                if let Some(o) = &ev.output_fp {
                    if st.note_output(o) {
                        st.progress.record(
                            seq,
                            false,
                            format!("new information from `{}`", ev.label()),
                        );
                    }
                }
            }
        }
        for ind in &ev.progress_indicators {
            st.progress
                .record(seq, true, format!("reported by adapter: {ind}"));
        }
    }

    fn stop(&self, st: &mut SessionState, ev: Event, out: &mut Outcome) {
        let active = ev.stop_hook_active == Some(true);
        st.push_window(ev.clone());
        let (cand, looped) = {
            let ctx = Ctx {
                st,
                p: &self.loaded.profile,
                cfg: &self.loaded.config,
                exempt: &self.exempt,
            };
            (
                detect::premature_completion(&ctx, &ev),
                detect::stop_loop(&ctx, &ev),
            )
        };
        if let Some(mut f) = looped {
            // Never block a looping stop (that would feed the loop): tell the user once.
            f.level = 1;
            let (is_new, _) = st.upsert_finding(f.clone());
            if is_new {
                let message = format!("LOOPFIX: {} {}", f.summary, f.recommendations[0]);
                st.stats.stop_advisories += 1;
                out.findings.push(f.clone());
                out.actions.push(Action {
                    kind: ActionKind::StopAdvisory,
                    level: 1,
                    message: message.clone(),
                    finding_key: Some(f.key.clone()),
                });
                st.add_intervention(Intervention {
                    seq: ev.seq,
                    level: 1,
                    kind: ActionKind::StopAdvisory,
                    status: InterventionStatus::Emitted,
                    finding_key: Some(f.key),
                    tool_call_id: None,
                    message,
                });
            }
        }
        let Some(mut f) = cand else { return };
        st.progress.unverified_claims += 1;
        let p = &self.loaded.profile;
        let can_block = p.stop_block && !active && st.last_stop_block_turn != Some(st.turn);
        let kind = if can_block {
            ActionKind::StopBlock
        } else {
            ActionKind::StopAdvisory
        };
        f.level = if can_block { 4 } else { 1 };
        let (is_new, _) = st.upsert_finding(f.clone());
        if !is_new && !can_block {
            return; // advise once per finding
        }
        let message = match kind {
            ActionKind::StopBlock => {
                st.last_stop_block_turn = Some(st.turn);
                format!("[LOOPFIX] {} Before finishing: {} (LOOPFIX will not block this stop again in this turn.)", f.summary, f.recommendations.join(" "))
            }
            _ => format!("LOOPFIX: {}", f.summary),
        };
        st.stats.stop_advisories += 1;
        out.findings.push(f.clone());
        out.actions.push(Action {
            kind,
            level: f.level,
            message: message.clone(),
            finding_key: Some(f.key.clone()),
        });
        st.add_intervention(Intervention {
            seq: ev.seq,
            level: f.level,
            kind,
            status: if kind == ActionKind::StopBlock {
                InterventionStatus::BlockRequested
            } else {
                InterventionStatus::Emitted
            },
            finding_key: Some(f.key),
            tool_call_id: None,
            message,
        });
    }

    fn level_for(&self, f: &Finding) -> u8 {
        let p = &self.loaded.profile;
        let mut lvl = if f.confidence < 0.5 {
            0
        } else if f.confidence < p.nudge_confidence {
            1
        } else if f.confidence < p.reset_confidence {
            2
        } else {
            3
        };
        if matches!(
            f.detector,
            Detector::NoProgress
                | Detector::ResourceExhaustion
                | Detector::ContextDegradation
                | Detector::PlanningParalysis
                | Detector::ResearchRecursion
                | Detector::CompactionLoop
                | Detector::StalePolling
                | Detector::FailureStreak
        ) {
            lvl = lvl.min(2);
        }
        lvl
    }

    fn apply_findings(&self, st: &mut SessionState, cands: Vec<Finding>, out: &mut Outcome) {
        let p = &self.loaded.profile;
        let mut escalated: Vec<Finding> = Vec::new();
        for mut f in cands {
            f.level = self.level_for(&f);
            let (is_new, prev) = st.upsert_finding(f.clone());
            if is_new || f.level > prev {
                escalated.push(f);
            }
        }
        if escalated.is_empty() {
            return;
        }
        escalated.sort_by(|a, b| {
            b.level
                .cmp(&a.level)
                .then(b.confidence.total_cmp(&a.confidence))
        });
        out.findings = escalated.clone();
        let seq = st.seq;
        let top = &escalated[0];
        for f in &escalated {
            st.add_intervention(Intervention {
                seq,
                level: f.level.min(1),
                kind: if f.level >= 1 {
                    ActionKind::Advisory
                } else {
                    ActionKind::Observe
                },
                status: InterventionStatus::Recorded,
                finding_key: Some(f.key.clone()),
                tool_call_id: None,
                message: f.summary.clone(),
            });
        }
        if top.level < 2 {
            return;
        }
        let stored = st.findings.iter().find(|x| x.key == top.key).cloned();
        let nudges_for_finding = stored.as_ref().map(|x| x.nudges).unwrap_or(0);
        if stored.as_ref().is_some_and(|x| x.level >= 6) {
            return; // already escalated to the user; observe only
        }
        if nudges_for_finding >= p.max_nudges_per_finding {
            if top.level >= 3 {
                let msg = format!("LOOPFIX: the agent appears stuck and earlier feedback did not help. {} Consider stepping in. (`loopfix report` has the evidence.)", top.summary);
                if let Some(x) = st.findings.iter_mut().find(|x| x.key == top.key) {
                    x.level = 6;
                }
                st.stats.escalations += 1;
                out.actions.push(Action {
                    kind: ActionKind::Escalate,
                    level: 6,
                    message: msg.clone(),
                    finding_key: Some(top.key.clone()),
                });
                st.add_intervention(Intervention {
                    seq,
                    level: 6,
                    kind: ActionKind::Escalate,
                    status: InterventionStatus::Emitted,
                    finding_key: Some(top.key.clone()),
                    tool_call_id: None,
                    message: msg,
                });
            }
            return;
        }
        if st.stats.nudges >= p.max_nudges_per_session {
            return;
        }
        if st.stats.nudges > 0
            && st.stats.tool_calls.saturating_sub(st.last_nudge_seq) < p.nudge_cooldown_calls as u64
        {
            return;
        }
        let kind = if top.level >= 3 {
            ActionKind::StrategyReset
        } else {
            ActionKind::Nudge
        };
        let message = nudge_message(top, kind);
        st.stats.nudges += 1;
        st.last_nudge_seq = st.stats.tool_calls;
        if let Some(x) = st.findings.iter_mut().find(|x| x.key == top.key) {
            x.nudges += 1;
        }
        out.actions.push(Action {
            kind,
            level: top.level,
            message: message.clone(),
            finding_key: Some(top.key.clone()),
        });
        st.add_intervention(Intervention {
            seq,
            level: top.level,
            kind,
            status: InterventionStatus::Emitted,
            finding_key: Some(top.key.clone()),
            tool_call_id: None,
            message,
        });
    }
}

pub fn nudge_message(f: &Finding, kind: ActionKind) -> String {
    let evidence = f
        .evidence
        .iter()
        .map(|s| format!("#{s}"))
        .collect::<Vec<_>>()
        .join(", ");
    match kind {
        ActionKind::StrategyReset => {
            let steps: Vec<String> = f
                .recommendations
                .iter()
                .chain(recovery::general_reset().iter())
                .take(3)
                .enumerate()
                .map(|(i, r)| format!("{}) {r}", i + 1))
                .collect();
            format!(
                "[LOOPFIX · strategy reset recommended · {} · confidence {:.2}] {}\nBefore the next attempt:\n{}\nEvidence: events {evidence}. This is advisory; nothing was blocked. If this repetition is intentional, continue.",
                f.detector.name(),
                f.confidence,
                f.summary,
                steps.join("\n")
            )
        }
        _ => format!(
            "[LOOPFIX · {} · confidence {:.2}] {}\nSuggested next step: {}\nEvidence: events {evidence}. Advisory only; if this repetition is intentional, continue.",
            f.detector.name(),
            f.confidence,
            f.summary,
            f.recommendations.first().cloned().unwrap_or_else(|| "change one thing before retrying.".into())
        ),
    }
}
