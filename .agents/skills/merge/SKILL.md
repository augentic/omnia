---
name: merge
description: >-
  Prepares and verifies a GitHub pull request for a maintainer to merge into
  its target branch. Invoke only when the user explicitly requests landing
  named work, never just for review, preparation, passing checks, or skill
  installation.
disable-model-invocation: true
metadata:
  delta-action: land
---

# Merge workflow

## Authorization and limits

Follow this repository's `AGENTS.md`, `CONTRIBUTING.md`, `GOVERNANCE.md`, and
release instructions. The maintainer's explicit request to land named work,
including invoking `/merge` for that work, authorizes committing that work,
pushing its feature branch, and opening or updating its pull request for this
session. Do not ask for that permission again. Stop if the authorization,
scope, or target is unclear.

Never merge a pull request, push directly to a protected, default, or release
branch, close a pull request, delete a branch, trigger a release, or bypass a
repository rule. The maintainer merges on GitHub under the repository's policy.
Never publish to Delta's filesystem remote `local`.

## Prepare the feature branch

1. Identify the current repository with `git rev-parse --show-toplevel`, its
   GitHub remote, and the target branch from the repository's GitHub metadata
   and contribution instructions. Confirm `gh` is authenticated. Check the
   repository's merge settings and active rules for the target branch. Never
   treat Delta's `local` remote as the GitHub source. If the repository,
   destination, or rules cannot be verified, stop rather than guess. Release
   backports and publication follow their repository's release procedure.
2. Inspect the branch, commits, index, worktree diff, and untracked files.
   Identify only the authorized work and check it for secrets before staging
   or publishing. Preserve unrelated edits and staged work. Use an isolated
   working copy if needed to stage or verify the change without those edits.
   Stop if the work cannot be separated safely.
3. Follow the repository's contribution and governance instructions. Check for
   prior issue discussion and link the issue when required. Apply its test,
   release, versioning, and documentation rules.
4. Create and switch to a new feature branch for the named work before staging
   or committing. Never commit on the target, default, `release-*`, or any
   other protected branch. A backport is also a new feature branch, whose PR
   targets the release branch. Reuse an existing branch only when it is this
   work's own feature branch with an open PR. Stage only authorized changes and
   inspect the complete staged diff. Where DCO sign-off is required, confirm
   the contributor's real-name identity and acceptance before adding it. Commit
   non-interactively with a concise subject and all required sign-offs.
   Follow any required commit-signing rule. Do not fabricate attestations,
   sign off for someone else, or disable required signing.
5. Fetch the verified target branch and record its commit SHA as the base. If
   it is not an ancestor of the feature head, rebase the clean feature branch
   onto it without rewriting a shared branch. Resolve conflicts only when the
   intended result is clear; stage only resolved paths and continue
   non-interactively. Stop if a resolution risks unrelated work. Recheck
   any required sign-offs and signatures on every outgoing commit after rebase.

## Verify the change before publishing

Use the **base commit SHA and candidate tree ID** (`git rev-parse 'HEAD^{tree}'`)
to identify the change being submitted. Keep verification and review evidence
in the thread or a linked run, outside the candidate tree.

- Read the repository's documented local CI command and any extra checks in
  `AGENTS.md`, `CONTRIBUTING.md`, its task configuration, and CI workflows.
  Require every documented pre-submission check.
- Reuse a successful run only when its record identifies the same base, exact
  candidate tree, command, and result. A pre-commit run counts only if the
  recorded tree, including intended new files, matches the final commit. A
  commit SHA from a dirty checkout does not identify the tested tree. If
  evidence is absent or stale, run the documented checks on a clean checkout
  of the candidate. A changed tree or base invalidates the evidence.
- Check prerequisites against this repository's pinned toolchain and task
  configuration. Do not silently install tools or accept trust prompts. If a
  required local check cannot run, report why and identify omissions or
  substitutions. Partial checks are diagnostic, not permission to publish.
- Read any required pre-publication review against the same base and tree.
  Record which bug or security checks actually ran, what they covered, and how
  blocking findings were resolved. If required evidence is missing or stale,
  or a blocking finding remains open, stop and name what is needed. A bot
  finishing is not a verdict. Do not invent scanner requirements, claim a
  scanner covered a language it does not analyze, or substitute this review
  for the maintainer approval required by the repository.

## Publish and verify the PR

1. Fetch the target branch again before pushing. If it moved, return to branch
   preparation and verification on the new base. Compare the complete outgoing
   commit range and proposed PR diff against that base. Stop if either includes
   work outside the named authorization, including work already on a reused
   branch. Push only the scoped feature branch to the verified GitHub remote.
   Reuse its existing open PR or create one non-interactively with a title,
   summary, applicable issue link, and checks run. Update existing PR text
   without overwriting maintainer edits. After a rebase, update a feature
   branch with `git push --force-with-lease=<branch>:<last pushed SHA>` only
   when it was created for this named work and every commit on the remote
   branch is either in the outgoing range or one this work replaced. The
   `/merge` request authorizes that update. Otherwise, including when the
   remote branch carries another collaborator's commits, stop and ask before
   any force-push.
2. Record the pushed commit SHA. Verify the PR still points to that SHA.
   Derive the checks to wait for and their expected sources from the live
   repository rules and the workflows that run for pull requests or pushes to
   the branch; do not assume names or reusable workflows copied from another
   project. A ruleset that requires no status checks does not make the
   workflow checks optional. Wait until every one reaches a final state on the
   pushed SHA, for example with `gh pr checks <number> --watch`. Bound the wait
   by the longest `timeout-minutes` in those workflows plus queue time, or 60
   minutes where none is set, and report a check still queued or pending after
   that as a blocker. Confirm each check passed on the pushed SHA and came from
   its expected source. Skipped, neutral, failing, missing, or unverifiable
   results are not passes. Scheduled audits and deployment workflows are not
   PR checks unless the repository requires them. If the head changes, verify
   the new candidate and rerun any invalidated evidence.
3. Require the maintainer approval and any other reviews, signatures, and
   status checks the repository's contribution policy and active rules require.
   Report missing approval or any other blocker. Do not dismiss reviews or
   treat a bypass as satisfying policy.

## Maintainer merge gate

Stop at the GitHub maintainer gate. For an open PR, compare the live target
branch SHA with the verified base immediately before handoff. If it differs,
report **needs update**, not ready: checks for the feature head do not prove
the change against the new base. Give the maintainer the PR URL and number,
head SHA, target branch, verified base and tree, local and remote check
results, and review status. An open PR has not merged. If GitHub already shows
it merged, verify the final commit is on the target branch and report that
result. Do not perform the merge yourself.
