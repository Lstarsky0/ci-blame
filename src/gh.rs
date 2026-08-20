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
}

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
            job_id_from_details_url(r.details_url.as_deref()?).map(|id| Job { id, name: r.name })
        })
        .collect())
}

/// A check run's `details_url` ends in `/job/<id>` for GitHub Actions.
fn job_id_from_details_url(url: &str) -> Option<u64> {
    url.rsplit_once("/job/")?.1.split('/').next()?.parse().ok()
}

/// The failing jobs of the most recent finished workflow run on `branch`.
pub fn failed_jobs_on_branch(repo: &str, branch: &str, workflow_job: &str) -> Result<Vec<Job>> {
    let page: RunPage = gh_json(&format!(
        "repos/{repo}/actions/runs?branch={branch}&per_page=30"
    ))?;
    for run in page
        .workflow_runs
        .iter()
        .filter(|r| r.status == "completed")
    {
        let jobs: JobPage = gh_json(&format!(
            "repos/{repo}/actions/runs/{}/jobs?per_page=100",
            run.id
        ))?;
        let matching: Vec<Job> = jobs
            .jobs
            .into_iter()
            .filter(|j| j.name == workflow_job)
            .filter(|j| j.conclusion.as_deref() == Some("failure"))
            .map(|j| Job {
                id: j.id,
                name: j.name,
            })
            .collect();
        if !matching.is_empty() {
            return Ok(matching);
        }
    }
    Ok(Vec::new())
}

/// The raw log of one job.
pub fn job_log(repo: &str, job_id: u64) -> Result<String> {
    gh(&["api", &format!("repos/{repo}/actions/jobs/{job_id}/logs")])
}

#[cfg(test)]
mod tests {
    use super::job_id_from_details_url;

    #[test]
    fn reads_the_job_id_out_of_a_details_url() {
        let url = "https://github.com/o/r/actions/runs/32335538749/job/96324305101";
        assert_eq!(job_id_from_details_url(url), Some(96324305101));
    }

    #[test]
    fn a_check_that_is_not_an_actions_job_has_no_job_id() {
        // Third-party checks (GitGuardian, Codecov, ...) point somewhere else
        // entirely, and there is no log for this tool to fetch.
        assert_eq!(
            job_id_from_details_url("https://dashboard.gitguardian.com"),
            None
        );
    }
}
