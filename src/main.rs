use anyhow::{bail, Context, Result};
use ci_blame::compare::{compare, Comparison, Verdict};
use ci_blame::extract::extract;
use ci_blame::gh;
use clap::Parser;
use std::collections::BTreeSet;
use std::path::PathBuf;

/// Decide whether a red CI check came from your branch or was already failing
/// on the branch you are merging into.
#[derive(Parser)]
#[command(version, about, long_about = None)]
struct Args {
    /// Repository as owner/name, e.g. rust-lang/rust.
    #[arg(requires = "pr")]
    repo: Option<String>,

    /// Pull request number.
    pr: Option<u64>,

    /// Compare two job logs already on disk instead of asking GitHub.
    #[arg(long, value_name = "FILE", requires = "base_log")]
    head_log: Option<PathBuf>,

    /// The base branch's log, for use with --head-log.
    #[arg(long, value_name = "FILE")]
    base_log: Option<PathBuf>,
}

fn main() -> Result<()> {
    let args = Args::parse();

    if let (Some(head), Some(base)) = (&args.head_log, &args.base_log) {
        let head = std::fs::read_to_string(head)
            .with_context(|| format!("could not read {}", head.display()))?;
        let base = std::fs::read_to_string(base)
            .with_context(|| format!("could not read {}", base.display()))?;
        report(&compare(&extract(&head), &extract(&base)), None);
        return Ok(());
    }

    let (Some(repo), Some(pr)) = (args.repo, args.pr) else {
        bail!("give a repository and a pull request number, or --head-log and --base-log");
    };

    let (head_sha, base_branch) = gh::pull_request(&repo, pr)?;
    let failing = gh::failed_jobs_for_commit(&repo, &head_sha)?;
    if failing.is_empty() {
        println!("Nothing is failing on {repo}#{pr}.");
        return Ok(());
    }

    for job in &failing {
        println!("=== {} ===", job.name);
        // Judge the base branch as it stood when this build merged it, not as
        // it stands now: a base that was broken for one minute is invisible
        // from here otherwise, and its breakage gets billed to this branch.
        let run = gh::run_context(&repo, job.run_id)?;
        match gh::base_job(
            &repo,
            &base_branch,
            run.workflow_id,
            &job.name,
            Some(&run.created_at),
        )? {
            gh::BaseJob::Failed(base_job) => {
                let head = extract(&gh::job_log(&repo, job.id)?);
                let base = extract(&gh::job_log(&repo, base_job.id)?);
                if base.is_empty() {
                    // Known red, but in a way this tool cannot name. Saying the
                    // base is green here would be the worst answer available.
                    println!(
                        "  `{}` is failing on {base_branch} as well, but nothing in its log \
                         parsed as a failure, so there is nothing to compare against.\n",
                        job.name
                    );
                    continue;
                }
                let comparison = compare(&head, &base);
                let fixed_since = comparison.verdict == Verdict::SameAsBase
                    && matches!(
                        gh::base_job(&repo, &base_branch, run.workflow_id, &job.name, None)?,
                        gh::BaseJob::Passed
                    );
                report(
                    &comparison,
                    fixed_since.then(|| {
                        format!(
                            "{base_branch} has been fixed since; re-run this check to clear it."
                        )
                    }),
                );
            }
            gh::BaseJob::Passed => println!(
                "  `{}` ran on {base_branch} and passed, so this one is yours to explain.\n",
                job.name
            ),
            gh::BaseJob::NoEvidence(why) => println!(
                "  `{}` is in the run {base_branch} was on at the time, but {why}.\n  \
                 That run says nothing either way -- compare a specific log with --base-log.\n",
                job.name
            ),
            gh::BaseJob::Absent => println!(
                "  No finished run of {base_branch} has a job called `{}`, so there is \
                 nothing to compare against.\n",
                job.name
            ),
        }
    }
    Ok(())
}

fn report(c: &Comparison, note: Option<String>) {
    match c.verdict {
        Verdict::BaseWasGreen => {
            println!("  Nothing in the base log parsed as a failure, so this one is yours.");
        }
        Verdict::SameAsBase => {
            println!(
                "  Already failing on the base branch: {} test(s) and {} failure signature(s), \
                 with nothing failing here that is not also failing there.",
                c.tests.shared.len(),
                c.signatures.shared.len()
            );
        }
        Verdict::NewFailures => {
            println!("  These failures do not happen on the base branch:");
            list("test", &c.tests.only_head);
            list("signature", &c.signatures.only_head);
        }
    }
    if !c.tests.only_base.is_empty() {
        println!(
            "  ({} failing test(s) on the base branch do not reproduce here.)",
            c.tests.only_base.len()
        );
    }
    if let Some(note) = note {
        println!("  {note}");
    }
    println!();
}

fn list(label: &str, items: &BTreeSet<String>) {
    for item in items {
        println!("    {label}: {item}");
    }
}
