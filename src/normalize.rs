//! Strip the parts of a CI log that differ between two runs of the same failure.
//!
//! Two runs of an identical failure never produce byte-identical logs: the
//! runner stamps every line with a timestamp, temporary directories get a fresh
//! random suffix, thread ids and durations change, and macOS resolves `/var`
//! through a symlink so the same path prints two ways. Comparing raw logs
//! therefore reports every line as different, which is useless. Everything
//! removed here is noise that carries no information about *what* failed.

use regex::Regex;
use std::sync::OnceLock;

struct Patterns {
    runner_timestamp: Regex,
    ansi: Regex,
    thread_id: Regex,
    duration: Regex,
    progress: Regex,
    finished_in: Regex,
    runner_workspace: Regex,
    unix_temp: Regex,
    windows_temp: Regex,
    hex_address: Regex,
}

fn patterns() -> &'static Patterns {
    static PATTERNS: OnceLock<Patterns> = OnceLock::new();
    PATTERNS.get_or_init(|| Patterns {
        // GitHub Actions prefixes every raw log line with an RFC 3339 stamp.
        runner_timestamp: Regex::new(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d+Z ").unwrap(),
        ansi: Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").unwrap(),
        // `thread 'name' (161254) panicked at ...`
        thread_id: Regex::new(r"(thread '[^']*') \(\d+\)").unwrap(),
        // nextest prints `[   0.444s]` before the test name.
        duration: Regex::new(r"\[\s*\d+\.\d+s\]").unwrap(),
        // nextest prints `( 2966/13041)` after the duration.
        progress: Regex::new(r"\(\s*\d+/\d+\)").unwrap(),
        // libtest prints `finished in 0.43s`.
        finished_in: Regex::new(r"finished in \d+\.\d+s").unwrap(),
        // Actions checks a repository out at `<work>/<repo>/<repo>`, and test
        // frameworks that print absolute paths carry that prefix into the log.
        // It says nothing about the failure, and dropping it makes a path read
        // the same as the one `cargo` prints relative to the repository root.
        runner_workspace: Regex::new(
            r"(?i)(?:/home/runner/work|/users/runner/work|[a-z]:[\\/]a)[\\/][^\\/\s]+[\\/][^\\/\s]+[\\/]",
        )
        .unwrap(),
        // macOS `TMPDIR` lives under `/var/folders`, which is a symlink to
        // `/private/var/folders`, so the same directory prints both ways.
        unix_temp: Regex::new(
            r"(?:/private)?(?:/var/folders/[^\s\)\]\}'\x22]*|/tmp/[^\s\)\]\}'\x22]*)",
        )
        .unwrap(),
        windows_temp: Regex::new(
            r"(?i)[A-Z]:\\+Users\\+[^\\]+\\+AppData\\+Local\\+Temp\\+[^\s\)\]\}'\x22]*",
        )
        .unwrap(),
        hex_address: Regex::new(r"0x[0-9a-fA-F]{4,}").unwrap(),
    })
}

/// Remove run-to-run noise from a single log line.
pub fn normalize_line(line: &str) -> String {
    let p = patterns();
    let line = line.trim_end_matches(['\r', '\n']);
    let line = p.runner_timestamp.replace(line, "");
    let line = p.ansi.replace_all(&line, "");
    let line = p.thread_id.replace_all(&line, "$1");
    let line = p.duration.replace_all(&line, "");
    let line = p.progress.replace_all(&line, "");
    let line = p.finished_in.replace_all(&line, "finished");
    let line = p.runner_workspace.replace_all(&line, "");
    let line = p.unix_temp.replace_all(&line, "<TMP>");
    let line = p.windows_temp.replace_all(&line, "<TMP>");
    let line = p.hex_address.replace_all(&line, "<ADDR>");
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::normalize_line;

    #[test]
    fn strips_the_runner_timestamp() {
        let got = normalize_line("2026-08-20T05:51:59.6057230Z     test result: FAILED.");
        assert_eq!(got, "test result: FAILED.");
    }

    #[test]
    fn strips_ansi_colour() {
        let got = normalize_line("\x1b[31;1m        FAIL\x1b[0m codewhale-tui commands::tests::a");
        assert_eq!(got, "FAIL codewhale-tui commands::tests::a");
    }

    #[test]
    fn keeps_the_thread_name_but_drops_its_id() {
        let a = normalize_line("thread 'commands::tests::a' (161254) panicked at src/lib.rs:1:1:");
        let b =
            normalize_line("thread 'commands::tests::a' (44562185) panicked at src/lib.rs:1:1:");
        assert_eq!(a, b);
        assert!(
            a.contains("commands::tests::a"),
            "thread name must survive: {a}"
        );
    }

    #[test]
    fn collapses_the_two_spellings_of_a_macos_temp_dir() {
        // The same directory, printed on either side of the /var symlink.
        let a =
            normalize_line("left: Some(\"/private/var/folders/rr/74bm/T/.tmpE08cKR/AGENTS.md\")");
        let b = normalize_line("left: Some(\"/var/folders/df/djsx/T/.tmpfAJVKt/AGENTS.md\")");
        assert_eq!(a, b);
    }

    #[test]
    fn collapses_a_windows_temp_dir() {
        let a = normalize_line(r"opened C:\Users\RUNNER~1\AppData\Local\Temp\.tmpAAAA\x.toml");
        let b = normalize_line(r"opened C:\Users\runneradmin\AppData\Local\Temp\.tmpBBBB\x.toml");
        assert_eq!(a, b);
    }

    #[test]
    fn drops_nextest_timing_and_progress() {
        let a = normalize_line("        FAIL [   0.444s] ( 2966/13041) crate test::a");
        let b = normalize_line("        FAIL [  12.001s] (   7/9) crate test::a");
        assert_eq!(a, b);
        assert_eq!(a, "FAIL crate test::a");
    }

    #[test]
    fn keeps_the_file_and_line_that_identify_the_failure() {
        let got = normalize_line(
            "2026-08-20T05:51:59.6057230Z     thread 'a' (12) panicked at crates/tui/src/commands/mod.rs:1570:9:",
        );
        assert_eq!(
            got,
            "thread 'a' panicked at crates/tui/src/commands/mod.rs:1570:9:"
        );
    }

    #[test]
    fn drops_the_runner_checkout_prefix() {
        // node:test reports an absolute path; cargo reports a relative one.
        // The same file should read the same way either side of that.
        let got = normalize_line(
            "location: '/home/runner/work/CodeWhale/CodeWhale/crates/tui/tests/client.test.mjs:355:1'",
        );
        assert_eq!(got, "location: 'crates/tui/tests/client.test.mjs:355:1'");
    }

    #[test]
    fn drops_the_runner_checkout_prefix_on_macos_and_windows() {
        let mac = normalize_line("/Users/runner/work/repo/repo/crates/a/src/x.rs:1:1");
        assert_eq!(mac, "crates/a/src/x.rs:1:1");
        let win = normalize_line(r"D:\a\repo\repo\crates\a\src\x.rs:1:1");
        assert_eq!(win, r"crates\a\src\x.rs:1:1");
    }

    #[test]
    fn different_failures_do_not_collapse_into_each_other() {
        // The guard against over-normalising: two genuinely different panics
        // must stay different after everything above has been stripped.
        let a = normalize_line("thread 'a' (1) panicked at src/x.rs:10:1: left: None");
        let b = normalize_line("thread 'a' (1) panicked at src/x.rs:11:1: left: None");
        assert_ne!(a, b);
    }
}
