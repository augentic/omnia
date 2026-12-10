# Examples

Real issues from augentic/omnia, rewritten into this skill's shape. Copy the shape, not the subject.

## A bug, before and after

omnia#556 (an outbound HTTP request that sets no timeout waits with no limit) was filed in the earlier shape. The maintainer saw 1,469 words above its notes, and its two decisions began about 900 words in:

| Section | Words |
|---|---|
| Summary | 91 |
| Background | 191 |
| Why it happens | 173 |
| Proposed fix | 283 |
| Alternatives considered | 158 |
| Decisions needed | 292 |
| Accepted when | 261 |

Rewritten, the visible part is under 300 words, and nothing is lost. What the maintainer doesn't need in order to decide moved into the agent instructions. The code pointers and tests are abridged here.

````markdown
Title: An outbound HTTP request with no timeout can wait for ever

## Problem

A [guest](https://github.com/augentic/omnia/blob/main/docs/glossary.md#guest) that calls another server over HTTP without a timeout can wait for ever once the server connects and goes quiet. A guest serving a request hangs until its 30-second limit stops it, with no error to handle, and a one-off command hangs for good. Most guests are exposed, since the guest SDK sets no timeout unless asked.

## Cause

Omnia's default HTTP [backend](https://github.com/augentic/omnia/blob/main/docs/glossary.md#backend) sets only a connect timeout. It applies a request's own timeouts for the reply, but a request with none waits for the reply, and for each part of its body, with no limit. Wasmtime's own sender defaults each wait to 600 seconds, but omnia sends requests with its own code, which has no default.

## Fix

Give the default backend a limit for each wait a request can leave unset: the first byte of the reply, and each gap in its body. Past a limit the request fails as unavailable, which the guest can handle. Breaking: a long poll or slow upload with no timeout of its own must now set one, or an operator raises the limits.

## Decisions needed

- **What should the two limits default to?** Recommendation: 10 seconds to the first byte and 60 seconds between body bytes, as `HTTP_FIRST_BYTE_TIMEOUT_MS` and `HTTP_BETWEEN_BYTES_TIMEOUT_MS`. A server that never replies then fails within 20 seconds, and streams that send a keep-alive every 15 seconds still fit.
- **Should the first-byte limit count from the start of the request, as a request's own timeout does?** Recommendation: yes, so the two mean the same. The cost is that an upload taking more than about 20 seconds needs its own timeout.

<details>
<summary>Agent instructions</summary>

**Scope**

- Touches: `omnia-wasi-http` (`crates/wasi-http/src/default_impl.rs` and `crates/wasi-http/tests/http.rs`), `test-programs` (`crates/test-programs/programs/http/outgoing_timeout.rs`), and `docs/reference/configuration.md`.
- Conflict files: `RELEASES.md`. No dependency is added, so `Cargo.lock` is untouched. No guest program is added, so the generated `[[example]]` list in `crates/test-programs/Cargo.toml` does not change.
- Lands in: omnia, for 0.39.0. Depends on nothing.
- Checked at: omnia `99578177`, with `wasmtime-wasi-http` 51.0.0 and `reqwest` 0.13.5 as its `Cargo.lock` pins them.

**Accepted when**

- `http_outgoing_timeout`, the HTTP suite's test of outbound timeouts in `crates/wasi-http/tests/http.rs`, runs over `HttpDefault` with both defaults lowered to 200 milliseconds. Its guest, `crates/test-programs/programs/http/outgoing_timeout.rs`, also sends its two stalled requests, a reply that never comes and a body that stops short, with no timeouts of their own. Each fails with `connection-read-timeout`, the short body's eight bytes arriving first. The local server accepted four connections, so every timeout fired on a connection it held. The test bounds its own wait, so without the fix it fails at that bound rather than hanging.
- `zero_connect_timeout`, in the same suite, becomes `zero_outgoing_timeouts`. It loads `0` for each of `HTTP_CONNECT_TIMEOUT`, `HTTP_FIRST_BYTE_TIMEOUT_MS` and `HTTP_BETWEEN_BYTES_TIMEOUT_MS` through `ConnectOptions::load_from`, and gets an error naming the variable. Unset, the three are 10 seconds, 10,000 milliseconds and 60,000 milliseconds. It fails without the fix.
- `docs/reference/configuration.md` lists both settings beside `HTTP_CONNECT_TIMEOUT`, each with its default, that `0` is refused, and that a request's own timeout overrides it.
- The unreleased 0.39.0 section of `RELEASES.md` lists the two settings under Added. Under Changed, it records:
  - that a request that sets no timeout fails with `connection-read-timeout` past them, which the SDK reports as `unavailable`, so a long poll, a slow upload or a quiet stream sets its own;
  - that `ConnectOptions` has new fields, as the entry for the new `ServerOptions` fields does.
- `cargo nextest run -p omnia-wasi-http --all-features`, `cargo clippy --all-features`, `cargo clippy -p test-programs --lib --bins --examples --all-features --target wasm32-wasip3`, and `cargo +nightly fmt --all --check` pass.

**Detail**

- `HttpDefault`, the default HTTP backend, sends on each request a guest makes through `wasi:http`. A request may carry three timeouts of its own, its `request-options`: one for connecting, one for the first byte of the reply, and one for each gap between the reply's body bytes. The guest SDK (`omnia-sdk`) sets all three to one value when a guest calls `.timeout(..)`, and none otherwise.
- The [provider contract](https://github.com/augentic/omnia/blob/main/docs/reference/provider-contract.md#bound-every-call) says no host call waits for ever, and a call past its limit fails as `unavailable`, an error the guest may retry.
- The guest timeout (`GUEST_TIMEOUT_MS`, 30 seconds by default) caps each invocation that serves an HTTP request, a message or an event. A command has none. An HTTP guest's ends once it has sent the head of its own reply, and `HTTP_STREAM_TIMEOUT_MS`, which caps the body it streams after that, is unset by default.
- What a server that goes quiet does to each kind of guest today:

  | Guest | Today |
  |---|---|
  | Serving an HTTP request, a message or an event | Waits until its guest timeout stops it. It gets no error, so it cannot answer for itself or say what failed. |
  | An HTTP guest streaming a reply it has started | Waits for ever, since its guest timeout has ended. |
  | A command | Waits for ever. |

- The defaults apply exactly as a request's own timeouts do. A wait past one fails with the `wasi:http` error `connection-read-timeout`, which the SDK's `fetch` reports as `unavailable`. A timeout the request sets still wins. `0` is refused at startup, as `HTTP_CONNECT_TIMEOUT` has refused it since #516 (a zero outbound connect timeout passed startup, then no request could connect).
- What changes for users:
  - A request that sets no timeout and waits past a default now fails. A guest serving a request gets the error with time left to answer, and an HTTP guest that passes it up through the SDK answers `502`.
  - A request meant to wait longer sets its own timeout, or an operator raises the defaults. That covers a long poll, a call to a slow service, an upload slower than the first-byte limit, and an event stream that can go quiet for longer than the gap limit.
  - Code that builds `ConnectOptions` with a struct literal naming every field adds the two new ones, or ends with `..ConnectOptions::default()`. omnia 0.39.0, unreleased, already adds `ServerOptions` fields the same way, so this needs no extra breaking release.
- The case for the recommended defaults:
  - The first-byte limit counts from the start of the request, on top of the 10-second connect limit. A server that never replies fails the request after 20 seconds, which leaves a guest serving a request a third of its guest timeout to answer.
  - A gap limit short enough to fire inside the guest timeout would cut event streams that send a keep-alive every 15 seconds, as the HTML standard suggests for server-sent events. 60 seconds leaves them room, and still limits the waits no guest timeout covers.
  - The names repeat the `request-options` fields they stand in for. Every duration omnia reads from the environment is in milliseconds and ends in `_MS`, except `HTTP_CONNECT_TIMEOUT`. #547 (a token fetch on the default identity backend waits with no time limit) recommends the same for its timeout.
  - Counting the first-byte limit from the end of the upload would change what a request's own timeout means too, and would leave an upload the server stops reading with no limit.
- Out of scope:
  - A server that keeps sending, however slowly, is still not limited, since the gap limit restarts at every byte.
  - A request body the server stops reading is limited only by the first-byte limit.
  - The token-fetch half of the finding is #547.

**Alternatives considered**

- **Rely on the guest timeout.** A command has none, an HTTP guest's ends once its reply has started, and a guest it stops gets no error to handle.
- **Use Wasmtime's defaults, 600 seconds for each wait.** A guest serving a request would still be stopped by its guest timeout first, and a command would wait ten minutes on each quiet server.
- **Set the defaults in the guest SDK.** Guests that call `wasi:http` directly, or through another HTTP library, would still wait for ever, and the contract binds the host, not the guest.
- **Limit each whole request, with `reqwest`'s total timeout.** It would cut a long download or an event stream that is still sending.
- **One setting for both waits.** A limit that suits waiting for a reply is too short for a quiet stream, and one that suits a stream is too long for a reply.

**Where the code is**

- `send_request` ([`crates/wasi-http/src/default_impl.rs:145-215`](https://github.com/augentic/omnia/blob/99578177/crates/wasi-http/src/default_impl.rs#L145-L215)) reads the request's three timeouts at lines 153–156. With no first-byte timeout, it awaits the send with no limit ([line 200](https://github.com/augentic/omnia/blob/99578177/crates/wasi-http/src/default_impl.rs#L200)).
- `ServerOptions` is the model for the settings. `omnia_core::env::millis` parses milliseconds, and `ServerOptions::validate` refuses a zero by name ([`crates/wasi-http/src/server.rs:113-129`](https://github.com/augentic/omnia/blob/99578177/crates/wasi-http/src/server.rs#L113-L129)).

**Tests**

- `StallingOrigin` ([`crates/wasi-http/tests/http.rs:337-384`](https://github.com/augentic/omnia/blob/99578177/crates/wasi-http/tests/http.rs#L337-L384)) never answers `/head`, sends 8 of the 32 bytes it declares for `/body`, and counts the connections it accepts.
- `plugins_error_codes` ([`crates/plugin/tests/plugins.rs:1499-1529`](https://github.com/augentic/omnia/blob/99578177/crates/plugin/tests/plugins.rs#L1499-L1529)) is the model for a test that bounds its own wait with `tokio::time::timeout`.

**Ordering**

- #547 also edits `docs/reference/configuration.md` and `RELEASES.md`, so whichever lands second rebases on the other.

**Source**

The outbound-timeout finding of #510 (limit what one client or guest can make the host hold or wait for), from finding R-27 of the November 2026 architecture review.

</details>
````

What changed:

- The problem, its cause and the fix each fit in three sentences, and the problem opens with what a user sees.
- The background, the table of cases and what changes for each kind of user moved under Detail.
- Each decision kept its question and a recommendation with one reason. The rest of its case moved under Detail.
- Accepted when moved into the agent instructions unchanged. It is the implementer's checklist, and the maintainer reads it again on the pull request.

## Accepted when for a fix

From omnia#516, a bug where a zero connect timeout passes startup and then fails every outbound request:

```markdown
**Accepted when**

- A test in `crates/wasi-http/tests/http.rs` loads `HTTP_CONNECT_TIMEOUT=0` through `ConnectOptions::load_from` and gets an error naming `HTTP_CONNECT_TIMEOUT`. It fails without the fix.
- Unset, the timeout is still 10 seconds.
- The configuration reference says `0` is refused. `RELEASES.md` records under 0.39.0's "Changed" that `HTTP_CONNECT_TIMEOUT=0` fails startup, and that `connect_timeout` is a `NonZeroU64`.
- `cargo nextest run -p omnia-wasi-http --all-features`, `cargo clippy --all-features`, and `cargo +nightly fmt --all --check` pass.
```

Each item is checked without judgement:

- The first names the suite, the entry point and the expected error, and says it fails without the fix.
- The second pins the default, so the fix cannot change it by accident.
- The third names the docs page, the release-notes section and what it records.
- The last lists the exact commands for the crate the fix touches.

## Accepted when for a removal

A removal changes nothing a test can see, so its checks are searches. omnia#448 (remove public API that nothing uses) opened its list with:

```markdown
- The first two groups are gone, and `omnia` re-exports none of the names withdrawn here.
- None of the removed or changed names appears in omnia-backends, omnia-exemplar, emery, emery-adapters or r9k-omnia.
```

Checking either means rereading the issue's tables to find the names. For its first group, each item can say what to run:

```markdown
**Accepted when**

- `rg -w registry_config crates/core` finds nothing.
- `rg -F 'for Box<dyn' crates/wasi-vcs/src crates/wasi-model/src` finds nothing.
- `rg -w 'fn selector' crates/omnia/src` finds nothing.
- `rg -F -e 'Box<dyn VcsClient>' -e 'Box<dyn ModelClient>'` finds nothing in omnia-backends, omnia-exemplar, emery, emery-adapters or r9k-omnia.
- In `RELEASES.md`, 0.39.0's Changed section has a "Removed:" line naming `Runtime::registry_config`, `RuntimeParts::registry_config`, `Deployment::selector`, and the `VcsClient` and `ModelClient` impls for a boxed client.
- `cargo nextest run -p omnia-core -p omnia -p omnia-wasi-vcs -p omnia-wasi-model --all-features`, `make lint`, and `cargo +nightly fmt --all --check` pass.
```

Each search names the place an item lived, not the whole tree, since the plugin crate and the deployment manifest keep a `registry_config` of their own.

## A parent, before and after

### Before

omnia#434 (runtime backends) showed the maintainer 1,336 words above its notes. Each sub-issue and finding was a paragraph of 24 to 111 words, such as:

```markdown
- **Item 2.** [#436](https://github.com/augentic/omnia/issues/436), choose between a runtime's compiled-in backends when it starts: a `hosts:` row, the macro's line that names the backend one [WASI host](https://github.com/augentic/omnia/blob/main/docs/glossary.md#host) uses, can name it through a Rust `match`, making it a `match` row, and only the arm taken connects. Done for 0.39.0.
```

The findings with no issue of their own, its decision's full case, and nine rules the design keeps were all visible too.

### After

```markdown
Title: Declare how a runtime chooses its backends and components

## Goal

Let a runtime built with omnia's runtime macro declare which compiled-in [backend](https://github.com/augentic/omnia/blob/main/docs/glossary.md#backend) connects at startup, what each [guest](https://github.com/augentic/omnia/blob/main/docs/glossary.md#guest) may reach, and which component serves an interface. Choosing a backend at startup, what a guest may reach, and where fetched packages are kept are done. Calls between processes and two backends behind one interface wait on upstream releases.

## Sub-issues

- augentic/emery#413: one Emery build picks its model backend at startup.
- #436: a runtime picks between its compiled-in backends when it starts. Done.
- #435: every model backend states its limits, so a wrapper can't hide them. Done.
- #437: a command's arguments reach only the guest the command runs. Done.
- #438: a generated runtime keeps fetched packages in a backend, such as Azure Blob storage. Done.
- #439: find out whether a component can serve key-value storage to a guest. Done.
- #440: a guest calls a guest in another process. Blocked on a stable wRPC release.
- #441: a runtime binds two backends to one interface. Blocked on a Wasmtime release.

## Decisions needed

- **What should a stack, a set of backend choices picked together at startup, name for a host it doesn't serve?** Recommendation: a backend that refuses every call as unsupported, naming the stack, because an in-memory default can lose writes without anyone noticing.

<details>
<summary>Agent instructions</summary>

**Detail**

The findings with no issue of their own, each with its own Accepted when, the full case for the decision, and the rules the design keeps.

...

</details>
```

- The title starts with a verb and says what the plan delivers.
- The goal says what is done and what waits, in plain words.
- Each sub-issue is one line: the link, what it does, and whether it is done or blocked.
- The decision explains its one new term in a clause, since stacks are defined only in the agent instructions.
