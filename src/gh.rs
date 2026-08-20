//! Everything that talks to GitHub, by shelling out to the `gh` CLI.
//!
//! Using `gh` rather than an HTTP client is deliberate: it means this tool has
//! no opinion about how you authenticate, no token to store, and it works
//! against GitHub Enterprise the moment `gh` does.

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::process::Command;

/// A GitHub Actions job, identified well enough to fetch its log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub id: u64,
    pub name: String,
    /// The workflow run it belongs to, needed to date it.
    pub run_id: u64,
}

#[derive(Debug, Deserialize)]
struct PullRequest {
    head: Commitish,
    base: BaseRef,
}

#[derive(Debug, Deserialize)]
struct Commitish {
    sha: String,
}

#[derive(Debug, Deserialize)]
struct BaseRef {
    #[serde(rename = "ref")]
    name: String,
}

#[derive(Debug, Deserialize)]
struct CheckRunPage {
    check_runs: Vec<CheckRun>,
}

#[derive(Debug, Deserialize)]
struct CheckRun {
    name: String,
    conclusion: Option<String>,
    started_at: Option<String>,
    details_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RunPage {
    workflow_runs: Vec<WorkflowRun>,
}

#[derive(Debug, Deserialize)]
struct WorkflowRun {
    id: u64,
    status: String,
    created_at: String,
}

#[derive(Debug, Deserialize)]
struct RunDetail {
    created_at: String,
    workflow_id: u64,
}

/// Where a failing job's own run sits: which workflow, and when it merged the
/// base branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunContext {
    pub workflow_id: u64,
    pub created_at: String,
}

#[derive(Debug, Deserialize)]
struct JobPage {
    jobs: Vec<ApiJob>,
}

#[derive(Debug, Deserialize)]
struct ApiJob {
    id: u64,
    name: String,
    conclusion: Option<String>,
    #[serde(default)]
    steps: Vec<ApiStep>,
}

#[derive(Debug, Deserialize)]
struct ApiStep {
    conclusion: Option<String>,
}

/// What the base branch has to say about one job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BaseJob {
    /// It failed there too, so its log is worth comparing against.
    Failed(Job),
    /// It ran there and passed.
    Passed,
    /// It is in the run but says nothing either way. A job gated off by an
    /// `if:` still reports a conclusion, and a job whose steps were all
    /// skipped still reports `success` -- neither ran the tests.
    NoEvidence(String),
    /// No finished run of the branch has a job by this name.
    Absent,
}

/// The share of skipped steps above which a `success` is not a real pass.
///
/// A gated job is not subtle about it. Measured on one repository's own runs:
/// the job it skips for documentation-only changes skipped 17 of 20 steps and
/// still reported success in six seconds, while the same workflow's macOS job
/// on a real run skipped 6 of 23 and took fifty-two minutes. Plenty of steps
/// are conditional on the platform, so the line has to sit well above zero;
/// 26% against 85% leaves it room either side.
const SKIPPED_STEP_MAJORITY: f64 = 0.5;

fn gh(args: &[&str]) -> Result<String> {
    let out = Command::new("gh")
        .args(args)
        .output()
        .context("could not run `gh`; install the GitHub CLI and run `gh auth login`")?;
    if !out.status.success() {
        bail!(
            "gh {} failed:\n{}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn gh_json<T: for<'de> Deserialize<'de>>(path: &str) -> Result<T> {
    let body = gh(&["api", path])?;
    serde_json::from_str(&body).with_context(|| format!("unexpected response shape from {path}"))
}

/// The head commit and base branch of a pull request.
pub fn pull_request(repo: &str, number: u64) -> Result<(String, String)> {
    let pr: PullRequest = gh_json(&format!("repos/{repo}/pulls/{number}"))?;
    Ok((pr.head.sha, pr.base.name))
}

/// Jobs that failed for a commit, one entry per check name.
///
/// A commit accumulates check runs across re-runs, and the stale ones stay in
/// the API response. Keeping only the most recently started run per name is
/// what stops a failure that has since been fixed from being reported as live.
pub fn failed_jobs_for_commit(repo: &str, sha: &str) -> Result<Vec<Job>> {
    let page: CheckRunPage = gh_json(&format!(
        "repos/{repo}/commits/{sha}/check-runs?per_page=100"
    ))?;

    let mut latest: std::collections::BTreeMap<String, CheckRun> = Default::default();
    for run in page.check_runs {
        let keep = match latest.get(&run.name) {
            Some(seen) => run.started_at > seen.started_at,
            None => true,
        };
        if keep {
            latest.insert(run.name.clone(), run);
        }
    }

    Ok(latest
        .into_values()
        .filter(|r| r.conclusion.as_deref() == Some("failure"))
        .filter_map(|r| {
            let (run_id, id) = ids_from_details_url(r.details_url.as_deref()?)?;
            Some(Job {
                id,
                name: r.name,
                run_id,
            })
        })
        .collect())
}

/// A GitHub Actions check run points at `/actions/runs/<run>/job/<job>`.
///
/// Checks from anywhere else point somewhere with no run and no log behind it.
fn ids_from_details_url(url: &str) -> Option<(u64, u64)> {
    let (before, after) = url.rsplit_once("/job/")?;
    let run = before.rsplit_once("/runs/")?.1;
    let job = after.split('/').next()?;
    Some((run.parse().ok()?, job.parse().ok()?))
}

/// The workflow a run belongs to, and when it was created.
///
/// The creation time is the moment a `pull_request` build merged the base
/// branch, so it is the moment the base branch has to be judged at -- not now.
pub fn run_context(repo: &str, run_id: u64) -> Result<RunContext> {
    let run: RunDetail = gh_json(&format!("repos/{repo}/actions/runs/{run_id}"))?;
    Ok(RunContext {
        workflow_id: run.workflow_id,
        created_at: run.created_at,
    })
}

/// What a finished run of `branch` says about `workflow_job`.
///
/// The first run that contains the job settles the question, whatever it says.
/// Reading on past it in search of a failure would answer with a run from days
/// ago and present it as the current state of the branch.
///
/// `as_of` restricts this to runs that already existed at that moment. A
/// `pull_request` build tests the merge of a branch with the base branch as it
/// stood when the build was created, so a base branch that was broken then and
/// fixed a minute later is the whole reason the check is red -- and asking
/// whether the base is broken *now* gets that exactly backwards. Timestamps
/// arrive as RFC 3339 in UTC, which sorts correctly as text.
pub fn base_job(
    repo: &str,
    branch: &str,
    workflow_id: u64,
    workflow_job: &str,
    as_of: Option<&str>,
) -> Result<BaseJob> {
    // Scoped to the one workflow the job belongs to. A branch's runs span every
    // workflow in the repository, and asking for all of them means opening each
    // one in turn just to discover it was never going to contain this job.
    let page: RunPage = gh_json(&format!(
        "repos/{repo}/actions/workflows/{workflow_id}/runs?branch={branch}&per_page=10{}",
        created_before(as_of)
    ))?;
    for run in page
        .workflow_runs
        .iter()
        .filter(|r| r.status == "completed")
        // Also enforced here rather than trusting the query alone: an API that
        // quietly ignored an unrecognised filter would hand back this week's
        // runs, and answering from those is worse than not answering.
        .filter(|r| as_of.is_none_or(|t| r.created_at.as_str() <= t))
    {
        let jobs: JobPage = gh_json(&format!(
            "repos/{repo}/actions/runs/{}/jobs?per_page=100",
            run.id
        ))?;
        if let Some(job) = jobs.jobs.into_iter().find(|j| j.name == workflow_job) {
            return Ok(classify(job, run.id));
        }
    }
    Ok(BaseJob::Absent)
}

/// The `created=<=<stamp>` query that limits runs to those already made.
///
/// Without it only the thirty most recent runs of the branch are visible, and
/// a pull request opened last week has none of its own era among them.
fn created_before(as_of: Option<&str>) -> String {
    match as_of {
        None => String::new(),
        Some(stamp) => format!("&created=%3C%3D{}", stamp.replace(':', "%3A")),
    }
}

fn classify(job: ApiJob, run_id: u64) -> BaseJob {
    match job.conclusion.as_deref() {
        Some("failure") => BaseJob::Failed(Job {
            id: job.id,
            name: job.name,
            run_id,
        }),
        Some("success") => {
            let total = job.steps.len();
            let skipped = job
                .steps
                .iter()
                .filter(|s| s.conclusion.as_deref() == Some("skipped"))
                .count();
            if total == 0 {
                BaseJob::NoEvidence("it reported success without running a single step".into())
            } else if skipped as f64 / total as f64 > SKIPPED_STEP_MAJORITY {
                BaseJob::NoEvidence(format!(
                    "{skipped} of its {total} steps were skipped, so it reported \
                     success without doing the work"
                ))
            } else {
                BaseJob::Passed
            }
        }
        Some(other) => BaseJob::NoEvidence(format!("it concluded `{other}`")),
        None => BaseJob::NoEvidence("it has no conclusion".into()),
    }
}

/// The raw log of one job.
pub fn job_log(repo: &str, job_id: u64) -> Result<String> {
    gh(&["api", &format!("repos/{repo}/actions/jobs/{job_id}/logs")])
}

#[cfg(test)]
mod tests {
    use super::{classify, ids_from_details_url, ApiJob, BaseJob};

    /// Build a job the way the API hands it over, so the shape is tested too.
    fn job(conclusion: &str, steps: &[&str]) -> ApiJob {
        let steps: Vec<_> = steps
            .iter()
            .map(|c| serde_json::json!({ "conclusion": c }))
            .collect();
        serde_json::from_value(serde_json::json!({
            "id": 96322093882u64,
            "name": "Test (ubuntu-latest)",
            "conclusion": conclusion,
            "steps": steps,
        }))
        .unwrap()
    }

    #[test]
    fn a_failed_job_is_worth_comparing() {
        assert!(matches!(
            classify(job("failure", &["success", "failure"]), 1),
            BaseJob::Failed(_)
        ));
    }

    #[test]
    fn a_job_that_ran_and_passed_is_a_pass() {
        let steps = ["success"; 20];
        assert_eq!(classify(job("success", &steps), 1), BaseJob::Passed);
    }

    #[test]
    fn one_skipped_optional_step_is_still_a_pass() {
        let mut steps = vec!["success"; 20];
        steps[7] = "skipped";
        assert_eq!(classify(job("success", &steps), 1), BaseJob::Passed);
    }

    #[test]
    fn a_job_gated_off_by_a_change_filter_is_not_a_pass() {
        // The real numbers from a repository that skips its test job for
        // documentation-only changes: `success`, six seconds, and the only
        // steps that ran were the runner's own setup and teardown.
        let mut steps = vec!["skipped"; 20];
        steps[0] = "success"; // Set up job
        steps[18] = "success"; // a location check that is not a test
        steps[19] = "success"; // Complete job
        match classify(job("success", &steps), 1) {
            BaseJob::NoEvidence(why) => assert!(why.contains("17 of its 20 steps"), "{why}"),
            other => panic!("a gated job must not read as a pass: {other:?}"),
        }
    }

    #[test]
    fn the_real_api_shape_of_a_gated_job_reads_as_no_evidence() {
        // The response verbatim, so a change in what the API sends shows up
        // here rather than as a confident wrong answer in the field.
        let job: ApiJob =
            serde_json::from_str(include_str!("../tests/fixtures/gated-job.json")).unwrap();
        assert_eq!(job.conclusion.as_deref(), Some("success"));
        match classify(job, 1) {
            BaseJob::NoEvidence(why) => assert!(why.contains("17 of its 20 steps"), "{why}"),
            other => panic!("expected no evidence, got {other:?}"),
        }
    }

    #[test]
    fn a_job_skipped_whole_has_no_steps_and_no_evidence() {
        // An `if:` that excludes the whole job reports this shape.
        assert!(matches!(
            classify(job("skipped", &[]), 1),
            BaseJob::NoEvidence(_)
        ));
    }

    #[test]
    fn a_cancelled_job_is_not_a_pass() {
        assert!(matches!(
            classify(job("cancelled", &["success", "success"]), 1),
            BaseJob::NoEvidence(_)
        ));
    }

    #[test]
    fn reads_the_run_and_job_ids_out_of_a_details_url() {
        let url = "https://github.com/o/r/actions/runs/32335538749/job/96324305101";
        assert_eq!(ids_from_details_url(url), Some((32335538749, 96324305101)));
    }

    #[test]
    fn a_check_that_is_not_an_actions_job_has_no_ids() {
        // Third-party checks (GitGuardian, Codecov, ...) point somewhere else
        // entirely, and there is no log for this tool to fetch.
        assert_eq!(
            ids_from_details_url("https://dashboard.gitguardian.com"),
            None
        );
    }

    #[test]
    fn the_run_query_is_unfiltered_without_a_cutoff() {
        assert_eq!(super::created_before(None), "");
    }

    #[test]
    fn the_run_query_escapes_the_cutoff() {
        // `<=` and the colons in the stamp all have to survive as query text.
        assert_eq!(
            super::created_before(Some("2026-08-15T08:00:51Z")),
            "&created=%3C%3D2026-08-15T08%3A00%3A51Z"
        );
    }

    #[test]
    fn run_timestamps_sort_as_text() {
        // What the `as_of` filter rests on: GitHub returns RFC 3339 in UTC, so
        // every stamp is the same width with the same `Z`, and text order is
        // chronological order.
        let mut stamps = [
            "2026-08-20T08:03:03Z",
            "2026-08-19T23:59:59Z",
            "2026-08-20T07:51:44Z",
        ];
        stamps.sort_unstable();
        assert_eq!(stamps[2], "2026-08-20T08:03:03Z");
        assert!("2026-08-20T07:51:44Z" <= "2026-08-20T08:03:03Z");
    }
}
