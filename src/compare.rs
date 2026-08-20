//! Turn two sets of failures into an answer.
//!
//! The question is always the same: of the things that failed on your branch,
//! which ones were already failing on the branch you are merging into?

use crate::extract::Failures;
use std::collections::BTreeSet;

/// One set difference, in both directions.
#[derive(Debug, PartialEq, Eq)]
pub struct Split {
    pub shared: BTreeSet<String>,
    pub only_head: BTreeSet<String>,
    pub only_base: BTreeSet<String>,
}

impl Split {
    fn new(head: &BTreeSet<String>, base: &BTreeSet<String>) -> Self {
        Self {
            shared: head.intersection(base).cloned().collect(),
            only_head: head.difference(base).cloned().collect(),
            only_base: base.difference(head).cloned().collect(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Nothing failed in the base log, so everything red here is new.
    BaseWasGreen,
    /// Every failure here also happens on the base branch.
    SameAsBase,
    /// Some failures happen only here.
    NewFailures,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Comparison {
    pub tests: Split,
    pub signatures: Split,
    pub verdict: Verdict,
}

pub fn compare(head: &Failures, base: &Failures) -> Comparison {
    let tests = Split::new(&head.tests, &base.tests);
    let signatures = Split::new(&head.signatures, &base.signatures);

    // A failure counts as new when it appears here and not on the base, by
    // either measure. Names alone are too coarse — the same test can fail on
    // both sides for unrelated reasons — so a new signature is enough to
    // disqualify a "same as base" answer even when the names all match.
    let verdict = if base.is_empty() {
        Verdict::BaseWasGreen
    } else if tests.only_head.is_empty() && signatures.only_head.is_empty() {
        Verdict::SameAsBase
    } else {
        Verdict::NewFailures
    };

    Comparison {
        tests,
        signatures,
        verdict,
    }
}

#[cfg(test)]
mod tests {
    use super::{compare, Verdict};
    use crate::extract::Failures;

    fn failures(tests: &[&str], signatures: &[&str]) -> Failures {
        Failures {
            tests: tests.iter().map(|s| s.to_string()).collect(),
            signatures: signatures.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn identical_failures_are_not_yours() {
        let head = failures(&["a::b"], &["src/x.rs:1:1 | boom"]);
        let base = failures(&["a::b"], &["src/x.rs:1:1 | boom"]);
        let got = compare(&head, &base);
        assert_eq!(got.verdict, Verdict::SameAsBase);
        assert!(got.tests.only_head.is_empty());
    }

    #[test]
    fn an_extra_failing_test_is_yours() {
        let head = failures(&["a::b", "a::c"], &["src/x.rs:1:1 | boom"]);
        let base = failures(&["a::b"], &["src/x.rs:1:1 | boom"]);
        let got = compare(&head, &base);
        assert_eq!(got.verdict, Verdict::NewFailures);
        assert_eq!(got.tests.only_head.iter().collect::<Vec<_>>(), vec!["a::c"]);
    }

    #[test]
    fn the_same_test_failing_a_new_way_is_still_yours() {
        // The case names alone would miss: identical failing test, different
        // panic. Without the signature check this would read as "same as base".
        let head = failures(&["a::b"], &["src/x.rs:99:1 | index out of bounds"]);
        let base = failures(&["a::b"], &["src/x.rs:1:1 | boom"]);
        let got = compare(&head, &base);
        assert!(got.tests.only_head.is_empty(), "names match on purpose");
        assert_eq!(got.verdict, Verdict::NewFailures);
    }

    #[test]
    fn a_failure_that_only_the_base_has_does_not_make_it_yours() {
        // The base is flakier than your branch. That is not your problem.
        let head = failures(&["a::b"], &[]);
        let base = failures(&["a::b", "a::flaky"], &[]);
        let got = compare(&head, &base);
        assert_eq!(got.verdict, Verdict::SameAsBase);
        assert_eq!(
            got.tests.only_base.iter().collect::<Vec<_>>(),
            vec!["a::flaky"]
        );
    }

    #[test]
    fn a_green_base_means_there_is_nothing_to_hide_behind() {
        let head = failures(&["a::b"], &[]);
        let base = failures(&[], &[]);
        assert_eq!(compare(&head, &base).verdict, Verdict::BaseWasGreen);
    }
}
