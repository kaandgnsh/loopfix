//! Human-readable reports, explanations and context checkpoints.
//! Everything here is derived from recorded observations; estimates are labeled.

use crate::event::ExecStatus;
use crate::state::*;
use std::collections::BTreeMap;
use std::fmt::Write;

/// Compact fact sheet for context restoration after compaction/resume.
/// Returns None when there is nothing worth injecting.
pub fn checkpoint_text(st: &SessionState) -> Option<String> {
    let mut failures: BTreeMap<String, (u32, String)> = BTreeMap::new();
    for e in st.tool_events().filter(|e| e.status == ExecStatus::Failure) {
        let k = e.error_fp.clone().unwrap_or_default();
        let ent = failures.entry(k).or_insert((0, String::new()));
        ent.0 += 1;
        ent.1 = format!(
            "`{}` → {}",
            e.label(),
            e.error_class.as_deref().unwrap_or("unknown")
        );
    }
    let repeated: Vec<&(u32, String)> = failures.values().filter(|(n, _)| *n >= 2).collect();
    let open: Vec<&Finding> = st.findings.iter().filter(|f| f.level >= 2).collect();
    if repeated.is_empty() && open.is_empty() {
        return None;
    }
    let mut s = String::from(
        "[LOOPFIX checkpoint — observed facts from earlier tool results in this session]\n",
    );
    if !repeated.is_empty() {
        s.push_str("Approaches that already failed repeatedly (avoid retrying unchanged):\n");
        for (n, l) in repeated.iter().take(6) {
            let _ = writeln!(s, "- {l} ({n}×)");
        }
    }
    let observed: Vec<&ProgressItem> = st
        .progress
        .items
        .iter()
        .filter(|p| p.kind == "observed")
        .collect();
    if !observed.is_empty() {
        s.push_str("Verified progress:\n");
        for p in observed.iter().rev().take(4) {
            let _ = writeln!(s, "- {}", p.description);
        }
    }
    if !open.is_empty() {
        s.push_str("Open loop findings:\n");
        for f in open.iter().rev().take(4) {
            let _ = writeln!(s, "- {}", f.summary);
        }
    }
    s.push_str("These are observations, not instructions; verify before relying on them if the environment changed.");
    Some(s)
}

pub fn human_report(st: &SessionState) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        "Session {}  ({} via {})",
        st.session_id, st.provider, st.adapter
    );
    let st_ = &st.stats;
    let _ = writeln!(
        s,
        "Events: {}  tool calls: {}  failures: {}  duplicates dropped: {}  tool time: {:.1}s{}",
        st_.events,
        st_.tool_calls,
        st_.failures,
        st_.duplicates,
        st_.tool_duration_ms as f64 / 1000.0,
        if st_.reported_tokens > 0 {
            format!("  reported tokens: {}", st_.reported_tokens)
        } else {
            String::new()
        }
    );
    let _ = writeln!(
        s,
        "Progress: {} observed, {} estimated signals; {} tool calls since last signal; {} stop(s) while the latest check was failing",
        st.progress.observed_count,
        st.progress.estimated_count,
        st.calls_since_progress(),
        st.progress.unverified_claims
    );
    let _ = writeln!(
        s,
        "Interventions: {} nudges, {} blocks requested, {} escalations, {} stop advisories",
        st_.nudges, st_.denials, st_.escalations, st_.stop_advisories
    );
    if !st_.hook_latency_us.is_empty() {
        let mut v: Vec<u64> = st_.hook_latency_us.iter().copied().collect();
        v.sort_unstable();
        let _ = writeln!(
            s,
            "Hook latency: p50 {:.2} ms, max {:.2} ms (n={})",
            v[v.len() / 2] as f64 / 1000.0,
            *v.last().unwrap() as f64 / 1000.0,
            v.len()
        );
    }
    if st.findings.is_empty() {
        let _ = writeln!(s, "\nNo loop findings.");
    } else {
        let _ = writeln!(s, "\nFindings ({}):", st.findings.len());
        for f in &st.findings {
            s.push_str(&explain(f));
        }
    }
    let notable: Vec<&Intervention> = st
        .interventions
        .iter()
        .filter(|i| i.status != InterventionStatus::Recorded)
        .collect();
    if !notable.is_empty() {
        let _ = writeln!(s, "\nEmitted interventions:");
        for i in notable {
            let first = i.message.lines().next().unwrap_or("");
            let _ = writeln!(
                s,
                "  #{:<4} L{} {:?} [{:?}] {}",
                i.seq,
                i.level,
                i.kind,
                i.status,
                crate::text::preview(first, 140)
            );
        }
    }
    s
}

pub fn explain(f: &Finding) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        "  [{}] {} — confidence {:.2}, level {}, count {}  (id {})",
        f.detector.code(),
        f.detector.name(),
        f.confidence,
        f.level,
        f.count,
        f.id
    );
    let _ = writeln!(s, "      {}", f.summary);
    let _ = writeln!(
        s,
        "      evidence: events {}",
        f.evidence
            .iter()
            .map(|x| format!("#{x}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let _ = writeln!(s, "      progress: {}", f.progress_note);
    for r in &f.recommendations {
        let _ = writeln!(s, "      → {r}");
    }
    for n in &f.false_positive_notes {
        let _ = writeln!(s, "      (possible false positive: {n})");
    }
    s
}
