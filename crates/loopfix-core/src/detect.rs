//! Deterministic loop detectors (A–N). Each detector inspects the bounded
//! window plus the newest event and returns at most one candidate finding.
//! All work is O(window) per event.

use crate::event::*;
use crate::policy::{Config, Profile};
use crate::recovery;
use crate::state::*;
use crate::text::hash;
use regex::Regex;
use std::collections::BTreeSet;

pub struct Ctx<'a> {
    pub st: &'a SessionState,
    pub p: &'a Profile,
    pub cfg: &'a Config,
    pub exempt: &'a [Regex],
}

const EVIDENCE_CAP: usize = 12;

pub fn is_exempt(e: &Event, cfg: &Config, exempt: &[Regex]) -> bool {
    if let Some(t) = &e.tool_name {
        if cfg.exemptions.tools.iter().any(|x| x == t) {
            return true;
        }
    }
    if let Some(op) = &e.normalized_operation {
        if exempt.iter().any(|r| r.is_match(op)) {
            return true;
        }
    }
    false
}

fn ramp(n: usize, min: u32, base: f32, step: f32) -> f32 {
    (base + step * (n as f32 - min as f32)).clamp(0.0, 0.97)
}

fn evidence(seqs: impl DoubleEndedIterator<Item = u64>) -> Vec<u64> {
    let mut v: Vec<u64> = seqs.rev().take(EVIDENCE_CAP).collect();
    v.reverse();
    v
}

fn code(s: &str) -> String {
    format!("`{s}`")
}

struct F {
    det: Detector,
    key: String,
    conf: f32,
    count: usize,
    ev: Vec<u64>,
    summary: String,
    recs: Vec<String>,
    fp: Vec<String>,
    subject: Option<String>,
}

fn build(ctx: &Ctx, f: F) -> Finding {
    let st = ctx.st;
    let lo = st.progress.last_observed_seq;
    let progress_note = if st.progress.observed_count == 0 {
        format!("No observed progress (e.g. a failing check now passing) yet in this session; {} estimated progress signals.", st.progress.estimated_count)
    } else {
        format!(
            "Last observed progress at event #{lo}; {} tool calls since any progress signal.",
            st.calls_since_progress()
        )
    };
    Finding {
        id: hash(&["finding", &st.session_id, &f.key]),
        key: f.key,
        detector: f.det,
        confidence: (f.conf * 100.0).round() / 100.0,
        level: 0,
        count: f.count as u32,
        first_seq: f.ev.first().copied().unwrap_or(0),
        last_seq: f.ev.last().copied().unwrap_or(0),
        summary: f.summary,
        evidence: f.ev,
        progress_note,
        false_positive_notes: f.fp,
        recommendations: f.recs,
        subject: f.subject,
        nudges: 0,
    }
}

fn label(e: &Event) -> String {
    e.normalized_operation
        .clone()
        .unwrap_or_else(|| e.tool_name.clone().unwrap_or_default())
}

fn outcome_words(e: &Event) -> String {
    match e.status {
        ExecStatus::Failure => format!("error ({})", e.error_class.as_deref().unwrap_or("unknown")),
        _ => "output".into(),
    }
}

/// Median gap between consecutive timestamps, in ms.
fn median_gap(ts: &[i64]) -> i64 {
    if ts.len() < 2 {
        return 0;
    }
    let mut gaps: Vec<i64> = ts.windows(2).map(|w| (w[1] - w[0]).abs()).collect();
    gaps.sort_unstable();
    gaps[gaps.len() / 2]
}

// ------------------------------------------------------------ A exact repetition
fn exact_repetition(ctx: &Ctx, e: &Event) -> Option<Finding> {
    if e.polling || matches!(e.category, Some(OpCategory::Plan)) {
        return None;
    }
    let args = e.args_fp.as_ref()?;
    let sig = e.outcome_sig();
    let group: Vec<&Event> = ctx
        .st
        .tool_events()
        .filter(|x| {
            x.args_fp.as_ref() == Some(args) && x.epoch == e.epoch && x.outcome_sig() == sig
        })
        .collect();
    let n = group.len();
    let failing = e.status == ExecStatus::Failure;
    // Successful reads/searches are judged by J (context-aware) and G, not by raw repetition.
    if !failing
        && e.category
            .is_some_and(|c| c == OpCategory::FileRead || c.is_research())
    {
        return None;
    }
    let min = ctx.p.exact_repeat_min + if failing { 0 } else { 1 };
    if n < min as usize {
        return None;
    }
    if !failing {
        // Successful identical reruns spaced out in time look like polling/monitoring.
        let ts: Vec<i64> = group.iter().map(|x| x.timestamp_ms).collect();
        if median_gap(&ts) >= 15_000 {
            return None;
        }
    }
    let mut conf = ramp(n, min, 0.72, 0.1);
    if !failing {
        conf *= 0.8;
    }
    let summary = format!(
        "Potential ineffective retry: {} ran {n} times with the same {} and no workspace changes between attempts.",
        code(&label(e)),
        outcome_words(e)
    );
    Some(build(ctx, F {
        det: Detector::ExactRepetition,
        key: format!("A:{args}:{}", e.epoch),
        conf,
        count: n,
        ev: evidence(group.iter().map(|x| x.seq)),
        summary,
        recs: recovery::suggestions(e.error_class.as_deref()),
        fp: vec!["Expected if you are deliberately reproducing a flaky failure or polling; add an exemption for this command.".into()],
        subject: Some(args.clone()),
    }))
}

// ------------------------------------------------------------ B semantic repetition
fn semantic_repetition(ctx: &Ctx, e: &Event) -> Option<Finding> {
    if e.polling || e.category != Some(OpCategory::Shell) {
        return None;
    }
    let op = e.op_fp.as_ref()?;
    let sig = e.outcome_sig();
    let group: Vec<&Event> = ctx
        .st
        .tool_events()
        .filter(|x| x.op_fp.as_ref() == Some(op) && x.epoch == e.epoch && x.outcome_sig() == sig)
        .collect();
    let distinct: BTreeSet<_> = group.iter().filter_map(|x| x.args_fp.as_ref()).collect();
    let min = ctx.p.semantic_repeat_min
        + if e.status == ExecStatus::Failure {
            0
        } else {
            1
        };
    if distinct.len() < 2 || group.len() < min as usize {
        return None;
    }
    Some(build(ctx, F {
        det: Detector::SemanticRepetition,
        key: format!("B:{op}:{}", e.epoch),
        conf: ramp(group.len(), min, 0.7, 0.08),
        count: group.len(),
        ev: evidence(group.iter().map(|x| x.seq)),
        summary: format!(
            "The same operation ({}) was run {} times in {} surface forms (flags/aliases/output pipes differ) with the same {} and no workspace changes.",
            code(&label(e)),
            group.len(),
            distinct.len(),
            outcome_words(e)
        ),
        recs: recovery::suggestions(e.error_class.as_deref()),
        fp: vec!["Changing only verbosity or output truncation does not change the result; this may still be intentional diagnosis.".into()],
        subject: None,
    }))
}

// ------------------------------------------------------------ C repeated failure
fn repeated_failure(ctx: &Ctx, e: &Event) -> Option<Finding> {
    if e.status != ExecStatus::Failure {
        return None;
    }
    let efp = e.error_fp.as_ref()?;
    let group: Vec<&Event> = ctx
        .st
        .tool_events()
        .filter(|x| {
            x.status == ExecStatus::Failure
                && x.error_fp.as_ref() == Some(efp)
                && x.epoch == e.epoch
        })
        .collect();
    let ops: BTreeSet<_> = group.iter().filter_map(|x| x.op_fp.as_ref()).collect();
    if ops.len() < 2 || group.len() < ctx.p.repeated_failure_min as usize {
        return None;
    }
    let class = e.error_class.as_deref().unwrap_or("unknown");
    Some(build(ctx, F {
        det: Detector::RepeatedFailure,
        key: format!("C:{efp}:{}", e.epoch),
        conf: ramp(group.len(), ctx.p.repeated_failure_min, 0.72, 0.08),
        count: group.len(),
        ev: evidence(group.iter().map(|x| x.seq)),
        summary: format!(
            "{} different commands failed with the same root error ({class}) {} times without any workspace change in between: the cause is likely shared and not in the command itself.",
            ops.len(),
            group.len()
        ),
        recs: recovery::suggestions(Some(class)),
        fp: vec!["Running several commands to triangulate one error is reasonable diagnosis; this flags it once it stops yielding new errors.".into()],
        subject: None,
    }))
}

// ------------------------------------------------------------ K error-fix-error
fn error_fix_error(ctx: &Ctx, e: &Event) -> Option<Finding> {
    if e.status != ExecStatus::Failure {
        return None;
    }
    let efp = e.error_fp.as_ref()?;
    let since = ctx.st.progress.last_observed_seq;
    let group: Vec<&Event> = ctx
        .st
        .tool_events()
        .filter(|x| {
            x.seq > since && x.status == ExecStatus::Failure && x.error_fp.as_ref() == Some(efp)
        })
        .collect();
    let epochs: BTreeSet<u64> = group.iter().map(|x| x.epoch).collect();
    if epochs.len() < ctx.p.error_fix_error_min as usize {
        return None;
    }
    let (first, last) = (group.first()?.seq, group.last()?.seq);
    let edits: Vec<&Event> = ctx
        .st
        .tool_events()
        .filter(|x| {
            x.seq > first
                && x.seq < last
                && x.status == ExecStatus::Success
                && (x.category.is_some_and(OpCategory::is_mutation)
                    || x.shell_kind == Some(ShellKind::Mutate))
        })
        .collect();
    if edits.is_empty() {
        return None;
    }
    let files: BTreeSet<&str> = edits
        .iter()
        .filter_map(|x| x.target_path.as_deref())
        .collect();
    let class = e.error_class.as_deref().unwrap_or("unknown");
    let mut recs = vec![format!(
        "The {} change(s) made so far{} did not affect this error: re-read the full error and confirm the failing code path actually uses what you edited.",
        edits.len(),
        if files.is_empty() { String::new() } else { format!(" (to {})", files.iter().take(3).copied().collect::<Vec<_>>().join(", ")) }
    )];
    recs.extend(recovery::suggestions(Some(class)));
    Some(build(ctx, F {
        det: Detector::ErrorFixError,
        key: format!("K:{efp}:{since}"),
        conf: ramp(epochs.len(), ctx.p.error_fix_error_min, 0.75, 0.08),
        count: epochs.len(),
        ev: evidence(group.iter().map(|x| x.seq)),
        summary: format!(
            "Error-fix-error cycle: the same {class} error reappeared after {} separate rounds of changes.",
            epochs.len().saturating_sub(1)
        ),
        recs,
        fp: vec!["Multi-step fixes can legitimately keep the same error until the last step lands.".into()],
        subject: None,
    }))
}

// ------------------------------------------------------------ H tool switching
fn tool_switching(ctx: &Ctx, e: &Event) -> Option<Finding> {
    if e.status != ExecStatus::Failure {
        return None;
    }
    let class = e.error_class.as_deref()?;
    if matches!(class, "unknown" | "edit_mismatch") {
        return None;
    }
    let since = ctx.st.progress.last_any();
    let group: Vec<&Event> = ctx
        .st
        .tool_events()
        .filter(|x| {
            x.seq > since
                && x.status == ExecStatus::Failure
                && x.error_class.as_deref() == Some(class)
        })
        .collect();
    let ops: BTreeSet<_> = group.iter().filter_map(|x| x.op_fp.as_ref()).collect();
    let tools: BTreeSet<_> = group.iter().filter_map(|x| x.tool_name.as_ref()).collect();
    if ops.len() < ctx.p.tool_switch_min as usize || tools.len() < 2 {
        return None;
    }
    Some(build(ctx, F {
        det: Detector::ToolSwitching,
        key: format!("H:{class}:{since}"),
        conf: ramp(ops.len(), ctx.p.tool_switch_min, 0.68, 0.07),
        count: ops.len(),
        ev: evidence(group.iter().map(|x| x.seq)),
        summary: format!(
            "Switching tools without changing strategy: {} different operations across {} tools all failed with {class} since the last progress.",
            ops.len(),
            tools.len()
        ),
        recs: {
            let mut r = vec!["The tool is not the problem; address the shared cause first.".to_string()];
            r.extend(recovery::suggestions(Some(class)));
            r
        },
        fp: vec![],
        subject: None,
    }))
}

// ------------------------------------------------------------ E circular workflow
fn circular_workflow(ctx: &Ctx, _e: &Event) -> Option<Finding> {
    let reps = ctx.p.cycle_min_reps.max(2) as usize;
    let recent: Vec<&Event> = ctx
        .st
        .tool_events()
        .rev()
        .filter(|x| !x.polling)
        .take(24)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let sigs: Vec<String> = recent
        .iter()
        .map(|x| format!("{}|{}", x.args_fp.as_deref().unwrap_or(""), x.outcome_sig()))
        .collect();
    for p in 2..=4usize {
        let len = p * reps;
        if sigs.len() < len {
            continue;
        }
        let tail = &sigs[sigs.len() - len..];
        if !(0..len).all(|i| tail[i] == tail[i % p]) {
            continue;
        }
        let distinct: BTreeSet<&String> = tail[..p].iter().collect();
        if distinct.len() < 2 {
            continue; // that is exact repetition, handled by A
        }
        let evs = &recent[recent.len() - len..];
        let steps: Vec<String> = evs[..p].iter().map(|x| code(&label(x))).collect();
        return Some(build(ctx, F {
            det: Detector::CircularWorkflow,
            key: format!("E:{}", hash(&[&tail[..p].join(";")])),
            conf: ramp(reps, ctx.p.cycle_min_reps, 0.75, 0.08),
            count: reps,
            ev: evidence(evs.iter().map(|x| x.seq)),
            summary: format!(
                "Circular workflow: the cycle {} repeated {reps} times with identical arguments and identical results.",
                steps.join(" → ")
            ),
            recs: recovery::general_reset(),
            fp: vec!["Intentional watch/rebuild loops should be exempted by command pattern.".into()],
            subject: None,
        }));
    }
    None
}

// ------------------------------------------------------------ M oscillating edits
fn oscillating_edits(ctx: &Ctx, e: &Event) -> Option<Finding> {
    if e.status != ExecStatus::Success || !e.category.is_some_and(OpCategory::is_mutation) {
        return None;
    }
    let path = e.target_path.as_ref()?;
    let mut seen_edits: BTreeSet<&str> = BTreeSet::new();
    let mut writes: Vec<&str> = Vec::new();
    let mut flips = 0usize;
    let mut ev = Vec::new();
    for x in ctx
        .st
        .tool_events()
        .filter(|x| x.status == ExecStatus::Success && x.target_path.as_ref() == Some(path))
    {
        match x.category {
            Some(OpCategory::FileEdit) => {
                if let Some(inv) = x.inverse_fp.as_deref() {
                    if seen_edits.contains(inv) {
                        flips += 1;
                        ev.push(x.seq);
                    }
                }
                if let Some(c) = x.content_fp.as_deref() {
                    seen_edits.insert(c);
                }
            }
            Some(OpCategory::FileWrite) => {
                if let Some(c) = x.content_fp.as_deref() {
                    if writes.last() != Some(&c) && writes.contains(&c) {
                        flips += 1;
                        ev.push(x.seq);
                    }
                    writes.push(c);
                }
            }
            _ => {}
        }
    }
    if flips < ctx.p.oscillation_min as usize {
        return None;
    }
    Some(build(ctx, F {
        det: Detector::OscillatingEdits,
        key: format!("M:{path}"),
        conf: ramp(flips, ctx.p.oscillation_min, 0.78, 0.08),
        count: flips,
        ev: evidence(ev.into_iter()),
        summary: format!("Oscillating edits: {} was changed back to a previous version {flips} times.", code(path)),
        recs: vec![
            "Two approaches are being alternated. Decide which one is correct using the error or test output, then commit to it.".into(),
            "If both fail, the problem is probably elsewhere; widen the investigation.".into(),
        ],
        fp: vec!["Temporary debug changes that are reverted on purpose look the same; exempt the file if that is the workflow.".into()],
        subject: None,
    }))
}

// ------------------------------------------------------------ G research recursion
fn research_recursion(ctx: &Ctx, e: &Event) -> Option<Finding> {
    if e.status != ExecStatus::Success || !e.category.is_some_and(OpCategory::is_research) {
        return None;
    }
    if ctx.cfg.task_mode == "research" {
        return None;
    }
    let op = e.op_fp.as_ref()?;
    let web = e.category != Some(OpCategory::Search);
    let since = ctx.st.progress.last_observed_seq;
    let group: Vec<&Event> = ctx
        .st
        .tool_events()
        .filter(|x| {
            x.seq > since
                && x.status == ExecStatus::Success
                && x.op_fp.as_ref() == Some(op)
                && (web || x.output_fp == e.output_fp)
        })
        .collect();
    let min = ctx.p.search_repeat_min as usize + usize::from(web);
    if group.len() < min {
        return None;
    }
    Some(build(ctx, F {
        det: Detector::ResearchRecursion,
        key: format!("G:{op}:{since}"),
        conf: ramp(group.len(), min as u32, 0.68, 0.07),
        count: group.len(),
        ev: evidence(group.iter().map(|x| x.seq)),
        summary: format!(
            "Research recursion: the same {} ({}) was repeated {} times{}.",
            if web { "web lookup" } else { "search" },
            code(&label(e)),
            group.len(),
            if web { "" } else { " and returned identical results" }
        ),
        recs: vec![
            "Use the results already gathered, or change the query to target the missing information.".into(),
            "Write down what the previous results established before searching again.".into(),
        ],
        fp: vec!["Long research tasks repeat lookups legitimately; set task_mode=research to disable this detector.".into()],
        subject: None,
    }))
}

// ------------------------------------------------------------ J context degradation
fn context_degradation(ctx: &Ctx, e: &Event) -> Option<Finding> {
    if e.status != ExecStatus::Success || e.category != Some(OpCategory::FileRead) {
        return None;
    }
    let path = e.target_path.as_ref()?;
    let since = ctx.st.last_write_seq.get(path).copied().unwrap_or(0);
    let tool: Vec<&Event> = ctx.st.tool_events().collect();
    let idx: Vec<usize> = tool
        .iter()
        .enumerate()
        .filter(|(_, x)| {
            x.seq > since
                && x.status == ExecStatus::Success
                && x.category == Some(OpCategory::FileRead)
                && x.target_path.as_ref() == Some(path)
                && x.output_fp == e.output_fp
                && x.context_epoch == e.context_epoch
        })
        .map(|(i, _)| i)
        .collect();
    if idx.len() < ctx.p.reread_min as usize {
        return None;
    }
    let separated = idx.windows(2).filter(|w| w[1] - w[0] > 1).count();
    if separated + 1 < ctx.p.reread_min as usize {
        return None;
    }
    Some(build(ctx, F {
        det: Detector::ContextDegradation,
        key: format!("J:{path}:{}", e.context_epoch),
        conf: ramp(idx.len(), ctx.p.reread_min, 0.6, 0.06),
        count: idx.len(),
        ev: evidence(idx.iter().map(|&i| tool[i].seq)),
        summary: format!(
            "Possible context loss: {} was re-read {} times with unchanged contents and no compaction in between.",
            code(path),
            idx.len()
        ),
        recs: vec!["Note the facts you need from this file once (key names, signatures, line numbers) and refer to them instead of re-reading.".into()],
        fp: vec![
            "This is an observable proxy only; LOOPFIX cannot see the model's context.".into(),
            "Re-reading before an edit is normal; this flags repeated identical reads.".into(),
        ],
        subject: None,
    }))
}

// ------------------------------------------------------------ I subagent recursion
fn delegation_recursion(ctx: &Ctx, e: &Event) -> Option<Finding> {
    if e.category != Some(OpCategory::Delegate) || !e.event_type.is_completed_tool() {
        return None;
    }
    let args = e.args_fp.as_ref()?;
    // Subagents may change files themselves, so compare since the last observed progress, not per epoch.
    let since = ctx.st.progress.last_observed_seq;
    let group: Vec<&Event> = ctx
        .st
        .tool_events()
        .filter(|x| x.seq > since && x.args_fp.as_ref() == Some(args) && x.turn == e.turn)
        .collect();
    if group.len() < ctx.p.delegate_repeat_min as usize {
        return None;
    }
    Some(build(ctx, F {
        det: Detector::SubagentRecursion,
        key: format!("I:{args}:{since}"),
        conf: ramp(group.len(), ctx.p.delegate_repeat_min, 0.72, 0.08),
        count: group.len(),
        ev: evidence(group.iter().map(|x| x.seq)),
        summary: format!(
            "Delegation recursion: the same subagent task ({}) was delegated {} times with no workspace change in between.",
            code(&label(e)),
            group.len()
        ),
        recs: vec!["Act on the findings the subagent already returned instead of re-delegating the same task.".into()],
        fp: vec![],
        subject: None,
    }))
}

pub fn subagent_stop(ctx: &Ctx, e: &Event) -> Option<Finding> {
    let out = e.output_fp.as_ref()?;
    let group: Vec<&Event> = ctx
        .st
        .window
        .iter()
        .filter(|x| {
            x.event_type == EventType::SubagentStop
                && x.output_fp.as_ref() == Some(out)
                && x.agent_type == e.agent_type
                && x.turn == e.turn
        })
        .collect();
    if group.len() < ctx.p.delegate_repeat_min as usize {
        return None;
    }
    Some(build(ctx, F {
        det: Detector::SubagentRecursion,
        key: format!("I:out:{out}:{}", e.turn),
        conf: ramp(group.len(), ctx.p.delegate_repeat_min, 0.7, 0.08),
        count: group.len(),
        ev: evidence(group.iter().map(|x| x.seq)),
        summary: format!(
            "Subagents of type {} returned identical findings {} times without any action taken in between.",
            code(e.agent_type.as_deref().unwrap_or("unknown")),
            group.len()
        ),
        recs: vec!["Use the existing subagent result; repeated delegation will return the same answer.".into()],
        fp: vec![],
        subject: None,
    }))
}

// ------------------------------------------------------------ F planning paralysis
fn planning_paralysis(ctx: &Ctx, e: &Event) -> Option<Finding> {
    if e.category != Some(OpCategory::Plan) || ctx.cfg.task_mode == "planning" {
        return None;
    }
    let mut streak: Vec<&Event> = ctx
        .st
        .tool_events()
        .rev()
        .take_while(|x| x.category == Some(OpCategory::Plan))
        .collect();
    // Writing out a plan item by item (TaskCreate ×N) is one planning act, not N revisions.
    streak.dedup_by(|a, b| {
        a.tool_name == b.tool_name && a.tool_name.as_deref().is_some_and(|n| n.contains("Create"))
    });
    if streak.len() < ctx.p.planning_streak as usize {
        return None;
    }
    let start = streak.last()?.seq;
    Some(build(ctx, F {
        det: Detector::PlanningParalysis,
        key: format!("F:{start}"),
        conf: ramp(streak.len(), ctx.p.planning_streak, 0.62, 0.05),
        count: streak.len(),
        ev: evidence(streak.iter().rev().map(|x| x.seq)),
        summary: format!("Planning paralysis: {} consecutive planning/todo updates without executing any step.", streak.len()),
        recs: vec!["Execute the first concrete step of the current plan before revising it again.".into()],
        fp: vec!["Planning-only tasks are legitimate; set task_mode=planning to disable this detector.".into()],
        subject: None,
    }))
}

// ------------------------------------------------------------ D / L progress & budget
fn no_progress(ctx: &Ctx, e: &Event) -> Vec<Finding> {
    let since = ctx.st.progress.last_any();
    let calls: Vec<&Event> = ctx
        .st
        .tool_events()
        .filter(|x| x.seq > since && !x.polling)
        .collect();
    let n = calls.len();
    let mut out = Vec::new();
    if n >= ctx.p.no_progress_calls as usize {
        let distinct: BTreeSet<_> = calls.iter().filter_map(|x| x.args_fp.as_ref()).collect();
        let ratio = distinct.len() as f32 / n as f32;
        if ratio <= 0.5 {
            let failures = calls
                .iter()
                .filter(|x| x.status == ExecStatus::Failure)
                .count();
            out.push(build(ctx, F {
                det: Detector::NoProgress,
                key: format!("D:{since}"),
                conf: (0.62 + (0.5 - ratio) * 0.5).min(0.85),
                count: n,
                ev: evidence(calls.iter().map(|x| x.seq)),
                summary: format!(
                    "No-progress loop: {n} tool calls ({failures} failed) since the last progress signal, using only {} distinct operations.",
                    distinct.len()
                ),
                recs: recovery::general_reset(),
                fp: vec!["Progress is estimated from observable tool results only and may miss progress the tools do not show.".into()],
                subject: None,
            }));
        }
    }
    let budget = ctx.p.resource_calls_budget as usize;
    if n >= budget {
        let conf = if n as f32 >= budget as f32 * 1.5 {
            0.75
        } else {
            0.6
        };
        let dur: u64 = calls.iter().filter_map(|x| x.duration_ms).sum();
        out.push(build(ctx, F {
            det: Detector::ResourceExhaustion,
            key: format!("L:{since}:{}", u8::from(conf > 0.7)),
            conf,
            count: n,
            ev: evidence(calls.iter().map(|x| x.seq)),
            summary: format!(
                "Resource budget: {n} tool calls ({:.1} min of tool time) since the last progress signal (budget {budget}).",
                dur as f64 / 60_000.0
            ),
            recs: vec!["Stop and summarize status for the user if the remaining path is unclear.".into()],
            fp: vec!["Long productive tasks can exceed call budgets; raise resource_calls_budget for them.".into()],
            subject: None,
        }));
    }
    let _ = e;
    out
}

// ------------------------------------------------------------ N premature completion
pub fn premature_completion(ctx: &Ctx, _stop: &Event) -> Option<Finding> {
    let st = ctx.st;
    let last_verify = st
        .tool_events()
        .rev()
        .find(|x| x.shell_kind == Some(ShellKind::Verify) && !x.polling)?;
    if last_verify.turn != st.turn || last_verify.status != ExecStatus::Failure {
        return None;
    }
    let class = last_verify.error_class.as_deref().unwrap_or("unknown");
    Some(build(ctx, F {
        det: Detector::PrematureCompletion,
        key: format!("N:{}", last_verify.seq),
        conf: 0.7,
        count: 1,
        ev: vec![last_verify.seq],
        summary: format!(
            "Possible premature completion: the agent stopped, but the most recent check in this turn ({}) failed with {class} and was not re-run successfully.",
            code(&label(last_verify))
        ),
        recs: vec!["Re-run the check, or state explicitly to the user that it is still failing and why.".into()],
        fp: vec![
            "The failure may be expected (e.g. writing a failing test first) or out of scope.".into(),
            "LOOPFIX only sees tool results, not the agent's final message or acceptance criteria.".into(),
        ],
        subject: None,
    }))
}

// ------------------------------------------------------------ O edit thrashing
/// A successful change to a file through an edit tool or a shell write (redirect, tee, sed -i).
fn is_file_mutation(x: &Event) -> bool {
    x.status == ExecStatus::Success
        && x.target_path.is_some()
        && (x.category.is_some_and(OpCategory::is_mutation)
            || x.shell_kind == Some(ShellKind::Mutate))
}

fn edit_thrashing(ctx: &Ctx, e: &Event) -> Option<Finding> {
    if !is_file_mutation(e) {
        return None;
    }
    let path = e.target_path.as_ref()?;
    let since = ctx.st.progress.last_observed_seq;
    let muts: Vec<&Event> = ctx
        .st
        .tool_events()
        .filter(|x| x.seq > since && is_file_mutation(x) && x.target_path.as_ref() == Some(path))
        .collect();
    if muts.len() < ctx.p.edit_thrash_min as usize {
        return None;
    }
    // Refinement while checks improve is normal; thrashing means the checks keep failing.
    let first = muts[0].seq;
    let failures: Vec<&str> = ctx
        .st
        .tool_events()
        .filter(|x| {
            x.seq > first
                && x.shell_kind == Some(ShellKind::Verify)
                && x.status == ExecStatus::Failure
        })
        .map(|x| x.error_fp.as_deref().unwrap_or(""))
        .collect();
    let failed_checks = failures.len();
    // Each run failing differently is TDD-style progress; thrashing means a failure recurs.
    let distinct: BTreeSet<&str> = failures.iter().copied().collect();
    if failed_checks < 2 || distinct.len() == failed_checks {
        return None;
    }
    let via_shell = muts
        .iter()
        .filter(|x| x.category == Some(OpCategory::Shell))
        .count();
    let mut recs = vec![
        "Stop editing this file for a moment. Re-read the latest failing check output and state which line of it the next change will fix.".into(),
        "If several attempts have not moved the failure, the cause is probably outside this file.".into(),
    ];
    if via_shell > 0 {
        recs.push(format!("{via_shell} of these changes were made through shell writes (redirect, tee, sed -i); prefer the edit tool so each change is visible and reviewable."));
    }
    Some(build(ctx, F {
        det: Detector::EditThrashing,
        key: format!("O:{path}:{since}"),
        conf: ramp(muts.len(), ctx.p.edit_thrash_min, 0.72, 0.06),
        count: muts.len(),
        ev: evidence(muts.iter().map(|x| x.seq)),
        summary: format!(
            "Edit thrashing: {} was changed {} times while checks kept failing ({failed_checks} failed check runs) and nothing observably improved.",
            code(path),
            muts.len()
        ),
        recs,
        fp: vec!["Large intended rewrites of one file look similar; this only fires while verification keeps failing.".into()],
        subject: None,
    }))
}

// ------------------------------------------------------------ R stale polling
fn stale_polling(ctx: &Ctx, e: &Event) -> Option<Finding> {
    if !e.polling {
        return None;
    }
    let op = e.op_fp.as_ref()?;
    let sig = e.outcome_sig();
    let since = ctx.st.progress.last_any();
    let same: Vec<&Event> = ctx
        .st
        .tool_events()
        .filter(|x| x.seq > since && x.polling && x.op_fp.as_ref() == Some(op))
        .rev()
        .take_while(|x| x.outcome_sig() == sig)
        .collect();
    let n = same.len();
    if n < ctx.p.stale_poll_min as usize {
        return None;
    }
    let first = same
        .last()
        .map(|x| x.timestamp_ms)
        .unwrap_or(e.timestamp_ms);
    let mins = (e.timestamp_ms - first).max(0) / 60_000;
    Some(build(ctx, F {
        det: Detector::StalePolling,
        key: format!("R:{op}:{since}"),
        conf: ramp(n, ctx.p.stale_poll_min, 0.6, 0.02),
        count: n,
        ev: evidence(same.iter().rev().map(|x| x.seq)),
        summary: format!(
            "Stale polling: {} returned the same result {n} times in a row (over ~{mins} min).",
            code(&label(e))
        ),
        recs: vec![
            "Check whether the thing being waited for is actually running (logs, status of the job), instead of polling the same view again.".into(),
            "Poll less often, or wait for a completion signal with a timeout.".into(),
        ],
        fp: vec!["Long CI jobs or deploys can legitimately report the same status for a while.".into()],
        subject: None,
    }))
}

// ------------------------------------------------------------ S failure streak
fn failure_streak(ctx: &Ctx, e: &Event) -> Option<Finding> {
    if e.status != ExecStatus::Failure {
        return None;
    }
    let streak: Vec<&Event> = ctx
        .st
        .tool_events()
        .rev()
        .take_while(|x| x.status == ExecStatus::Failure)
        .collect();
    let n = streak.len();
    if n < ctx.p.failure_streak_min as usize {
        return None;
    }
    // A single repeated operation is detector A's job.
    let ops: BTreeSet<&str> = streak.iter().filter_map(|x| x.args_fp.as_deref()).collect();
    if ops.len() < 2 {
        return None;
    }
    let start = streak.last().map(|x| x.seq).unwrap_or(e.seq);
    Some(build(ctx, F {
        det: Detector::FailureStreak,
        key: format!("S:{start}"),
        conf: ramp(n, ctx.p.failure_streak_min, 0.68, 0.04),
        count: n,
        ev: evidence(streak.iter().rev().map(|x| x.seq)),
        summary: format!(
            "Failure streak: the last {n} tool calls all failed ({} different operations), with no success in between.",
            ops.len()
        ),
        recs: vec![
            "Pause and diagnose the environment first (working directory, dependencies, permissions, paths): many different calls failing usually share one cause.".into(),
            "Run one minimal command that should certainly succeed to re-establish a known-good state.".into(),
        ],
        fp: vec!["Exploring which of several candidate commands exists can produce a run of expected failures.".into()],
        subject: None,
    }))
}

// ------------------------------------------------------------ P stop loop
/// Consecutive Stops with no tool use between them: a Stop hook (or goal) keeps
/// re-prompting and the agent keeps answering without acting.
pub fn stop_loop(ctx: &Ctx, stop: &Event) -> Option<Finding> {
    let mut stops: Vec<u64> = Vec::new();
    for x in ctx.st.window.iter().rev() {
        match x.event_type {
            EventType::Stop => stops.push(x.seq),
            EventType::PreToolUse
            | EventType::PostToolUse
            | EventType::PostToolUseFailure
            | EventType::UserPrompt
            | EventType::SubagentStart
            | EventType::SubagentStop => break,
            _ => {}
        }
    }
    let n = stops.len();
    if n < ctx.p.stop_loop_min as usize {
        return None;
    }
    let hook = stop.stop_hook_active == Some(true);
    let first = stops.last().copied().unwrap_or(stop.seq);
    Some(build(ctx, F {
        det: Detector::StopLoop,
        key: format!("P:{first}"),
        conf: ramp(n, ctx.p.stop_loop_min, 0.75, 0.08),
        count: n,
        ev: evidence(stops.iter().rev().copied()),
        summary: format!(
            "Stop loop: the agent ended its turn {n} times in a row without using any tool{}.",
            if hook { ", each time continued by a Stop hook" } else { "" }
        ),
        recs: vec![
            "A Stop hook or an active goal is probably asking for something the agent cannot do without new input. Check the hook's condition or clear the goal.".into(),
            "Give the agent the missing information, or end the session.".into(),
        ],
        fp: vec!["Short clarifying exchanges driven by a hook can look the same.".into()],
        subject: None,
    }))
}

// ------------------------------------------------------------ Q compaction loop
/// Repeated context compactions without observed progress: the task no longer fits the context.
pub fn compaction_loop(ctx: &Ctx) -> Option<Finding> {
    let since = ctx.st.progress.last_observed_seq;
    let c: Vec<u64> = ctx
        .st
        .compactions
        .iter()
        .copied()
        .filter(|s| *s > since)
        .collect();
    if c.len() < ctx.p.compaction_loop_min as usize {
        return None;
    }
    // Stuck, not just long: a check kept failing after the first of these compactions.
    let failing_after = ctx.st.tool_events().any(|x| {
        x.seq > c[0] && x.shell_kind == Some(ShellKind::Verify) && x.status == ExecStatus::Failure
    });
    if !failing_after {
        return None;
    }
    Some(build(ctx, F {
        det: Detector::CompactionLoop,
        key: format!("Q:{since}"),
        conf: ramp(c.len(), ctx.p.compaction_loop_min, 0.65, 0.08),
        count: c.len(),
        ev: evidence(c.iter().copied()),
        summary: format!(
            "Compaction loop: the context was compacted {} times since the last observed progress while checks kept failing.",
            c.len()
        ),
        recs: vec![
            "Split the task: finish and verify one part, then start a fresh session for the next.".into(),
            "Write the current plan and findings to a file so they survive compaction instead of being rediscovered.".into(),
        ],
        fp: vec!["Very long, productive sessions also compact; this only counts compactions with no observed progress between them.".into()],
        subject: None,
    }))
}

/// Run all per-tool-result detectors for the newest completed tool event.
pub fn on_tool_result(ctx: &Ctx, e: &Event) -> Vec<Finding> {
    if is_exempt(e, ctx.cfg, ctx.exempt) {
        return vec![];
    }
    if ctx
        .st
        .user_repeat_covers(e.args_fp.as_deref(), e.turn, false)
    {
        // The user asked for repetition in this turn and the attempts are within what was
        // asked for: only budget-level detectors run. Beyond it, everything below applies.
        return no_progress(ctx, e)
            .into_iter()
            .filter(|f| f.detector == Detector::ResourceExhaustion)
            .collect();
    }
    let mut out: Vec<Finding> = [
        exact_repetition(ctx, e),
        semantic_repetition(ctx, e),
        repeated_failure(ctx, e),
        error_fix_error(ctx, e),
        tool_switching(ctx, e),
        circular_workflow(ctx, e),
        oscillating_edits(ctx, e),
        research_recursion(ctx, e),
        context_degradation(ctx, e),
        delegation_recursion(ctx, e),
        planning_paralysis(ctx, e),
        edit_thrashing(ctx, e),
        stale_polling(ctx, e),
        failure_streak(ctx, e),
    ]
    .into_iter()
    .flatten()
    .collect();
    out.extend(no_progress(ctx, e));
    out
}
