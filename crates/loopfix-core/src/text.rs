//! Text canonicalization: fingerprints, volatile-token stripping, error
//! signatures and classes, secret redaction and shell command analysis.

use crate::event::ShellKind;
use regex::bytes::Regex as BRegex;
use regex::Regex;
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

/// Upper bound on bytes of any single text we normalize (bounds CPU per event).
pub const MAX_TEXT: usize = 64 * 1024;

/// Length-prefixed SHA-256, truncated to 64 bits (16 hex chars).
pub fn hash(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update((p.len() as u64).to_le_bytes());
        h.update(p.as_bytes());
    }
    let out = h.finalize();
    out[..8].iter().map(|b| format!("{b:02x}")).collect()
}

pub fn cap(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn re(p: &str) -> Regex {
    Regex::new(p).expect("static regex")
}

/// Case-insensitive and class-heavy patterns are compiled as byte regexes without Unicode
/// (ASCII `\w`, `\b`, case folding). Unicode case-folding tables made the first event of
/// every hook process cost ~20 ms; this keeps it near 1 ms. Non-ASCII literals (Turkish
/// words) still match as their UTF-8 bytes.
fn bre(p: &str) -> BRegex {
    regex::bytes::RegexBuilder::new(p)
        .unicode(false)
        .build()
        .expect("static regex")
}

/// `replace_all` for byte regexes on text. Patterns only match whole ASCII tokens, so the
/// result stays valid UTF-8; `from_utf8_lossy` is a guard, not an expected path.
fn breplace(s: String, r: &BRegex, rep: &str) -> String {
    if !r.is_match(s.as_bytes()) {
        return s;
    }
    String::from_utf8_lossy(&r.replace_all(s.as_bytes(), rep.as_bytes())).into_owned()
}

static VOLATILE: LazyLock<Vec<(BRegex, &'static str)>> = LazyLock::new(|| {
    vec![
        (
            bre(r"\b\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:[.,]\d+)?(?:Z|[+-]\d{2}:?\d{2})?"),
            "<ts>",
        ),
        (bre(r"\b\d{2}:\d{2}:\d{2}(?:\.\d+)?\b"), "<time>"),
        (
            bre(r"(?i)\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b"),
            "<uuid>",
        ),
        (bre(r"(?i)\b0x[0-9a-f]+\b"), "<hex>"),
        (bre(r"(?i)\b[0-9a-f]{12,}\b"), "<hex>"),
        (
            bre(r#"(?:/private)?/(?:tmp|var/folders|var/tmp)/[^\s:'"()]+"#),
            "<tmp>",
        ),
        (
            bre(r"(?i)\b\d+(?:\.\d+)?\s?(?:ms|µs|us|ns|s|secs?|seconds?)\b"),
            "<dur>",
        ),
        (bre(r"(?i)\bpid[ =:]?\d+\b"), "pid <n>"),
        (bre(r"[ \t]+"), " "),
    ]
});

/// Remove tokens that vary between otherwise identical runs
/// (timestamps, durations, temp paths, addresses, ids).
pub fn normalize_volatile(s: &str) -> String {
    let mut out = cap(s, MAX_TEXT).to_string();
    for (r, rep) in VOLATILE.iter() {
        out = breplace(out, r, rep);
    }
    out
}

static ERRLINE: LazyLock<BRegex> = LazyLock::new(|| {
    bre(
        r"(?i)(error|exception|failed|failure|fatal|panicked|cannot|can't|could not|not found|denied|refused|traceback|undefined|unresolved|assert|expected|\bFAIL\b|E\d{4})",
    )
});
static EXIT_LINE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^exit code:?\s*(-?\d+)"));

pub fn parse_exit_code(err: &str) -> Option<i32> {
    let first = err.lines().next()?.trim();
    EXIT_LINE.captures(first).and_then(|c| c[1].parse().ok())
}

/// Stable root-error signature: volatile tokens removed, only error-bearing lines kept.
pub fn error_signature(err: &str) -> String {
    let norm = normalize_volatile(err);
    let lines: Vec<&str> = norm
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !EXIT_LINE.is_match(l))
        .collect();
    let key: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| ERRLINE.is_match(l.as_bytes()))
        .take(12)
        .collect();
    if key.is_empty() {
        lines.into_iter().take(8).collect::<Vec<_>>().join("\n")
    } else {
        key.join("\n")
    }
}

pub fn error_fingerprint(err: &str) -> String {
    hash(&["err", &error_signature(err)])
}

pub fn output_fingerprint(out: &str) -> String {
    hash(&["out", &normalize_volatile(out)])
}

/// Error classes in priority order: the first matching class wins.
const ERROR_PATTERNS: &[(&str, &str)] = &[
    (
        "edit_mismatch",
        r"(?i)string to replace not found|old_string|file has not been read yet|has been modified since|found \d+ matches of the string",
    ),
    // The agent's own permission system refused the tool call (not an OS error).
    (
        "tool_denied",
        r"(?i)requires approval|was denied by|doesn't want to proceed|tool use was rejected|permission for this action was denied|auto mode classifier|permission to use \S+ (?:has been|was) denied",
    ),
    (
        "permission_denied",
        r"(?i)permission denied|EACCES|EPERM|operation not permitted|access denied|not allowed",
    ),
    (
        "command_not_found",
        r"(?i)command not found|is not recognized as an internal|executable file not found|spawn \S+ ENOENT",
    ),
    (
        "module_not_found",
        r"(?i)ModuleNotFoundError|No module named|Cannot find module|module not found|unresolved import|can't find crate|could not find crate|cannot find package|ImportError",
    ),
    (
        "dependency_conflict",
        r"(?i)ERESOLVE|dependency conflict|version solving failed|could not satisfy|conflicting dependencies|ResolutionImpossible",
    ),
    (
        "network",
        r"(?i)ECONNREFUSED|ECONNRESET|ETIMEDOUT|ENOTFOUND|EAI_AGAIN|connection refused|could not resolve host|network is unreachable|getaddrinfo|certificate verify failed|\b50[234]\b.*(gateway|unavailable)",
    ),
    ("timeout", r"(?i)timed out|timeout|deadline exceeded"),
    (
        "out_of_memory",
        r"(?i)out of memory|heap out of memory|MemoryError|\bOOM\b|signal: 9|Killed\b",
    ),
    (
        "syntax_error",
        r"(?i)SyntaxError|syntax error|unexpected token|parse error|ParseError|IndentationError",
    ),
    (
        "type_error",
        r"(?i)TypeError|mismatched types|error\[E0308\]|is not assignable to type|\bTS2\d{3}\b",
    ),
    (
        "compile_error",
        r"(?i)error\[E\d{4}\]|could not compile|compilation failed|build failed|cannot find symbol|error TS\d+|undefined reference",
    ),
    (
        "test_failure",
        r"(?i)\bFAILED\b|\bFAIL\b|AssertionError|assertion failed|assert_eq|tests? failed|test result: FAILED|\d+ failed|expected .* (got|received|but was)",
    ),
    (
        "file_not_found",
        r"(?i)No such file or directory|ENOENT|FileNotFoundError|does not exist|cannot find the (file|path)",
    ),
];

/// All error classes compiled as one set: one automaton instead of one per class.
static ERROR_SET: LazyLock<regex::bytes::RegexSet> = LazyLock::new(|| {
    regex::bytes::RegexSetBuilder::new(ERROR_PATTERNS.iter().map(|(_, p)| *p))
        .unicode(false)
        .build()
        .expect("static regex")
});

pub fn classify_error(err: &str) -> &'static str {
    let s = cap(err, MAX_TEXT);
    ERROR_SET
        .matches(s.as_bytes())
        .iter()
        .next()
        .map_or("unknown", |i| ERROR_PATTERNS[i].0)
}

static REDACTIONS: LazyLock<Vec<(BRegex, &'static str)>> = LazyLock::new(|| {
    vec![
        (
            bre(r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?(-----END [A-Z ]*PRIVATE KEY-----|$)"),
            "[REDACTED_PRIVATE_KEY]",
        ),
        (
            bre(r"(?i)(authorization:\s*(?:bearer|basic|token)\s+)\S+"),
            "${1}[REDACTED]",
        ),
        (
            bre(
                r"(?i)\b((?:[a-z0-9_]*_)?(?:api_?key|apikey|token|secret|password|passwd|pwd|access_?key|private_?key|client_?secret|auth))(\s*[=:]\s*)(\x22[^\x22]*\x22|'[^']*'|\S+)",
            ),
            "${1}${2}[REDACTED]",
        ),
        (
            bre(r"(?i)(--?[a-z0-9-]*(?:token|key|secret|password|passwd)[a-z0-9-]*)(\s+|=)(\S+)"),
            "${1}${2}[REDACTED]",
        ),
        (bre(r"\bsk-[A-Za-z0-9_\-]{16,}"), "[REDACTED]"),
        (bre(r"\bgh[pousr]_[A-Za-z0-9]{20,}"), "[REDACTED]"),
        (bre(r"\bgithub_pat_[A-Za-z0-9_]{20,}"), "[REDACTED]"),
        (bre(r"\bAKIA[0-9A-Z]{16}\b"), "[REDACTED]"),
        (bre(r"\bxox[baprs]-[A-Za-z0-9-]{10,}"), "[REDACTED]"),
        (
            bre(r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}"),
            "[REDACTED_JWT]",
        ),
        (bre(r"(://)[^/\s:@]+:[^/\s@]+@"), "${1}[REDACTED]@"),
    ]
});

pub fn redact(s: &str) -> String {
    let mut out = cap(s, MAX_TEXT).to_string();
    for (r, rep) in REDACTIONS.iter() {
        out = breplace(out, r, rep);
    }
    out
}

/// Redacted single-line preview, truncated to `max` chars.
pub fn preview(s: &str, max: usize) -> String {
    let one: String = redact(s).split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= max {
        one
    } else {
        let t: String = one.chars().take(max).collect();
        format!("{t}…")
    }
}

static REPEAT_REQUEST: LazyLock<BRegex> = LazyLock::new(|| {
    bre(
        r"(?i)\b(again|repeat(edly)?|retry|re-?run|\d+\s*(x|times)|several times|multiple times|flaky|flakiness|until it (passes|works|succeeds)|keep (trying|running|polling)|poll|monitor|watch|tekrar\w*|yeniden (dene|çalıştır|başlat)\w*|\d+\s*(kez|kere|defa)|birkaç (kez|kere|defa)|defalarca|(geçene|çalışana|olana|düzelene) kadar|izle\w*|takip et\w*)\b",
    )
});

/// Whether a user prompt explicitly asks for repetition (used only as a boolean).
pub fn requests_repetition(prompt: &str) -> bool {
    REPEAT_REQUEST.is_match(cap(prompt, 8 * 1024).as_bytes())
}

static REPEAT_COUNT: LazyLock<BRegex> =
    LazyLock::new(|| bre(r"(?i)\b(\d{1,3})\s*(?:x|times|kez|kere|defa)\b"));

/// Number of repetitions the user asked for ("run it 5 times", "3x"), if stated. Clamped to 1..=50.
pub fn requested_repetitions(prompt: &str) -> Option<u32> {
    let c = REPEAT_COUNT.captures(cap(prompt, 8 * 1024).as_bytes())?;
    std::str::from_utf8(&c[1])
        .ok()?
        .parse::<u32>()
        .ok()
        .map(|n| n.clamp(1, 50))
}

// ---------------------------------------------------------------- shell

#[derive(Debug, Clone, PartialEq)]
pub struct ShellAnalysis {
    /// `cd <dir> &&` prefix target, if present.
    pub cd_target: Option<String>,
    /// Whitespace-canonical command (cd prefix removed). Used for exact fingerprints.
    pub canonical: String,
    /// Semantically normalized command (display pipes, verbosity flags, runner aliases removed).
    pub semantic: String,
    pub kind: ShellKind,
    pub polling: bool,
    /// Files the command writes directly: `>`/`>>` redirects, `tee`, `sed -i`, `perl -i`
    /// (agents use these to bypass edit tools). Quotes stripped, as written (may be relative).
    pub write_targets: Vec<String>,
}

static CD_PREFIX: LazyLock<Regex> = LazyLock::new(|| re(r#"^cd\s+("[^"]+"|'[^']+'|\S+)\s*&&\s*"#));
static DISPLAY_PIPE: LazyLock<Regex> =
    LazyLock::new(|| re(r"\s*\|\s*(?:tail|head)(?:\s+-n)?(?:\s+-?\d+)?\s*$"));
static STDERR_MERGE: LazyLock<Regex> = LazyLock::new(|| re(r"\s*2>&1"));
static RUNNER_ALIASES: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    vec![
        (re(r"^python3?\s+-m\s+pytest\b"), "pytest"),
        (re(r"^py\.test\b"), "pytest"),
        (re(r"^(npm|pnpm|yarn|bun)\s+run\s+test\b"), "$1 test"),
        (re(r"^npm\s+t\b"), "npm test"),
        (re(r"^npx\s+(jest|vitest|tsc|eslint)\b"), "$1"),
        (re(r"^python3\s"), "python "),
    ]
});
const NOISE_FLAGS: &[&str] = &[
    "-v",
    "-vv",
    "-vvv",
    "-q",
    "-qq",
    "--quiet",
    "--verbose",
    "-s",
    "--color=always",
    "--color=never",
    "--no-header",
    "--tb=short",
    "--tb=long",
    "--tb=line",
];
const NOISE_RUNNERS: &[&str] = &[
    "pytest", "cargo", "go", "jest", "vitest", "npm", "pnpm", "yarn", "bun", "tsc", "mypy", "ruff",
];

static MUTATE: LazyLock<BRegex> = LazyLock::new(|| {
    bre(
        r"^(?:sudo\s+)?(?:rm|mv|cp|mkdir|rmdir|touch|chmod|chown|ln|patch|truncate|dd|tee|install|unzip|ln)\b|^sed\s+(?:-[a-zA-Z]*i|--in-place)|^perl\s+-[a-zA-Z]*i|^tar\s+-?[a-zA-Z]*x|^git\s+(?:checkout|switch|reset|restore|commit|apply|am|stash|pull|merge|rebase|cherry-pick|revert|clean|add|rm|mv|clone|fetch|init)\b|^(?:npm|pnpm|yarn|bun)\s+(?:i|install|add|remove|uninstall|ci|update|upgrade|link)\b|^(?:pip3?|uv\s+pip|python\s+-m\s+pip)\s+(?:install|uninstall)\b|^uv\s+(?:add|sync|remove|venv)\b|^python\s+-m\s+venv\b|^poetry\s+(?:add|install|update|remove)\b|^cargo\s+(?:add|remove|update|install|fmt|fix|clean)\b|^go\s+(?:get|mod)\b|^(?:apt|apt-get|brew|dnf|yum|apk|pacman)\b|^(?:export|unset|source|\.)\s|^docker\s+(?:build|run|rm|compose|pull)\b|^make\s+(?:clean|install)\b|^(?:prettier|black|gofmt|rustfmt|isort)\b|^ruff\s+format\b|\s--fix\b|^find\b.*\s(?:-delete|-exec\s+rm)\b",
    )
});
static VERIFY: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"^(?:pytest|tox|nox|jest|vitest|mocha|ava|tsc|mypy|pyright|ruff(?:\s+check)?|eslint|flake8|pylint|rspec|phpunit|ctest|go\s+(?:test|build|vet|run)|cargo\s+(?:test|build|check|clippy|run|nextest|bench)|(?:npm|pnpm|yarn|bun)\s+(?:test|build|lint|run\s+(?:build|lint|typecheck|check|test))|make(?:\s+(?:test|check|build|all))?$|make\s+(?:test|check|build|all)\b|mvn\b|gradle\b|\./gradlew\b|dotnet\s+(?:test|build)|deno\s+(?:test|check)|swift\s+(?:test|build)|bazel\s+(?:test|build)|python\s+-m\s+(?:unittest|mypy|pytest)|gcc\b|g\+\+|clang\b|javac\b|rustc\b)",
    )
});
static READ: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"^(?:ls|ll|cat|head|tail|less|more|grep|egrep|fgrep|rg|ag|find|fd|tree|pwd|echo|printf|wc|which|whereis|type|file|stat|du|df|env|printenv|date|whoami|uname|ps|id|diff|cmp|sort|uniq|cut|awk|jq|yq|true|sleep|nproc|free|git\s+(?:status|diff|log|show|branch|remote|rev-parse|blame|ls-files|describe|config\s+--get))\b",
    )
});
static POLLING: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?:^|\s|;|&&)(?:sleep|watch)\s|gh\s+(?:run|pr)\s+(?:view|watch|checks|list)|kubectl\s+(?:get|wait|rollout\s+status)|docker\s+(?:ps|logs)|tail\s+-[fF]|curl\b.*(?:health|status|ready)|until\s|while\s",
    )
});
static REDIRECT: LazyLock<Regex> = LazyLock::new(|| re(r"(?:^|[^0-9&>])>{1,2}\s*([^\s&|;]+)"));
static SEGMENT_SPLIT: LazyLock<Regex> = LazyLock::new(|| re(r"\s*(?:&&|\|\||;|\|)\s*"));
static TEE: LazyLock<Regex> =
    LazyLock::new(|| re(r#"^tee(?:\s+-a|\s+--append)?\s+("[^"]+"|'[^']+'|[^\s-]\S*)"#));
static IN_PLACE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r#"^(?:sed\s+(?:-[A-Za-z]*i[A-Za-z]*\S*|--in-place\S*)|perl\s+-[A-Za-z]*i[A-Za-z]*\S*)\s.*?("[^"]+"|'[^']+'|\S+)$"#,
    )
});

fn unquote(s: &str) -> String {
    s.trim_matches(|c| c == '"' || c == '\'').to_string()
}

/// Files a shell command writes directly (see [`ShellAnalysis::write_targets`]). At most 8.
fn shell_write_targets(canonical: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    // Heredoc bodies are not part of the command line we analyse.
    let line = canonical.split("<<").next().unwrap_or(canonical);
    for c in REDIRECT.captures_iter(line) {
        let t = unquote(&c[1]);
        if t != "/dev/null" && !t.starts_with('&') && !t.starts_with("/dev/") {
            out.push(t);
        }
    }
    for seg in SEGMENT_SPLIT.split(line) {
        let seg = seg.trim();
        for r in [&*TEE, &*IN_PLACE] {
            if let Some(c) = r.captures(seg) {
                let t = unquote(&c[1]);
                if !t.starts_with("/dev/") {
                    out.push(t);
                }
            }
        }
    }
    out.dedup();
    out.truncate(8);
    out
}

fn strip_noise_flags(cmd: &str) -> String {
    let toks: Vec<&str> = cmd.split(' ').collect();
    let Some(first) = toks.first() else {
        return String::new();
    };
    if !NOISE_RUNNERS.contains(first) {
        return cmd.to_string();
    }
    toks.into_iter()
        .filter(|t| !NOISE_FLAGS.contains(t))
        .collect::<Vec<_>>()
        .join(" ")
}

fn classify_segment(seg: &str) -> ShellKind {
    if MUTATE.is_match(seg.as_bytes()) {
        ShellKind::Mutate
    } else if VERIFY.is_match(seg) {
        ShellKind::Verify
    } else if READ.is_match(seg) {
        ShellKind::Read
    } else {
        ShellKind::Unknown
    }
}

pub fn analyze_shell(cmd: &str) -> ShellAnalysis {
    let mut canonical = cap(cmd, MAX_TEXT)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut cd_target = None;
    if let Some(c) = CD_PREFIX.captures(&canonical) {
        cd_target = Some(c[1].trim_matches(|ch| ch == '"' || ch == '\'').to_string());
        canonical = canonical[c.get(0).unwrap().end()..].to_string();
    }
    let mut semantic = STDERR_MERGE.replace_all(&canonical, "").into_owned();
    loop {
        let next = DISPLAY_PIPE.replace(&semantic, "").into_owned();
        if next == semantic {
            break;
        }
        semantic = next;
    }
    for (r, rep) in RUNNER_ALIASES.iter() {
        semantic = r.replace(&semantic, *rep).into_owned();
    }
    semantic = strip_noise_flags(semantic.trim());

    // Effect classification over every segment of a compound command.
    let mut kinds = Vec::new();
    for seg in SEGMENT_SPLIT.split(&semantic) {
        let seg = seg.trim();
        if !seg.is_empty() {
            kinds.push(classify_segment(seg));
        }
    }
    let writes_file = REDIRECT.captures_iter(&semantic).any(|c| {
        let target = &c[1];
        target != "/dev/null" && !target.starts_with('&')
    });
    let kind = if writes_file || kinds.contains(&ShellKind::Mutate) {
        ShellKind::Mutate
    } else if kinds.contains(&ShellKind::Unknown) {
        ShellKind::Unknown
    } else if kinds.contains(&ShellKind::Verify) {
        ShellKind::Verify
    } else {
        ShellKind::Read
    };
    let polling = POLLING.is_match(&canonical);
    let write_targets = shell_write_targets(&canonical);
    let kind = if write_targets.is_empty() {
        kind
    } else {
        ShellKind::Mutate
    };
    ShellAnalysis {
        cd_target,
        canonical,
        semantic,
        kind,
        polling,
        write_targets,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_write_targets_cover_common_bypasses() {
        let w = |c: &str| analyze_shell(c).write_targets;
        assert_eq!(w("cat > src/app.py <<'EOF'"), ["src/app.py"]);
        assert_eq!(w("echo x >> 'notes.md'"), ["notes.md"]);
        assert_eq!(w("sed -i 's/a/b/' src/lib.rs"), ["src/lib.rs"]);
        assert_eq!(w("sed -i.bak -e 's/a/b/' x.txt"), ["x.txt"]);
        assert_eq!(w("perl -pi -e 's/a/b/' y.pl"), ["y.pl"]);
        assert_eq!(w("make 2>&1 | tee build.log"), ["build.log"]);
        assert!(w("cargo test > /dev/null 2>&1").is_empty());
        assert!(w("sed -n '1,5p' a.txt").is_empty());
        // `>` inside a heredoc body is code, not a redirect
        assert_eq!(w("cat > a.py <<'EOF' if x > limit: print(y) EOF"), ["a.py"]);
        assert_eq!(analyze_shell("sed -i 's/a/b/' f").kind, ShellKind::Mutate);
    }

    #[test]
    fn repetition_count_is_parsed_and_clamped() {
        assert_eq!(requested_repetitions("run test_sync 5 times"), Some(5));
        assert_eq!(requested_repetitions("try it 3x please"), Some(3));
        assert_eq!(requested_repetitions("run it 900 times"), Some(50));
        assert_eq!(requested_repetitions("fix the build and retry"), None);
        assert!(requests_repetition("fix the build and retry"));
        assert_eq!(requested_repetitions("testi 5 kez çalıştır"), Some(5));
        assert_eq!(requested_repetitions("3 defa dene"), Some(3));
        assert!(requests_repetition("derlemeyi düzelt, tekrar dene"));
        assert!(requests_repetition("testler geçene kadar çalıştır"));
        assert!(!requests_repetition("README dosyasını güncelle"));
    }

    #[test]
    fn volatile_tokens_removed() {
        let a =
            "2026-11-24T10:00:01Z test failed in 3.21s at /tmp/abc123/x.py pid 4411 addr 0x7ffde";
        let b = "2026-11-25T11:22:33Z test failed in 0.9s at /tmp/zzz999/x.py pid 12 addr 0x1";
        assert_eq!(normalize_volatile(a), normalize_volatile(b));
    }

    #[test]
    fn error_fp_stable_across_timestamps_but_not_root_cause() {
        let e1 = "Exit code 1\n[10:00:01] Error: Cannot find module 'express'\n at /tmp/a1/x.js";
        let e2 = "Exit code 1\n[11:22:33] Error: Cannot find module 'express'\n at /tmp/b2/x.js";
        let e3 = "Exit code 1\n[11:22:33] Error: Cannot find module 'react'";
        assert_eq!(error_fingerprint(e1), error_fingerprint(e2));
        assert_ne!(error_fingerprint(e1), error_fingerprint(e3));
        assert_eq!(parse_exit_code(e1), Some(1));
    }

    #[test]
    fn classes() {
        assert_eq!(
            classify_error("Error: Cannot find module 'x'"),
            "module_not_found"
        );
        assert_eq!(
            classify_error("bash: foo: command not found"),
            "command_not_found"
        );
        assert_eq!(
            classify_error("Permission denied (publickey)"),
            "permission_denied"
        );
        assert_eq!(
            classify_error(
                "Permission for this action was denied by the Claude Code auto mode classifier."
            ),
            "tool_denied"
        );
        assert_eq!(
            classify_error("FAILED tests/test_a.py::test_x - AssertionError"),
            "test_failure"
        );
        assert_eq!(
            classify_error("String to replace not found in file."),
            "edit_mismatch"
        );
        assert_eq!(classify_error("weird"), "unknown");
    }

    #[test]
    fn redaction() {
        let s = "curl -H 'Authorization: Bearer abc.def' https://u:p4ss@x.io?api_key=SECRET123 --token tok ghp_aaaaaaaaaaaaaaaaaaaaaaaa sk-abcdefghijklmnopqrstu";
        let r = redact(s);
        for leak in [
            "abc.def",
            "p4ss",
            "SECRET123",
            " tok",
            "ghp_aaaa",
            "sk-abcdef",
        ] {
            assert!(!r.contains(leak), "leaked {leak} in {r}");
        }
    }

    #[test]
    fn shell_semantics() {
        let a = analyze_shell("cd /repo && python -m pytest -q tests/ 2>&1 | tail -n 20");
        let b = analyze_shell("pytest   tests/");
        assert_eq!(a.cd_target.as_deref(), Some("/repo"));
        assert_eq!(a.semantic, b.semantic);
        assert_ne!(a.canonical, b.canonical);
        assert_eq!(a.kind, ShellKind::Verify);
        assert_eq!(analyze_shell("npm run test").semantic, "npm test");
        assert_eq!(analyze_shell("npm install express").kind, ShellKind::Mutate);
        assert_eq!(analyze_shell("ls -la && cat x").kind, ShellKind::Read);
        assert_eq!(analyze_shell("echo hi > out.txt").kind, ShellKind::Mutate);
        assert_eq!(
            analyze_shell("cargo test 2>/dev/null").kind,
            ShellKind::Verify
        );
        assert_eq!(analyze_shell("./deploy.sh").kind, ShellKind::Unknown);
        assert!(analyze_shell("sleep 30 && gh run view 123").polling);
        // `-x` changes semantics and must not be stripped
        assert_ne!(
            analyze_shell("pytest -x").semantic,
            analyze_shell("pytest").semantic
        );
    }
}

#[cfg(test)]
mod compile_cost {
    use super::*;
    use std::time::Instant;
    #[test]
    #[ignore]
    fn print_static_regex_compile_cost() {
        macro_rules! t {
            ($($n:ident),*) => {$(
                let s = Instant::now(); LazyLock::force(&$n); eprintln!("{:<16} {:?}", stringify!($n), s.elapsed());
            )*};
        }
        t!(
            VOLATILE,
            ERRLINE,
            EXIT_LINE,
            ERROR_SET,
            REDACTIONS,
            REPEAT_REQUEST,
            REPEAT_COUNT,
            CD_PREFIX,
            DISPLAY_PIPE,
            STDERR_MERGE,
            RUNNER_ALIASES,
            MUTATE,
            VERIFY,
            READ,
            POLLING,
            REDIRECT,
            SEGMENT_SPLIT,
            TEE,
            IN_PLACE
        );
    }
}
