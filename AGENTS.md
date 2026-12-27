# Omnia agent guide

Omnia is a Rust runtime for WASI components. Keep these dependency boundaries in both code and docs:

- Deployments depend on `omnia`, never directly on `omnia-core` or `omnia-plugin`. `omnia` owns assembly and lifecycle and re-exports the runtime SDK and `runtime!`. Its `loader` feature exposes the plugin API; `link` enables in-process guest linking and `omnia::is_host`.
- Guests depend on `omnia-sdk` for Omnia APIs and bindings. The `omnia-wasi-*` crates are host-only. In-memory defaults let the workspace build and test without external services.

## Git

Leave changes uncommitted for maintainer review. Never commit, push, open or close a PR, or delete a branch in this or a sibling checkout unless the maintainer explicitly lifts the restriction **for this session and named work**. Do not put these actions in a plan or to-do list. Approval to complete a plan is not Git authorization.

When the maintainer invokes [`/merge`](.agents/skills/merge/SKILL.md) or **Merge Changes**, that invocation is explicit authorization for this session and the change identified by the thread. Follow the runbook to commit the change, push its topic branch, open or update its PR, and address in-scope CI or review findings without asking for a second confirmation. Ask if the change or destination is unclear. This authorization does not cover merging the PR, enabling auto-merge, pushing directly to the base branch, force-pushing, or deleting branches.

Leave `RELEASES.md` to the release workflows. Describe user-visible changes, breaking changes and migration steps in the PR summary. Review generated notes on the release branch before publication.

## Issues

Read [`/define`](.agents/skills/define/SKILL.md) before creating, editing or rewriting an issue. Write for the maintainer first and the implementer second. Use the [Omnia glossary](https://github.com/augentic/omnia/blob/main/docs/glossary.md); the code-comment rules do not apply to issue text.

- An issue labelled `breaking`, `cross-repo` or `security`, or spanning more than one area, is planned locally with the maintainer, never resolved by a cloud agent alone.
- Until 1.0, file vulnerabilities as public issues labelled `security` and fix them as ordinary bugs. Use a private advisory only when the maintainer chooses to embargo the finding.
- Name any conflict files the change touches in the issue's Scope: WIT under `crates/*/wit`, `crates/sdk/src/bindings` and `Cargo.lock`.
- Require independent issue approval before `/code` claims or implements an issue. Approval label: `approved`.

Specification: the pages under `docs/reference/`, `docs/Architecture.md`, `docs/security-model.md`, `README.md`, each crate's `README.md`, and the WIT files directly under `crates/wasi-*/wit/` and `crates/plugin/wit/`.

**Planning with the maintainer:** check the issue's claims against current `main`. Correct stale claims in the body and comment on what changed and why.

**Implementing on your own:** check against `main`, but never edit the issue. For drift that leaves the fix and every **Accepted when** item intact, note it in the PR and continue. If a claim changes the fix or an acceptance item, or the proposed fix is no longer best, comment on the issue explaining why and stop without implementing.

## Verification

Work from the repository root. Install [mise](https://mise.jdx.dev/getting-started.html) separately; `make <task>` forwards to `mise run <task>`. See [`Cargo.toml`](Cargo.toml) for the minimum Rust version and [`rust-toolchain.toml`](rust-toolchain.toml) for the stable components and `wasm32-wasip3` target. Formatting needs nightly. Bump the toolkit tag in [`mise.toml`](mise.toml) and its references under `.github/workflows/` in the same PR.

| When | Run |
| --- | --- |
| Iterating on a crate | `cargo nextest run -p <crate> --all-features`, `cargo clippy --all-features`, `cargo +nightly fmt --all --check` |
| Changing guest-side code | Also run `cargo clippy -p <crate> --all-features --target wasm32-wasip3` |
| Verifying an implementation | Run `make ci` for the full suite. If it cannot run, say exactly why and which checks ran instead. |
| Submitting with `/merge` | Report existing results and publish without running local CI. Use the PR checks below. |

See the [contribution guide](CONTRIBUTING.md#pull-request-procedure) for what CI covers and `mise tasks` for other commands.

**Build directories:** Delta checkouts link only `.env`. Each checkout builds into its own `target/`, which may be deleted at any time.

- If `target` is still a symlink to another checkout, remove only the link with `unlink target`. Never clean or delete through it.
- Never pass `CARGO_TARGET_DIR` or `--target-dir` a path outside the checkout, or create a build directory inside another checkout.
- Keep anything that must survive outside `target/`.
- Builds keep no debugging information. Prefix one command with `CARGO_PROFILE_DEV_DEBUG=2` to restore line numbers in backtraces.

## Pull request checks

A pull request is green when these checks pass on its head commit:

- `ci / Format`, `ci / Clippy`, `ci / Test`, `ci / Docs`, `ci / Deny` and `ci / Vet`;
- `WIT`;
- `Claude Approvals` for pull requests to `main`.

Claude Code Review, Cursor Bugbot and CodeQL (`CodeQL`, `Analyze (actions)`) are informational. A neutral or skipped result from them doesn't block. Their findings, and any failure, are still read and triaged.

## Testing policy

- Test observable behaviour through the public API. Use strict scripted doubles for filesystem, network and model dependencies: script exactly what the scenario consumes. A unit test belongs beside deterministic logic no public boundary exercises. Keep integration suites in the crate's root `tests/` unless they cover an independent library contract.
- Verify guest behaviour **and compile-time properties** through a real `crates/test-programs` guest and its matching host test. This is the primary test for `wasi-*` hosts, with one flat suite per interface. Never compile, deserialize or instantiate a guest ad hoc. Follow [Adding a guest program](docs/guides/testing-policy.md#adding-a-guest-program); the build script generates the manifest entries and compiles the fixtures. On `wasm32-wasip3`, an export that sleeps or calls an async import must itself be async; see [`link/sleeper.rs`](crates/test-programs/programs/link/sleeper.rs).
- Test a whole scenario, not one guest per WIT method. Assert each outcome once, and test Omnia rather than a wrapped library. Use `Deployment::boot` and the public in-process handler for triggers; see the [testing guide](docs/guides/testing-policy.md#principles) for transport-only cases. Production backends have separate, `#[ignore]`-gated live tests in `omnia-backends`.
- Name tests for the scenario (`set_then_get`), not the expected result. **Never build or run examples to verify a change.** They are human demos; only build or run one when the user explicitly asks. See [Getting started](docs/getting-started.md) for that workflow.

## WIT and bindings

1. Edit the owning package under `crates/wasi-*/wit` or `crates/plugin/wit`, never a `wit/deps` copy or the generated Rust in `crates/sdk/src/bindings`. Keep plain `//` comments out of published WIT: the parser treats them as docs. Run `make wit-sync`, then `make bindgen`.
2. Run `make wit-check` for copies, comments, parsing, encoding and binding drift. Run `make wit-verify` for registry compatibility. Published WIT is immutable: even a docs change needs a new version, and a new version must be additive over its series. See [WIT packages](docs/reference/wit-packages.md). Only the release workflow publishes; never run `mise run wit-publish` or `cargo xtask publish`.
3. When upgrading `wit-bindgen`, use the version the newest `wasip3` on crates.io uses; move `wit-bindgen-core` and `wit-bindgen-rust` with it. Mismatched guest runtimes can compile but panic when spawning a task (`otel_spawned_task_pending` covers this). Keep `wit-component`, `wit-parser` and `wasm-metadata` together on the `wasm-tools` line.

## Code style

Follow Clippy, nightly rustfmt and surrounding code.

- Suppress a lint at the smallest scope with `#[expect(lint, reason = "…")]`, never `#[allow]`.
- Use `<module>.rs` and `<module>/<child>.rs`. Use `mod.rs` only under `tests/support/`.
- Put constructors, lookups, predicates and operations defined by a type's own module on that type. Keep policy constants beside the method that uses them. Group values repeatedly passed together in a struct with methods. Leave pure functions over primitives or iterators free, as well as one module's rules applied to another module's types.

### Comments

- Document the observable contract of every reachable public item with `///`, and a module's purpose with `//!`. Start with one short sentence ending in a full stop, then a blank line before detail. Link Rust items with intra-doc links. Give every public fallible function an `# Errors` section naming and linking the error classes; use `# Panics` for panics and compiled `# Examples` only for non-obvious usage. Omit mechanics, history and migration notes.
- No `///` on private or `pub(crate)` items, `impl` blocks, trait-impl methods or tests. A clap field's docs are its help text. In `examples`, omit docs that merely repeat a handler's name.
- Use `//` on a private item or test only for a non-obvious constraint, invariant or rationale. Inside a function, use lowercase section headings without a full stop, above blank-line-separated blocks. Omit headings in short functions. Use `// HACK:` for a non-obvious trick; preserve `// SAFETY:` and `// SECURITY:`.
- Write short sentences with one idea each. Use bullets for three or more things, not chained dashes, nested parentheses or semicolon runs. Give each fact one home. No body paraphrases, match-arm labels or commented-out code.
