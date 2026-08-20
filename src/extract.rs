//! Pull the identity of each failure out of a CI log.
//!
//! Two granularities are collected, because they answer different questions.
//!
//! *Test names* answer "did the same tests fail on both sides?". They are what
//! you want in a summary, but they are coarse: the same test can fail on your
//! branch and on the base branch for unrelated reasons.
//!
//! *Failure signatures* — where a failure came from plus the start of its
//! message — answer "did they fail the same way?". An empty set difference on
//! signatures is much stronger evidence than one on names.
//!
//! Not every red job is a failed test. A job that dies on a compile error or a
//! denied lint has no test names at all, and reading nothing out of it would be
//! reported as "green" by the comparison. Compiler diagnostics are collected as
//! signatures for exactly that reason.

use crate::normalize::normalize_line;
use regex::Regex;
use std::collections::BTreeSet;
use std::sync::OnceLock;

/// What a log says about a failing run.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Failures {
    /// Names of tests reported as failing, e.g. `commands::tests::dispatch`.
    pub tests: BTreeSet<String>,
    /// Normalized failure signatures, e.g. `src/commands/mod.rs:1570:9 | left: None`.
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
    /// TAP: `not ok 15 - the test description`
    tap_not_ok: Regex,
    /// The `location: 'file.mjs:355:1'` field of a TAP failure's YAML block.
    tap_location: Regex,
    /// rustc and clippy: `error[E0432]: unresolved import` / `error: message`
    diagnostic: Regex,
    /// The ` --> src/lib.rs:1:5` that follows a diagnostic, once normalized.
    diagnostic_location: Regex,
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
        tap_not_ok: Regex::new(r"^not ok \d+ - (.+)$").unwrap(),
        tap_location: Regex::new(r"^location: '(.+)'$").unwrap(),
        diagnostic: Regex::new(r"^error(\[E\d+\])?: (.+)$").unwrap(),
        diagnostic_location: Regex::new(r"^--> (\S+:\d+:\d+)$").unwrap(),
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

/// How far past a TAP `not ok` line its YAML detail block is searched.
const TAP_BLOCK_LINES: usize = 12;

/// How far past a diagnostic its ` --> file:line:col` is searched.
const DIAGNOSTIC_LOCATION_LINES: usize = 3;

/// Error lines that restate a count rather than name a failure.
///
/// `could not compile \`x\` (lib) due to 2 previous errors` changes text every
/// time the number of errors changes, so two runs of the same broken build can
/// disagree while two runs of different broken builds can agree. The errors it
/// summarises are already collected individually.
const DERIVED_ERRORS: &[&str] = &[
    "could not compile",
    "aborting due to",
    "build failed",
    "process didn't exit successfully",
];

fn truncate_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        None => s.to_string(),
        Some((byte, _)) => format!("{}…", &s[..byte]),
    }
}

/// The identity of a TAP failure, read out of the YAML block beneath it.
///
/// The `not ok <n>` number is deliberately not part of it: it is a position in
/// the file, so inserting a test above renames every failure below it.
fn tap_signature(lines: &[String], not_ok_at: usize) -> Option<String> {
    let p = patterns();
    let end = (not_ok_at + 1 + TAP_BLOCK_LINES).min(lines.len());
    let mut location = None;
    let mut message = None;

    for i in (not_ok_at + 1)..end {
        let line = &lines[i];
        if line.starts_with("ok ") || line.starts_with("not ok ") {
            break;
        }
        if let Some(c) = p.tap_location.captures(line) {
            location = Some(c[1].to_string());
        }
        if message.is_none() {
            if let Some(rest) = line.strip_prefix("error: ") {
                // `error: |-` introduces a YAML block scalar; the message is on
                // the line after it.
                message = Some(match rest {
                    "|-" | "|" => lines.get(i + 1).cloned().unwrap_or_default(),
                    other => other.to_string(),
                });
            }
        }
    }

    match (location, message) {
        (None, None) => None,
        (loc, msg) => Some(truncate_chars(
            &[loc, msg]
                .into_iter()
                .flatten()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" | "),
            SIGNATURE_CONTEXT_CHARS,
        )),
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

        if let Some(c) = p.tap_not_ok.captures(line) {
            let name = c[1].trim();
            // A TAP directive marks a result that is not a failure: `# SKIP`
            // means the test never ran, `# TODO` that it is expected to fail.
            let directive = name.split(" # ").nth(1).map(str::to_ascii_uppercase);
            let excused = directive
                .as_deref()
                .is_some_and(|d| d.starts_with("SKIP") || d.starts_with("TODO"));
            if !excused {
                out.tests.insert(name.to_string());
                if let Some(sig) = tap_signature(&lines, i) {
                    out.signatures.insert(sig);
                }
            }
        }

        if let Some(c) = p.diagnostic.captures(line) {
            let code = c.get(1).map_or("", |m| m.as_str());
            let message = c[2].trim();
            let derived = DERIVED_ERRORS.iter().any(|d| message.starts_with(d));
            // `error: |-` heads a YAML block inside a TAP failure rather than
            // naming one; the message it introduces is read as part of that.
            let yaml_header = matches!(message, "|-" | "|");
            if !derived && !yaml_header {
                let end = (i + 1 + DIAGNOSTIC_LOCATION_LINES).min(lines.len());
                let location = (i + 1..end)
                    .find_map(|j| p.diagnostic_location.captures(&lines[j]))
                    .map(|c| c[1].to_string());
                let mut signature = String::new();
                if let Some(location) = location {
                    signature.push_str(&location);
                    signature.push_str(" | ");
                }
                signature.push_str("error");
                signature.push_str(code);
                signature.push_str(": ");
                signature.push_str(message);
                out.signatures
                    .insert(truncate_chars(&signature, SIGNATURE_CONTEXT_CHARS));
            }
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
    fn reads_a_tap_failure_and_where_it_came_from() {
        // Shape taken from a real node:test job on GitHub Actions.
        let log = "\
# Subtest: registers the full emitted Runtime vocabulary
not ok 15 - registers the full emitted Runtime vocabulary
  ---
  duration_ms: 9.653754
  location: '/home/runner/work/CodeWhale/CodeWhale/crates/tui/tests/client.test.mjs:355:1'
  failureType: 'testCodeFailure'
  error: |-
    Expected values to be strictly deep-equal:
  code: 'ERR_ASSERTION'
  ...";
        let got = extract(log);
        assert_eq!(
            got.tests.iter().collect::<Vec<_>>(),
            vec!["registers the full emitted Runtime vocabulary"]
        );
        assert_eq!(
            got.signatures.iter().collect::<Vec<_>>(),
            vec![
                "crates/tui/tests/client.test.mjs:355:1 | Expected values to be strictly deep-equal:"
            ]
        );
    }

    #[test]
    fn a_passing_tap_line_is_not_a_failure() {
        let log = "ok 14 - uses the stream predecessor cursor to detect real gaps";
        assert!(extract(log).is_empty(), "{:?}", extract(log));
    }

    #[test]
    fn a_tap_result_excused_by_a_directive_is_not_a_failure() {
        // TAP says `# TODO` marks an expected failure and `# SKIP` one that
        // never ran. Neither is something a branch broke.
        let log = "\
not ok 3 - windows path handling # TODO not implemented yet
not ok 4 - needs a display # SKIP no X server";
        assert!(extract(log).is_empty(), "{:?}", extract(log));
    }

    #[test]
    fn the_tap_result_number_is_not_part_of_the_identity() {
        // Inserting a test above this one renumbers it. If the number were part
        // of the identity, every later test would read as a brand new failure.
        let before = extract("not ok 3 - the same assertion");
        let after = extract("not ok 15 - the same assertion");
        assert_eq!(before.tests, after.tests);
    }

    #[test]
    fn reads_a_compiler_diagnostic_and_its_location() {
        // A job that dies here has no test names at all, so without this the
        // log parses as empty and the comparison calls it green.
        let log = "\
error[E0432]: unresolved import `std::collections::HashMapp`
 --> src/lib.rs:1:5
  |
1 | use std::collections::HashMapp;";
        let got = extract(log);
        assert!(got.tests.is_empty());
        assert_eq!(
            got.signatures.iter().collect::<Vec<_>>(),
            vec!["src/lib.rs:1:5 | error[E0432]: unresolved import `std::collections::HashMapp`"]
        );
    }

    #[test]
    fn reads_a_lint_denied_by_d_warnings() {
        let log = "\
error: writing `&Vec` instead of `&[_]` involves a new object
 --> src/lib.rs:1:13";
        let got = extract(log);
        assert_eq!(
            got.signatures.iter().collect::<Vec<_>>(),
            vec!["src/lib.rs:1:13 | error: writing `&Vec` instead of `&[_]` involves a new object"]
        );
    }

    #[test]
    fn an_error_count_summary_is_not_a_failure_identity() {
        // cargo restates how many errors it saw. The count moves whenever any
        // unrelated error is added or fixed, so two runs of the same broken
        // build would disagree and two different ones could agree.
        let one = extract("error: could not compile `x` (lib) due to 1 previous error");
        let two = extract("error: could not compile `x` (lib) due to 2 previous errors");
        assert!(one.is_empty(), "{:?}", one.signatures);
        assert_eq!(one.signatures, two.signatures);
    }

    #[test]
    fn a_yaml_block_header_is_not_read_as_a_diagnostic() {
        // `error: |-` inside a TAP block looks like a compiler error to a
        // line-at-a-time reader, but names nothing.
        let log = "\
not ok 1 - a test
  error: |-
    the real message";
        let got = extract(log);
        assert_eq!(
            got.signatures.iter().collect::<Vec<_>>(),
            vec!["the real message"],
            "the block header itself must not become a signature"
        );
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
