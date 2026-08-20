# ci-blame

You open a pull request against a busy repository and a required check goes red.
Before you can do anything useful you have to answer one question: did your
branch break this, or was it already broken on the branch you are merging into?

That question is annoying to answer by hand. A `pull_request` build runs the
merge of your branch with the base branch's *current* tip, so "it passes on my
machine" and even "it passes on the commit I branched from" prove nothing. You
end up opening two logs side by side and reading thousands of lines, and the two
logs never match textually even when they describe the identical failure —
different timestamps, different temp directories, different thread ids.

`ci-blame` does that reading for you.

```console
$ ci-blame Hmbown/CodeWhale 5520
=== Test (windows-latest) ===
  Already failing on the base branch: 11 test(s) and 11 failure signature(s),
  with nothing failing here that is not also failing there.
```

That output is something you can paste into the pull request instead of arguing
from "I didn't touch that file".

## Install

```console
cargo install ci-blame
```

Requires the [GitHub CLI](https://cli.github.com). `ci-blame` shells out to
`gh api`, so it uses whatever authentication you already have and works against
GitHub Enterprise wherever `gh` does.

## Use

```console
ci-blame <owner/repo> <pr-number>
```

It finds the checks currently failing on the pull request's head commit, finds
the same job on the base branch, and compares them. If a check is failing here
but not there, it says so and names what is new.

The base branch is judged as it stood when your build ran, not as it stands
now. A `pull_request` build tests the merge of your branch with the base tip at
the moment the build was created, so a base branch that was broken then and
fixed a minute later is the entire reason your check is red — and asking
whether the base is broken *now* answers the wrong question. If the base has
been fixed since, it says that too, because then all you need is a re-run.

The base branch does not always have an answer, and when it doesn't you get
told that rather than a guess. A job that was gated off by a change filter
reports `success` without having run anything, and treating that as a green
base is how you end up being blamed for something you didn't do. So there are
four outcomes, not two: the base failed the same way, the base ran and passed,
the base has the job but it didn't do any work, or the base has no such job.

Two logs already on disk work too, which is handy when the runs you care about
are not the latest ones:

```console
ci-blame --head-log mine.log --base-log base.log
```

## What it compares

Two things, because they answer different questions.

**Failing test names** answer "did the same tests fail on both sides?". That is
the readable summary, but it is coarse: the same test can fail on your branch
and on the base branch for completely unrelated reasons.

**Failure signatures** — where a failure came from plus the start of its
message — answer "did they fail the *same way*?". A branch whose test names all
match the base but whose signatures do not is still guilty, and this is the
case a name-only comparison quietly gets wrong.

Signatures come from panics, from TAP failures (`node --test` and friends),
and from compiler and lint diagnostics. That last one matters more than it
sounds: a job that dies on `error[E0432]` has no failing test names at all, so
reading only tests would find nothing in it and call the branch green.

Before comparing, both logs have the run-to-run noise stripped: runner
timestamps, ANSI colour, thread ids, durations, hex addresses, and temporary
directories — including the two spellings macOS gives the same path on either
side of the `/var` symlink.

## Limits

- Test names are read in `cargo test`, `cargo nextest` and TAP formats. Other
  runners fall back to signatures only, which still works for anything that
  panics or reports a diagnostic but will not list test names.
- nextest's `LEAK` status is not treated as a failure, matching nextest's own
  default, since it marks a test that passed but left a handle behind.
- "Didn't do any work" is decided by counting skipped steps, and a job that
  skips more than half of them is not counted as a pass. A job that ran its
  setup but skipped only the test step is below that line and will be read as
  a pass, which is wrong; nothing in the API distinguishes a test step from
  any other.
- One run of the base branch is consulted: the most recent one that both
  predates your build and contains the job, whatever it says. If the base is
  intermittently red, compare specific logs with `--head-log` and `--base-log`.
- Every check costs a handful of API calls and, when both sides failed, two
  job logs — which run to megabytes. A pull request with five red checks takes
  the better part of a minute.
- A base branch with nothing failing in it is reported as such. That is not
  evidence your branch is at fault, only that you cannot hide behind the base.

## License

MIT or Apache-2.0, at your option.
