//! Pull the identity of each failure out of a CI log.
//!
//! Two granularities are collected, because they answer different questions.
//!
//! *Test names* answer "did the same tests fail on both sides?". They are what
//! you want in a summary, but they are coarse: the same test can fail on your
//! branch and on the base branch for unrelated reasons.
//!
//! *Panic signatures* — the `file:line:col` a panic came from plus the first
//! lines of its message — answer "did they fail the same way?". An empty set
//! difference on signatures is much stronger evidence than one on names.

use crate::normalize::normalize_line;
use regex::Regex;
use std::collections::BTreeSet;
use std::sync::OnceLock;

/// What a log says about a failing run.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Failures {
    /// Names of tests reported as failing, e.g. `commands::tests::dispatch`.
    pub tests: BTreeSet<String>,
    /// Normalized panic signatures, e.g. `src/commands/mod.rs:1570:9 | left: None`.
    pub signatures: BTreeSet<String>,
}

impl Failures {
    pub fn is_empty(&self) -> bool {
        self.tests.is_empty() && self.signatures.is_empty()
    }
}

struct Patterns {
    /// nextest: `FAIL codewhale-tui commands::tests::a` once normalized.
    nextest: Regex,
    /// libtest: `test commands::tests::a ... FAILED`
    libtest: Regex,
    /// `thread 'name' panicked at path/to/file.rs:1570:9:`
    panic: Regex,
    /// A plausible `module::path::test_name`, used inside a `failures:` block.
    test_path: Regex,
}

fn patterns() -> &'static Patterns {
    static PATTERNS: OnceLock<Patterns> = OnceLock::new();
    PATTERNS.get_or_init(|| Patterns {
        // `LEAK` is deliberately absent: nextest reports it for a test that
        // passed but left a handle or child process behind, and by default that
        // does not fail the run. Counting it as a failure inflates both sides.
        nextest: Regex::new(r"^(?:FAIL|SIGABRT|SIGSEGV|SIGILL|ABORT|TIMEOUT)\s+\S+\s+(\S+)$")
            .unwrap(),
        libtest: Regex::new(r"^test (\S+) \.\.\. FAILED$").unwrap(),
        panic: Regex::new(r"^thread '[^']*' panicked at ([^\s]+:\d+:\d+):$").unwrap(),
        test_path: Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z0-9_]+)+$").unwrap(),
    })
}

/// How many lines after a panic header are folded into its signature.
const SIGNATURE_CONTEXT_LINES: usize = 3;

/// How much of that context is kept.
///
/// A panic inside a terminal-rendering test prints a whole frame, which is
/// hundreds of columns wide and can carry timings or counters that differ
/// between runs. The first part of the message is what identifies the failure;
/// the rest is only noise for this purpose.
const SIGNATURE_CONTEXT_CHARS: usize = 200;

fn truncate_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        None => s.to_string(),
        Some((byte, _)) => format!("{}…", &s[..byte]),
    }
}

/// Parse a raw CI job log into the set of failures it reports.
pub fn extract(log: &str) -> Failures {
    let p = patterns();
    let lines: Vec<String> = log.lines().map(normalize_line).collect();
    let mut out = Failures::default();
    let mut in_failures_block = false;

    for (i, line) in lines.iter().enumerate() {
        if let Some(c) = p.nextest.captures(line) {
            out.tests.insert(c[1].to_string());
        }
        if let Some(c) = p.libtest.captures(line) {
            out.tests.insert(c[1].to_string());
        }

        // libtest ends a run with a `failures:` block listing bare test paths.
        if line == "failures:" {
            in_failures_block = true;
            continue;
        }
        if in_failures_block {
            if line.is_empty() || line.starts_with("test result:") {
                in_failures_block = false;
            } else if p.test_path.is_match(line) {
                out.tests.insert(line.clone());
            }
        }

        if let Some(c) = p.panic.captures(line) {
            let mut signature = c[1].to_string();
            let context: Vec<&str> = lines
                .iter()
                .skip(i + 1)
                .take(SIGNATURE_CONTEXT_LINES)
                .map(String::as_str)
                .take_while(|l| !l.is_empty() && !l.starts_with("note: run with"))
                .collect();
            if !context.is_empty() {
                signature.push_str(" | ");
                signature.push_str(&truncate_chars(&context.join(" "), SIGNATURE_CONTEXT_CHARS));
            }
            out.signatures.insert(signature);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::extract;

    #[test]
    fn reads_nextest_failure_lines() {
        let log = "\
\x1b[31;1m        FAIL\x1b[0m [   0.444s] ( 2966/13041) codewhale-tui commands::tests::dispatch
        PASS [   0.090s] ( 2967/13041) codewhale-tui commands::tests::other
     SIGABRT [   0.169s] ( 5/11) codewhale-tui commands::tests::overflowed";
        let got = extract(log);
        assert!(got.tests.contains("commands::tests::dispatch"));
        assert!(got.tests.contains("commands::tests::overflowed"));
        assert!(
            !got.tests.contains("commands::tests::other"),
            "a passing test must not be reported as a failure: {:?}",
            got.tests
        );
    }

    #[test]
    fn reads_libtest_failure_lines_and_the_failures_block() {
        let log = "\
running 1 test
test project_context::tests::merge ... FAILED

failures:
    project_context::tests::merge

test result: FAILED. 0 passed; 1 failed";
        let got = extract(log);
        assert_eq!(got.tests.len(), 1, "{:?}", got.tests);
        assert!(got.tests.contains("project_context::tests::merge"));
    }

    #[test]
    fn a_panic_signature_survives_a_different_temp_dir_and_thread_id() {
        let mine = "\
thread 'project_context::tests::merge' (193399) panicked at crates/tui/src/project_context.rs:1827:9:
assertion `left == right` failed
  left: Some(\"/private/var/folders/df/djsx/T/.tmpfAJVKt/AGENTS.md\")
 right: Some(\"/var/folders/df/djsx/T/.tmpfAJVKt/AGENTS.md\")";
        let theirs = "\
thread 'project_context::tests::merge' (44540994) panicked at crates/tui/src/project_context.rs:1827:9:
assertion `left == right` failed
  left: Some(\"/private/var/folders/rr/74bm/T/.tmpE08cKR/AGENTS.md\")
 right: Some(\"/var/folders/rr/74bm/T/.tmpE08cKR/AGENTS.md\")";
        assert_eq!(extract(mine).signatures, extract(theirs).signatures);
    }

    #[test]
    fn a_panic_at_a_different_line_is_a_different_signature() {
        let a = "thread 'a' panicked at src/x.rs:10:1:\nassertion failed: cond";
        let b = "thread 'a' panicked at src/x.rs:11:1:\nassertion failed: cond";
        assert_ne!(extract(a).signatures, extract(b).signatures);
    }

    #[test]
    fn the_same_test_failing_two_different_ways_is_two_signatures() {
        let log = "\
thread 'a' panicked at src/x.rs:10:1:
left: None
thread 'a' panicked at src/x.rs:99:1:
index out of bounds";
        let got = extract(log);
        assert_eq!(got.signatures.len(), 2, "{:?}", got.signatures);
    }

    #[test]
    fn a_leaked_test_is_not_a_failed_test() {
        // Caught on a real Windows job: nextest marks a test that passed but
        // left a handle behind as LEAK, which does not fail the run. Treating
        // it as a failure reported twelve failures where there were eleven.
        let log = "        LEAK [   0.247s] (10966/12749) codewhale-tui tui::ui::tests::launcher";
        assert!(extract(log).is_empty(), "{:?}", extract(log));
    }

    #[test]
    fn a_very_wide_panic_message_is_truncated() {
        // A panic inside a terminal-rendering test prints an entire frame.
        let wide = "x".repeat(5_000);
        let log = format!("thread 'a' panicked at src/x.rs:1:1:\n{wide}");
        let sig = extract(&log).signatures.into_iter().next().unwrap();
        assert!(
            sig.chars().count() < 300,
            "signature was {} chars",
            sig.chars().count()
        );
        assert!(sig.starts_with("src/x.rs:1:1 | "), "{sig}");
    }

    #[test]
    fn truncation_does_not_split_a_multibyte_character() {
        let log = format!("thread 'a' panicked at src/x.rs:1:1:\n{}", "字".repeat(500));
        let sig = extract(&log).signatures.into_iter().next().unwrap();
        assert!(sig.ends_with('…'), "{sig}");
    }

    #[test]
    fn a_clean_log_reports_nothing() {
        let log = "\
        PASS [   0.107s] ( 1/2) crate a::b
        PASS [   0.098s] ( 2/2) crate a::c
     Summary [   0.282s] 2 tests run: 2 passed, 0 failed";
        assert!(extract(log).is_empty());
    }
}
