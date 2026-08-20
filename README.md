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
  Already failing on the base branch: 11 test(s) and 11 panic signature(s),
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
the same job on the most recent finished run of the base branch, and compares
them. If a check is failing here but not there, it says so and names what is
new.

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

**Panic signatures** — the `file:line:col` a panic came from, plus the start of
its message — answer "did they fail the *same way*?". A branch whose test names
all match the base but whose panic signatures do not is still guilty, and this
is the case a name-only comparison quietly gets wrong.

Before comparing, both logs have the run-to-run noise stripped: runner
timestamps, ANSI colour, thread ids, durations, hex addresses, and temporary
directories — including the two spellings macOS gives the same path on either
side of the `/var` symlink.

## Limits

- Test output is read in `cargo test` and `cargo nextest` formats. Other
  runners fall back to panic signatures only, which still works for anything
  that panics but will not list test names.
- nextest's `LEAK` status is not treated as a failure, matching nextest's own
  default, since it marks a test that passed but left a handle behind.
- Only the most recent finished run of the base branch is consulted. If the
  base is intermittently red, compare specific logs with `--head-log` and
  `--base-log` instead.
- A green base branch is reported as such. It is not evidence that your branch
  is at fault, only that you cannot hide behind the base.

## License

MIT or Apache-2.0, at your option.
