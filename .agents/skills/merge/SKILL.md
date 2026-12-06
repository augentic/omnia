---
name: merge
description: >-
  Prepares, verifies, publishes, and readies changes for squash-merging in
  augentic/omnia, stopping at the manual admin squash-merge gate. Invoke only
  when the user has explicitly requested merging or landing changes (for example
  via Merge Change or /merge), never merely for code review, branch preparation,
  running checks, or skill setup.
disable-model-invocation: true
metadata:
  delta-action: land
---

# Merge Workflow (`augentic/omnia`)

## Activation and Authorization

- An explicit invocation of this skill (such as `/merge` or choosing Merge Change) is the maintainer's authorization for the current session to create commits, push a feature branch to `origin`, and create or update a pull request on `augentic/omnia`.
- Proceed directly with the workflow below. Do **not** respond to `/merge` by asking whether the user wants to merge or re-requesting permission to commit, push, or open a pull request.
- Stop only for genuine blockers (missing Git identity or commit signing, ambiguous or unsafe conflicts, failing local or remote checks, unresolved issue/scope requirements) or upon reaching the **manual admin squash-merge gate** at the end.
- **Hard prohibitions**:
  - Never run `gh pr merge` (neither standard nor `--admin`) and never push directly to `main` or `release-*` branches.
  - Never push to a local filesystem clone remote (such as `local`); publish only to the `augentic/omnia` GitHub remote (`origin`).
  - Never force-push shared branches (`main`, `release-*`).
  - Never run `mise run wit-publish` (`mise.toml:35-37`) or `cargo xtask publish` (`xtask/src/main.rs:51-56`).

## 1. Preflight Checks

1. **Tools and auth**:
   - Confirm `git`, `gh`, `mise`, `cargo`, and `rustup` are available, `gh auth status` succeeds for `github.com`, the active stable Rust toolchain satisfies `rust-version = "1.100"` (`Cargo.toml:13`) with the `wasm32-wasip3` target (`rust-toolchain.toml:1-4`), and the `nightly` toolchain with `rustfmt` is installed.
2. **Remote and target branch**:
   - Confirm `origin` points to `augentic/omnia` (`git remote -v`).
   - Target `main` by default (`CONTRIBUTING.md:25`), or a specific `release-X.Y.Z` branch only when backporting a patch to an existing release line (`.github/workflows/patch.yaml:3-5`, `.github/workflows/publish.yaml:15-25`).
   - Inspect current repository merge settings and active branch rules on the target branch:
     ```sh
     gh repo view augentic/omnia --json defaultBranchRef,squashMergeAllowed,mergeCommitAllowed,rebaseMergeAllowed,deleteBranchOnMerge
     gh api repos/augentic/omnia/rules/branches/<target>
     ```
3. **Working tree isolation and secret check**:
   - Inspect `git --no-optional-locks status -sb` and `git diff` to identify all modified and untracked files.
   - Preserve any unrelated uncommitted work—do not discard or overwrite changes outside the requested scope.
   - Verify no secrets, tokens, `.env` files, or credentials appear in tracked or untracked paths to be staged.
4. **DCO identity and cryptographic commit signing**:
   - `CONTRIBUTING.md:30,50-98` requires a real-name `Signed-off-by: Name <email>` DCO trailer on every commit (no anonymous or pseudonymous identities).
   - `augentic/omnia`'s active `Merge` ruleset on `main` enforces `required_signatures`.
   - Verify `git config --get user.name`, `git config --get user.email`, and commit signing (`commit.gpgsign` / `user.signingkey`) before committing. Never pass `--no-gpg-sign`. If real-name identity or commit signing is missing or fails, stop and ask the user.

## 2. Branch Preparation and Conflict Resolution

1. Fetch the latest target branch from `origin`:
   ```sh
   git fetch origin <target>
   ```
2. Ensure work sits on a dedicated feature branch (`CONTRIBUTING.md:27-28`):
   - In `omnia`, work normally remains uncommitted on `main` (`AGENTS.md`). If `HEAD` is on `main` or `release-*`, create and switch to a descriptive feature branch (`git switch -c <branch-name>`) before committing so the local base branch never advances.
   - Rebase onto `origin/<target>` non-interactively:
     ```sh
     GIT_EDITOR=true git rebase origin/<target>
     ```
3. **Conflict handling preference — resolve automatically when clear**:
   - When rebasing onto `origin/<target>` produces conflicts and the intended combined result is clear from both sides, resolve the conflicts automatically while preserving unrelated changes.
   - For repository conflict files (`AGENTS.md`):
     - Source WIT (`crates/*/wit`) and derived copies/bindings (`crates/sdk/src/bindings`): resolve the authoritative WIT package first, then regenerate copies with `mise run wit-sync` (`mise.toml:23-25`, `xtask/src/main.rs:34-35,78`) and SDK bindings with `mise run bindgen` (`mise.toml:19-21`, `xtask/src/main.rs:36-37,79`).
     - `Cargo.lock` and `supply-chain/`: resolve manifest edits cleanly, regenerate lockfile/audits if needed (`make vet-regen` via `Makefile:6-13` and `mise.toml:1-2` when dependency changes require it).
     - `RELEASES.md`: keep both sides' entries under the appropriate `Unreleased` sections (`RELEASES.md:1-35`).
   - Stage resolved files and continue non-interactively with `GIT_EDITOR=true git rebase --continue`.
   - **Pause condition**: If conflict intent is ambiguous, resolving it could silently alter or drop unrelated behavior, or post-resolution checks fail, stop (`git rebase --abort` if unsafe to leave mid-rebase), explain the conflict, and wait for the user's decision.

## 3. Contribution Checklist and Commits

1. **Tests** (`CONTRIBUTING.md:35,39`, `AGENTS.md`, `docs/guides/testing-policy.md`):
   - Confirm behavioral changes are covered by appropriate unit tests or `crates/test-programs` end-to-end tests.
   - If a change is genuinely impractical to test, include an explicit note in the commit message body explaining why (`CONTRIBUTING.md:35`).
2. **WIT and release notes**:
   - If any WIT under `crates/*/wit` or `crates/plugin/wit` changed, confirm no plain `//` comments were introduced in published packages, any modified published `omnia:*` version was bumped according to the additive rules (`docs/reference/wit-packages.md:60-85`), and `mise run wit-sync` (`mise.toml:23-25`) plus `mise run bindgen` (`mise.toml:19-21`) leave zero drift.
   - If public API, configuration, or user-visible runtime behavior changed against `main`, check that `RELEASES.md` documents it under `Unreleased` (`RELEASES.md:1-4`, `AGENTS.md`).
3. **Stage and commit non-interactively**:
   - Stage only the files belonging to this change (`git add <paths>`).
   - Use a conventional commit prefix (`feat:`, `fix:`, `perf:`, `docs:`, `refactor:`, etc. per `CONTRIBUTING.md:39`), DCO sign-off (`-s` per `CONTRIBUTING.md:92-96`), and commit signing:
     ```sh
     GIT_EDITOR=true git commit -s -m "<type>: <concise summary>" -m "<details>"
     ```
   - Verify every commit ahead of `origin/<target>` (`git log origin/<target>..HEAD --show-signature`) carries both a valid signature and a `Signed-off-by:` line. Amend or rewrite feature-branch commits non-interactively (`GIT_EDITOR=true`) before pushing if either is missing.

## 4. Local Verification

1. Run the full CI gate from the repository root (`CONTRIBUTING.md:29,37`, `AGENTS.md`):
   ```sh
   make ci
   ```
   - Source: `Makefile:6-13` delegates to `mise run ci`, defined via `mise.toml:1-2` (`git::https://github.com/augentic/toolkit.git//mise/rust.toml?ref=v0.7.0`) and mirrored by `.github/workflows/ci.yaml:14-19`. This runs `fmt-check`, `lint` (`lint-host` and `lint-wasm` over `WASM32_PACKAGES` with `-D warnings`), `test` (`cargo nextest run --workspace --all-features --locked --no-tests=pass`, which includes `xtask`'s `wit-check` in `mise.toml:27-29`), `test-docs`, `docs`, `vet`, and `deny`.
   - **Never** build or run `examples` ad hoc (`cargo build --example`, `cargo build -p examples`, `cargo run --example`) as verification (`AGENTS.md`).
   - If dependency changes cause `vet` to fail on `supply-chain/` metadata, run `make vet-regen` (`Makefile:6-13`, `mise.toml:1-2`), fold the updated `supply-chain/` files into the signed DCO commit, and re-run `make ci`.
   - **Fallback if `mise` is unavailable** (`Makefile:8-11`, `AGENTS.md`): run the underlying checks directly (`cargo +nightly fmt --all --check`; `RUSTFLAGS=-Dwarnings cargo clippy --locked --workspace --all-targets --all-features -- -D warnings` plus per-feature and `--target wasm32-wasip3` passes; `RUSTFLAGS=-Dwarnings cargo nextest run --workspace --all-features --locked --no-tests=pass`; `RUSTFLAGS=-Dwarnings cargo test --doc --all-features --workspace --locked`; `RUSTDOCFLAGS=-Dwarnings cargo doc --no-deps --workspace --all-features --locked`; `cargo vet --locked`; `cargo deny --workspace check` per `mise.toml:1-2` and `.github/workflows/ci.yaml:14-19`) and explicitly report why `make ci` could not run and which checks ran instead.
2. Run conditional checks matching push/branch workflows when relevant paths changed:
   - When `crates/*/wit`, `crates/plugin/wit`, or `crates/sdk/src/bindings` changed, verify against published WIT releases (`.github/workflows/ci.yaml:23-42`, `mise.toml:31-33`, `xtask/src/main.rs:45-50`):
     ```sh
     mise run wit-verify
     ```
   - When `docs/**` changed, build the mdBook and linkcheck if `mdbook` is installed (`.github/workflows/docs.yaml:32-33`):
     ```sh
     mdbook build docs
     ```
3. Confirm `git --no-optional-locks status` shows no uncommitted changes belonging to the PR (formatting or generated files must be committed before pushing). If any verification check fails and cannot be cleanly resolved in scope, stop and report that nothing has been merged.

## 5. Publish Branch, Open/Update PR, and Verify Remote Checks

1. Push the feature branch to `origin`:
   ```sh
   git push -u origin HEAD
   ```
   If updating an existing feature branch after rebasing onto `origin/<target>`, use `git push --force-with-lease origin HEAD`.
2. Create or update the pull request against `<target>` on `augentic/omnia`:
   - Check for an existing open PR:
     ```sh
     gh pr list --repo augentic/omnia --head "<branch>" --base "<target>" --state open --json number,url,title,body
     ```
   - Include `Closes #<n>` or `Part of #<n>` in the PR description when the change resolves or contributes to an issue (`CONTRIBUTING.md:31`), plus a concise summary of changes and verification run.
   - Create (`gh pr create --repo augentic/omnia --base "<target>" --head "<branch>" --title "..." --body "..."`) or update (`gh pr edit <number> --repo augentic/omnia --title "..." --body "..."`) non-interactively. Ensure the PR is marked ready for review (not draft) unless a blocker prevents readiness.
3. Wait for **all** remote checks on the exact pushed `HEAD` commit:
   - Record `LOCAL_SHA=$(git rev-parse HEAD)`.
   - Watch checks until completion:
     ```sh
     gh pr checks <number> --repo augentic/omnia --watch
     ```
   - Verify exact head commit alignment and check conclusions:
     ```sh
     gh pr view <number> --repo augentic/omnia --json headRefOid,state,reviewDecision,mergeStateStatus,statusCheckRollup,url
     ```
   - Confirm `headRefOid` equals `LOCAL_SHA`, check runs have registered (`.github/workflows/ci.yaml:14-42` `ci / Deny`, `ci / Format`, `ci / Vet`, `ci / Clippy`, `ci / Test`, `ci / Docs`, `WIT`, plus repository `CodeQL` / quality checks), none remain `IN_PROGRESS` or `QUEUED`, and none failed or cancelled.
   - If any remote check fails, stays pending past timeout, or cannot be verified on `LOCAL_SHA`, treat that as a blocker and report failure clearly.

## 6. Manual Admin Squash-Merge Gate

- Once the branch is rebased onto `origin/<target>`, local verification passed, the PR is open/updated on `origin`, and all remote checks on `headRefOid` have passed, **stop here**.
- Do **not** run `gh pr merge`. Squash-merging into `main` (or `release-*`) requires a manual admin step on GitHub.
- Unless `gh pr view` shows `state: "MERGED"` (already merged externally), explicitly report that **the changes have not been merged yet** because the workflow stops at the manual admin squash-merge gate, and provide:
  - Pull request URL and number
  - Head branch, target branch, and verified `headRefOid`
  - Local checks run and remote check conclusions
  - Current review/merge status (`reviewDecision`, `mergeStateStatus`) so the maintainer can perform the manual squash-merge on GitHub.
