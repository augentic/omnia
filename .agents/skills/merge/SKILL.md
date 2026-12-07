---
name: merge
description: >-
  Push the thread's pending work to its open pull request in an augentic Rust
  repository, or open a ready-for-review PR on first submission.
  Use only when the maintainer invokes /merge or Merge Change, not when reviewing
  code or editing this skill.
disable-model-invocation: true
metadata:
  delta-action: land
---

# Submit or update a PR for an augentic Rust repository

`/merge` submits this thread's pending work. It authorizes committing that work,
pushing its topic branch to the verified `origin`, and opening a PR for review
on first submission. A maintainer can explicitly narrow the scope. Leave unrelated
checkout edits out; ask if you cannot distinguish them from the thread's work.
Review and merge are maintainer actions.

## Identify the repository and PR base

1. Work in the named checkout. Confirm it contains a Rust crate or workspace
   (`Cargo.toml` need not be at the root); stop if it does not. Read the applicable agent,
   contribution, release and security instructions where present. Use this
   repository's conventions for tests, generated files and release notes.
2. Inspect `git remote get-url --all origin` and `git remote get-url --push --all origin`.
   All fetch and push URLs must name the **same** `github.com/augentic/<name>`
   repository. HTTPS and SSH spellings may differ. Stop on a missing `origin`,
   filesystem path, other owner or host, or mismatched repository; never publish
   to Delta's `local` remote. Set `$repo` to `github.com/augentic/<name>` from
   those URLs, not from the checkout directory or `gh`'s implicit repository.
3. Check `gh auth status --hostname github.com`, then
   `gh repo view "$repo" --json nameWithOwner,defaultBranchRef`. Confirm the
   returned owner and name match `origin`. For normal changes, set `$base` to
   the documented PR base, or `defaultBranchRef.name` if none is specified.
4. For a backport, set `$base` to the **existing** maintenance branch the
   maintainer requested. Respect repository restrictions, including whether
   security fixes may be backported. If the line is unclear, ask rather than
   guessing from a version or falling back to the default branch. If the fix
   applies to both lines, prefer an upstream fix first and a separate PR per
   requested release line.

A release line is a PR base, never the push destination. Do not cut a release
branch, bump a version for release, tag, publish or dispatch a workflow.

## Find the thread's PR before choosing a branch

Use the maintainer's explicit PR URL or number first. Otherwise use the PR
reported as submitted by the parent thread or one of its Merge subthreads.
The association is with the **thread, not the topic**: if it has one open
PR for this repository and base, push subsequent thread work there even
when the subject changes. Do not open a second PR or ask for a change name.

If the handoff isn't in context, use `delta-threads` to read previous Merge
subthreads. A new Merge subthread can start on the default branch after publication.
If only the published branch is known, use
`gh pr list --repo "$repo" --head "$branch" --state all`. A similar title,
file list, or PR merely discussed in the thread is not evidence of a handoff.

Read the candidate from GitHub:

```sh
gh pr view "$pr" --repo "$repo" \
  --json number,url,state,isDraft,isCrossRepository,baseRefName,headRefName,headRefOid
```

For an update, verify the URL belongs to `$repo`, the PR is open, the head
is in the same repository, and the base is `$base`. Record the number,
`isDraft`, `headRefName` (`$branch`) and `headRefOid`. A ready PR stays ready;
a PR a maintainer left in draft stays draft. If several open PRs match, the
known PR is closed or mismatched, or a retry cannot be traced, ask rather
than guessing. Create a PR only on first submission or explicit instruction.

## Prepare the topic branch

1. Fetch `$base` into its tracking ref, even in a single-branch clone. Stop if
   the fetch fails:

   ```sh
   git fetch origin "+refs/heads/$base:refs/remotes/origin/$base"
   ```

2. Inspect the index, working tree and untracked files. **Capture uncommitted
   work at the current `HEAD` before changing bases.** If all edits belong to
   the submission, use `git switch -c <topic>` there or keep the existing topic
   branch. If edits are mixed, start the topic in a separate clean worktree at
   `HEAD` and copy only the thread's pending hunks and new files. Leave the original index
   and working tree untouched.
   Stage and inspect the intended change for secrets. Follow the repository's
   commit-title convention and use a real-name DCO sign-off and signature
   (`GIT_EDITOR=true git commit -s -S -m "$title"`).
   For already committed work, use the existing commits instead.
3. Never push to `$base`, the default branch, `release-*`, or another protected
   or long-lived branch. Prepare the candidate for the selected path:
   - **Existing PR:** run `git fetch origin "+refs/heads/$branch:refs/remotes/origin/$branch"`.
     Start from that remote tip in a clean worktree; confirm it matches the PR's
     `headRefOid`. Apply only the thread edits still missing there, preserving
     commits and edits added by reviewers or collaborators. Do not replace whole
     files from a stale parent checkout or rebase the published branch. If the
     change is already present, return the verified PR URL without pushing.
   - **New PR, same line:** use a dedicated topic branch for the thread's unpublished
     commits. From the clean topic, rebase with `GIT_EDITOR=true git rebase -S "origin/$base"`.
   - **New backport or mixed history:** start a fresh `$branch` at `origin/$base`
     (`git switch --no-track -c "$branch" "origin/$base"` in a clean worktree).
     Replay only the named commits, oldest first, with
     `GIT_EDITOR=true git cherry-pick -x -s -S <commit>`. Never rebase or merge
     the development line onto a release line.

   Stop if the intended resolution of a conflict is unclear.
4. Inspect the commits and diff you are about to publish. Use the fetched PR
   head as `$start` for an update, or `origin/$base` for a new PR. Check
   `git log --show-signature "$start..HEAD"` and `git diff "$start...HEAD"`:
   every new commit must be signed and signed off, and the diff must match
   the submission scope. Report checks already run, including if none ran.
   Do not repeat passing checks just to submit; stop if a check required for
   requesting review is unmet.

## Push and verify the handoff

1. For an update, recheck the same PR before pushing. If it closed, changed
   base or head, or advanced during preparation, stop and reassess. Require
   `git merge-base --is-ancestor "$start" HEAD`. For a new PR, verify the
   proposed topic name is unused on `origin`. Push only the topic branch:

   ```sh
   git push --set-upstream origin "HEAD:refs/heads/$branch"
   ```

   Never force-push. If a concurrent update rejects the push, fetch and compare
   again; do not create another PR to get around it.

2. **Existing PR:** the push itself updates the PR. Do not run `gh pr create`,
   retarget it, or change its draft status. **New PR only:** open it ready for review.
   Summarize the change and checks, link the issue when applicable, and for a
   backport identify the release line and source PR or commit.

   ```sh
   gh pr create --repo "$repo" --base "$base" --head "$branch" \
     --title "$title" --body "$body"
   ```

3. Read back the original PR number (or the URL just created) with `gh pr view`
   as above. Verify the PR is open, with the intended base, topic branch and
   pushed `HEAD` SHA. A new PR must have `isDraft: false`; an update must retain its prior
   `isDraft` value. Report any discrepancy rather than undoing a maintainer's
   change. Return the URL and `head → base`. Do not wait for remote CI, enable
   auto-merge or merge the PR.
