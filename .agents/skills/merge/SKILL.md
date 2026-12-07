---
name: merge
description: >-
  Submit the named Omnia change as a draft pull request to main or an existing
  release line. Use only when the maintainer invokes /merge or Merge Change,
  not when reviewing code or editing this skill.
disable-model-invocation: true
metadata:
  delta-action: land
---

# Submit a draft PR to Omnia

Invoking this skill for a named change authorizes committing that change,
pushing its topic branch to `origin`, and opening a draft PR on `augentic/omnia`.
If the scope is unclear, ask before publishing. The draft PR is the handoff:
maintainer review and merge happen on GitHub, outside this skill.

## Choose the PR base

- **Normal change:** use `main`, per `CONTRIBUTING.md`.
- **Release patch:** use the existing `release-X.Y.Z` line the maintainer wants
  to patch. If the line is unclear, ask; do not guess from the latest tag or
  silently fall back to `main`. For example, the fix for `0.38.1` went into
  `release-0.38.0` via [PR #455](https://github.com/augentic/omnia/pull/455).
- If the fix applies to `main` too, prefer a `main` PR first and a separate
  backport PR per requested line. Link the original PR and cherry-pick only
  its fix (`git cherry-pick -x -s -S <commit>`), adapting it if needed. A
  release-only fix can start on the release line. Never merge `main` wholesale
  into a release line. Until 1.0, security fixes go to `main` only, per `README.md`.

The release line is a PR **base**, never the push destination. Do not cut a
release branch, bump the workspace patch version, tag, publish, or dispatch a
workflow. After the fix merges, **Create Patch** and **Publish Release** are
separate maintainer actions on that same line (`.github/workflows/patch.yaml`
and `.github/workflows/publish.yaml`).

## Prepare the topic branch

1. Inspect `git remote -v`: both fetch and push URLs for `origin` must identify
   `github.com/augentic/omnia`. Never publish to `local`. Confirm `gh` is
   authenticated to `github.com`. Fetch the chosen `$base` with
   `git fetch origin "$base"`; stop if it does not exist.
2. Inspect status and the staged and unstaged changes. Choose a fresh descriptive
   `$branch` (e.g. `fix/blobstore-put` or `backport/0.38/blobstore-put`), never
   `main` or `release-*`. Start it with `git switch --no-track -c "$branch" "origin/$base"`.
   Bring across only the named edits or commits. Reuse a topic branch only if
   it already targets this line; rebase unpublished work onto `origin/$base`.
   Do not rebase a `main`-based feature branch onto a release line. Preserve
   unrelated work and stop on ambiguous conflicts.
3. Follow `CONTRIBUTING.md` and `AGENTS.md` for tests, release notes and generated
   files. Stage only the intended hunks, check the staged diff for secrets, and
   use a conventional commit title, real-name DCO sign-off and cryptographic
   signature (`GIT_EDITOR=true git commit -s -S -m "fix: …"`). Check these on
   every commit in `origin/$base..HEAD`. Do not bypass signing.
4. Run `make ci` on the proposed change and any applicable WIT or docs checks.
   If verification fails or cannot run, stop and report the blocker and which
   checks ran. Inspect `git log --oneline "origin/$base..HEAD"` and
   `git diff "origin/$base...HEAD"` before pushing: only the named change belongs
   in the PR, especially for a backport.

## Push, open the draft, and stop

1. Check for an open PR from the topic branch before pushing:

   ```sh
   gh pr list --repo augentic/omnia --head "$branch" --state open \
     --json number,url,title,isDraft,isCrossRepository,baseRefName
   ```

   On a retry, reuse the matching draft. If the branch belongs to other work,
   or its PR targets another base or is already ready for review, stop rather
   than overwrite it, retarget it or change its review state.
2. Push only the topic branch. Never force-push or push directly to a base.

   ```sh
   git push --set-upstream origin "HEAD:refs/heads/$branch"
   ```

3. Give the PR a concise summary and the checks run. Link the issue with
   `Closes #<n>` or `Part of #<n>` when applicable. For a backport, identify
   the release line and source PR or commit. Open the draft explicitly, or
   update the matching draft rather than creating another:

   ```sh
   gh pr create --draft --repo augentic/omnia --base "$base" --head "$branch" \
     --title "$title" --body "$body"
   ```

4. Read back `gh pr view <number> --repo augentic/omnia --json
   url,state,isDraft,baseRefName,headRefName,headRefOid`. Confirm it is open and
   draft, with the intended base, topic branch and local `HEAD` SHA. Return the
   URL, `head → base` and local checks. Do not wait for remote CI, mark the PR
   ready, enable auto-merge or merge it.
