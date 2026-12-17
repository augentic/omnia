# Security Model

Omnia exists to run untrusted or semi-trusted code — including agent-generated code — safely alongside real infrastructure. This page explains what the sandbox guarantees, how capabilities are granted, and, just as importantly, what the runtime does *not* protect against.

> [!WARNING]
> **Pre-release, pre-hardening software.** This page describes the trust boundary Omnia is designed to hold and the controls it enforces today. Omnia is under active development before `1.0`, and it has not yet been hardened or independently audited for security. Read each guarantee below as intended behaviour, not proven isolation, and do not rely on Omnia as the only boundary around hostile code.
>
> Report a vulnerability privately, as the [security policy](https://github.com/augentic/.github/blob/main/SECURITY.md) describes. Until `1.0`, a confirmed vulnerability in omnia or omnia-backends is tracked as a public issue labelled `security` and fixed on `main`, with no published advisories, CVEs, or backports. The open ones are linked at the end of [What Omnia does not protect against](#what-omnia-does-not-protect-against).

## The trust boundary

The boundary sits between the **guest** (WebAssembly, untrusted) and the **host** (native, trusted). Everything a guest can do, it does through a WASI interface the host explicitly linked; everything else is unreachable by construction:

- **No ambient filesystem.** A guest sees only the directories the host preopened via mounts, read-only unless marked writable. A guest under grants sees only the mounts its `mounts` list names.
- **No ambient network.** A guest cannot open sockets. It reaches the network only through the host, over an interface the host linked, such as `WasiHttp`'s client. [What Omnia does not protect against](#what-omnia-does-not-protect-against) lists each such interface and how far it reaches.
- **No process, clock, or environment escape.** A guest's `wasi:cli` environment holds the runtime's own `RUST_LOG` (its tracing filter), `NO_COLOR` when the console is plain, and the host variables the deployment names in `[env] inherit` or with `run --env`. A guest under grants sees only those its `env` list names. Nothing else of the process environment reaches it through `wasi:cli`. Only the command run receives the command's arguments. Every other guest's `get-arguments` is empty, whatever its grants, a guest the run calls or loads included. `omnia:config` is a separate doorway that answers from its backend, and `ConfigDefault` serves only the host variables `CONFIG_KEYS` names.
- **Memory isolation.** WebAssembly linear memory is bounds-checked; a guest cannot read host memory or another guest's.

Capability granting happens at two levels. The `hosts:` map in `runtime!` is the deployment's permission set: no guest reaches an interface the runtime does not link. A guest's grants narrow that set for the one guest (see [Per-guest grants](#per-guest-grants)). A guest that only needs key-value storage runs in a host that links only `WasiKeyValue` (plus a trigger). In a deployment whose other guests need more, it runs under an `interfaces` list naming `omnia:keyvalue` beside what its SDK imports.

## Per-guest grants

A declared guest must state what it reaches. Use `[guest.grants]` in a manifest, `grants: { .. }` in `runtime!`, or `GuestEntry::grants` in Rust to narrow its access. To make a guest unrestricted, use `grants = "all"`, `grants: all`, or `Grants::all()` respectively. `run <component>` remains unrestricted.

```toml
[[guest]]
name = "orders"
source.path = "./orders.wasm"

[guest.grants]
env        = ["ORDERS_*"]                    # of what [env] inherit passes
mounts     = ["src", { name = "data", writable = true }]  # read src, ask to write data
hosts      = ["rates.example.com"]           # the hosts it calls out to
guests     = ["pricing"]                     # the guests it calls or loads
interfaces = [
    "wasi:cli", "wasi:clocks", "wasi:random", "omnia:otel",  # what every omnia-sdk guest imports
    "wasi:filesystem",                                       # to use its mount
    "wasi:http",                                             # to call its hosts
    "omnia:keyvalue", "acme:pricing",
]
```

Startup logs unrestricted guests by name. In a grants table, an omitted list grants nothing, `interfaces` included. An `env`, `mounts`, `guests`, or `interfaces` entry is a whole name, or a prefix that ends in `*`. A `hosts` entry is a host name, `*.suffix` for a domain and every host beneath it, or `*` for every host name. A mount name grants read-only access, even if the deployment later makes that mount writable. Only a table with `writable = true` asks for write access.

Each list is held where the runtime reaches what it names:

| List | Held at | A refusal |
| ---- | ------- | --------- |
| `env` | the guest's `wasi:cli` environment | the variable is absent |
| `mounts` | the guest's preopens, and the mounts a model workspace or `omnia:vcs` resolves, each held as the directory it resolved to | an unlisted mount is absent, and writes require both the grant and the mount to allow them |
| `mounts` | the `path` a guest loader load names | `denied`, naming the mount |
| `mounts` | each local address an `omnia:vcs` backend dials for a `clone`, `fetch`, or `push`, beneath a writable mount for a `push` | `denied`, before anything runs |
| `hosts` | each outbound `wasi:http` request, and each redirect `HttpDefault` follows | `http-request-denied`, before anything connects |
| `hosts` | an `omnia:model` worker's `egress` | the completion is `denied`, naming the entry |
| `hosts` | the `registry` a guest loader `release` load names, and each request and redirect of its fetch | `denied`, before anything connects |
| `hosts` | each address an `omnia:vcs` backend dials for a `clone`, `fetch`, or `push`, and each redirect it follows | `denied`, before anything connects |
| `guests` | each link call, before its target loads | the call fails, naming the caller and the target |
| `guests` | the name a guest loader load registers under | `denied`, before anything is read or fetched |
| `interfaces` | admission, at boot, at first use, and at each `path` or `release` load | the guest is refused, naming every package outside the list |

Some of the rules behind those rows:

- `interfaces` decides whether a guest has a package at all. A guest has all of `omnia:keyvalue`, `omnia:vcs`, or `wasi:http`, or none of it. An import with no function and no resource, such as a `types` interface, needs no entry. Every guest built on `omnia-sdk` imports `wasi:cli`, `wasi:clocks`, `wasi:random`, and `omnia:otel`, so a list without them refuses the guest. A linked package counts, as `acme:pricing` does above.
- Name each package rather than writing a prefix. `wasi:*` grants `wasi:http`, and with it outbound requests to the guest's `hosts`, and `wasi:sockets`. `omnia:*` grants `omnia:plugins`, the loader.
- `hosts` matches plain host names alone, ignoring case. A host that is an IP literal, ends in a numeric label, or ends in a `.` is refused under any list, `*` included, so only a guest with no table reaches a host spelled as an address. Each entry of a worker's `egress` must lie within the list.
- `guests` names the guests a guest calls or loads, and `interfaces` the packages it imports. A guest that calls `acme:pricing` needs both: the package in `interfaces`, and the guest that answers in `guests`. A guest loader load is held by the name it registers under: a declared name, a path's file stem, or a release's reference without its version.
- `env` narrows `wasi:cli` alone. Whether a guest has `omnia:config` is its `interfaces`' decision, and `ConfigDefault` serves every guest that has it the variables `CONFIG_KEYS` names.
- A guest the loader admits by path or package runs under `[plugins.grants]` within the grants of the guest that loaded it. With no `[plugins.grants]`, it runs under the loading guest's grants. A declared guest keeps its own entry's grants, however it is first used. See [Guest-requested plugin loading](#guest-requested-plugin-loading-omniapluginsloader).
- A grant only lowers a mount's access. Within one list, any matching entry can ask for write access. For a guest loaded by path or package, both the loading guest's grants and `[plugins.grants]` must allow the write. A read-only mount stays read-only even when both ask. The read-only view uses the same directory opened at startup. The guest loader never loads a component beneath a mount the deployment declares writable, even for a guest that can only read it, since another guest can write there.
- Startup checks every table, `[plugins.grants]` included, against the deployment. An `env` entry that reaches no variable `inherit` passes, or a `mounts` entry that names no mount, fails startup rather than granting nothing.
- An embedder's `Runtime::register` and `Runtime::admit` take the grants their guest runs under, checked the same way. `register` attests a name already active on the same bytes and the same grants alone, and other grants are `denied`. `admit` answers `Conflict` for any name already taken.
- Grants hold what a guest imports. What it exports, and who calls it, they leave alone. To [lend a mount](reference/mounts.md), the caller needs `omnia:mounts` in its `interfaces` and the target in its `guests`. The callee's grants do not change.

## Deployment inputs are trusted

The manifest sits on the *host* side of the trust boundary. Whether it arrives as an `omnia.toml` file or is assembled programmatically as an `omnia::Manifest`, it chooses which guest artifacts load, which host directories mount (including `writable`), which interfaces the host dispatches between guests, and what each guest's grants reach. Manifest validation is structural (at least one guest, unique ids, well-formed grants, in-process transport) — it is **not** authorization. Never build a manifest from untrusted data.

A guest artifact the deployment names loads in either format, told apart the way wasmtime tells them apart: a raw `.wasm` is validated and compiled by wasmtime and runs inside the sandbox described above, and `omnia compile` output (`.cwasm` / `.bin`) is deserialized as the native code it is. The two differ in what a wrong artifact can do. A hostile `.wasm` is a hostile guest — it can use every host capability the runtime compiled in and its imports allow, but it cannot escape the sandbox. A hostile pre-compiled artifact is arbitrary native code running with host privileges: wasmtime's compatibility check (rejecting artifacts built with mismatched compile-affecting settings) is a compatibility check, *not* an authenticity check, and the runtime does not distinguish the two formats beyond that. What the deployment names is therefore the operator's responsibility, exactly as the manifest is — the CLI's arguments, a manifest's `[[guest]]` paths and packages, and the macro's compiled-in `path:` bytes alike. Which format a source may load is fixed by the source kind, with no key to set or get wrong. Bytes that were in the process before any guest ran — the macro's embedded `path:`, the component `run <component>` names, a programmatic `GuestEntry::new(name, bytes)` — load at boot in either format. A manifest file's `source.path` is read at the guest's first use, while guests are already running, so `omnia compile` output is admitted from it only when the entry pins its `digest`; unpinned, the artifact is refused and raw wasm under the same entry is compiled as usual. A `source.package` is fetched from a registry at first use and admits raw wasm alone, however it hashes — a pin proves the bytes are the ones the entry named, not that they are safe to run as native code, and a registry is not the deployment's build. So the worst a package can name is a hostile guest inside the sandbox, and a `.bin` path is native code the operator vouched for by pinning it. Produce pre-compiled artifacts in your own build pipeline, ship them from immutable or content-addressed storage, and pin every `.bin` path. The same split holds for an embedder's own code: `Runtime::register(id, bytes, grants)` admits raw wasm alone, and a pre-compiled artifact reaches `Runtime::admit` only wrapped in `unsafe { Verified::trusted(bytes) }` — the embedder's word, at the call site, that the bytes came from its own toolchain. Every admitter — the first-use seam, the guest loader, `register` — passes through one body, `Runtime::admit_bytes` under a `Policy` (`Declared`, the entry's pin, format rule, and grants; `CallerNamed`, the call's pin, raw wasm alone, and the grants the call names), so no two paths can drift in what they check.

Two further consequences of dynamic loading:

- **Artifacts are read when they load** — at startup for embedded bytes and `run <component>`, at first use for a manifest file's `source.path` or `source.package`, at every `load` for a path a requester names. A guest path can be substituted between manifest construction and that read; prefer immutable or content-addressed artifact locations, especially for `.bin`, and pin a `digest` on any entry whose file could change under you.
- **Startup cost is unbounded by the runtime.** Nothing caps the manifest's guest count or artifact sizes; compilation cost at startup is bounded only by what the manifest names — another reason the manifest is an operator-privilege input.

The runtime prepares relays for a guest's imports when it admits that guest. An unrestricted guest may call any guest that exports what it imports. A guest with a grants table imports a linked interface only when its `interfaces` list names the package, and calls only the guests its `guests` list names. The relay checks the target before the call and before that target loads. The relay never touches `wasi:`, `omnia:`, or a package a linked host declares (`Host::packages`), so no guest can stand in for a host capability.

## Guest-requested plugin loading (`omnia:plugins/loader`)

A runtime built with omnia's `loader` feature links the loader capability at assembly, letting a guest whose world imports it request that the host admit another component at run time. The design keeps every trust decision host-side:

- **A source in, a handle out — never bytes.** The interface carries a `source`, with an optional digest pin, in and a typed handle out; component bytes structurally cannot cross it in either direction, and the requester gains no lifecycle authority (no deregister, no mutation of mounts, hosts, or routes). A source is one of three: `declared(name)` names a guest the deployment's `[[guest]]` list declares; `path(file)` names a component file beneath one of the deployment's mounts; `release(reference, registry?, pin?)` names an exact `namespace:name@version`. Each resolves inside the deployment's grant, and the host acquires, verifies, validates, compiles, and publishes the bytes it finds there.
- **The deployment's grant bounds every arm.** `Deployment::assemble` fixes the grant at install. The loading guest's `guests` grant must include the name the source registers under, or the load is `denied` before anything is read or fetched.

  A `declared` name outside the deployment's guest list is `not-found`. One not yet loaded goes through the same first-use seam as a route or link call. An active guest is attested without fetching anything. Only the entry carries a pin. A `path` or `release` that would register under a declared name is `denied` before acquisition, whether or not the guest has loaded. `Runtime::register` also refuses caller-named bytes under a declared name.

  A `path` selects the longest matching mount name prefix among the mounts the loading guest reaches, with `.` as the fallback. The selected mount must be read-only and named in `plugins.paths`, or the loader denies the load before it reads the file. It does not try another mount. With no names listed, no path loads are allowed. Cap-std refuses any escape as `denied`. The load registers under the file stem.

  A `release` registers under its reference without the version. `RegistryClient` reads it from the package store without consulting the network if the store holds it. Otherwise, `registries` routes the fetch by package override, namespace, then `default_registry`. The client verifies the registry digest and writes the release to the store once, without replacing a file. An embedder can select a custom `RegistrySource` with `Deployment::registry_source` before assembly.

  Naming a `registry` other than the deployment's route is `denied`. If no route or default covers the namespace and the store lacks the release, the loader fetches from the registry the request names, or returns `not-found` and names the store file if the request names none. A registry the request names and every host its fetch leads to must be within the guest's `hosts` grant before anything connects. Set a default registry or route every namespace to ensure every release is served by a registry the deployment chose.
- **What a guest can write, it cannot run.** The guest loader denies path loads through writable mounts, even to a guest that reaches one read-only. It also refuses at startup a writable mount that shares or sits inside a directory named in `plugins.paths`. That check uses directory identity, not path spelling. A writable mount may sit inside a read-only mount not listed in `plugins.paths`. The [filesystem rule](#filesystem-mounts) still refuses any mount at or beneath another writable mount. The package store still cannot sit beneath a writable mount, even if the store directory doesn't exist yet.

  A declared guest's `source.path` is separate. It is read at first use. A pre-compiled artifact is admitted only when the entry pins the bytes. An unpinned pre-compiled file is `invalid`; raw wasm is compiled to run inside the sandbox.
- **Requester-named origins admit raw wasm alone.** A `path` or `release` the requester names is not one of the deployment's `Source`s and never becomes one: its bytes are admitted under `Policy::CallerNamed`, which checks them against the load's pin and then through `Verified::wasm`, refusing a pre-compiled artifact however it hashes as `invalid`, so the worst such a load can name is a hostile guest inside the sandbox. A pre-compiled release a registry serves is refused by the client before it is written, so the store never holds one a later start would read; a pre-compiled file copied into the store by hand is refused at admission the same way. A pre-compiled component is admitted only where the deployment itself vouches for it — embedded bytes, `run <component>`, or a `source.path` the operator pinned.
- **Digest pins are verified before wasmtime sees the bytes.** A `[[guest]]` entry may pin the `digest` its bytes must hash to (`sha256:<hex>`), and a `path` or `release` source may carry one as its `pin`; either is checked against the acquired bytes *before* any wasmtime validation, at boot or at first use alike. A declared entry's bytes that miss its pin are `invalid`. An unpinned load reports the resolved digest on the returned handle (trust-on-first-use), so it can be committed as a pin. A requester-named load whose bytes miss its `pin`, or whose name is already active under other bytes — a path whose stem is a loaded guest, a racing load of changed bytes — loads nothing and answers a `conflict` naming the digest found and the guest active under the name, rather than re-binding it; the same bytes attest.
- **Loaded plugins load as every guest does.** A `declared` load is one more first use of the runtime's guest seam (`Runtime::guest`): the entry's `Source` is read, verified against its pin and the format rule, and admitted exactly as a route or a link call would admit it, under the entry's own grants. A requester-named load reads its path through the mount or fetches its release through the runtime's acquisition (`Runtime::acquire`), then takes the same admission body (`Runtime::admit_bytes`) under the caller-named policy.
- **A guest loaded by path or package never reaches more than its loader.** It runs under the deployment's `[plugins.grants]` within the loading guest's grants, or under the loading guest's grants when the deployment declares none. A component importing a package outside them is refused at admission, and a name already active under other grants is `denied` rather than attested. A `declared` load is held to the loading guest's `guests` alone, since the guest it names runs under its own entry's grants. A `registry` a `release` load names is held to the loading guest's `hosts`, and so is every request and redirect its fetch makes. The registry the deployment's routing picks is held to the routing alone.
- **Call-site failure, not admission.** Admission does not require a loaded component to export what its caller will import — mixed deployments have host-only handlers beside dispatch targets. A subsequent guest→guest call to a registered guest that exports no interface the caller imports fails at the call site (the target is registered but unlinked). Its imports are bounded by the deployment's linked host set exactly like any late-registered guest.
- **Import-gated by worlds.** The loader links once on the shared linker, but wasmtime wires it only into guests whose world imports `omnia:plugins/loader`. A guest (including a loaded plugin) whose world does not name the import can never reach it; note the converse — a loaded plugin whose world *does* import the loader can itself request loads, held to its own grants, which for a guest loaded by path or package are never wider than its loader's.

## Isolation between requests and guests

Every invocation runs in a **fresh instance in its own store**, torn down afterwards. Consequences:

- Nothing persists in guest memory between requests — no request can read another's data through the guest heap, and a compromised request state dies with the instance.
- In multi-guest deployments, guests share an engine and native hosts but never an instance or store. They interact through the relays described above, with nesting bounded by `MAX_DISPATCH_DEPTH`.
- The runtime core treats guest ids and interface names as opaque strings — no domain knowledge, no special cases a guest could exploit by name (the glossary's [Law 2](glossary.md#law-2)).

State that must persist lives behind a WASI interface (keyvalue, sql, blobstore, ...) where the host controls it.

## Resource containment

Sandboxing without resource limits is denial-of-service waiting to happen. Each invocation, and each connection to the HTTP trigger or the built-in WebSocket server, is bounded by:

| Limit | Variable | Default |
| ----- | -------- | ------- |
| Wall-clock time | `GUEST_TIMEOUT_MS` | 30 s (server invocations and server-rooted link hops; a command-mode chain, link hops included, is uncapped) |
| Response streaming | `HTTP_STREAM_TIMEOUT_MS` | off (an HTTP response body streams on after its head, which `GUEST_TIMEOUT_MS` stops at) |
| HTTP connections | `HTTP_HEADER_TIMEOUT_MS`, `HTTP_IDLE_TIMEOUT_MS`, `HTTP_SEND_TIMEOUT_MS`, `HTTP_MAX_CONNECTIONS` | 30 s to send a first request's head, 75 s idle, 30 s waiting on a client that stopped reading, and at most twice the gate's slots |
| WebSocket connections | `WEBSOCKET_MAX_CONNECTIONS`, `WEBSOCKET_MAX_MESSAGE_BYTES` | 10 s to finish a handshake, at most 1024 connections counted from accept, and messages of at most 1 MiB. Each connection runs one message at a time, including while its guest loads. |
| Linear memory | `MAX_MEMORY_BYTES` | 256 MiB |
| Instruction budget | `MAX_FUEL` | off (`0`) |
| Preemption granularity | `EPOCH_TICK_MS` | 10 ms |
| Dispatch nesting | `MAX_DISPATCH_DEPTH` | 8 |

Each blob read, write, copy, or rename is held to its backend's limit, 256 MiB by default, which no variable sets. A write past it fails as `invalid` while it streams, and a read selecting more bytes or a copy or rename of a larger object fails as `invalid` before its bytes are read, so one call cannot make the host buffer more.

A SQL query's result is held to its backend's limit the same way, 256 MiB by default. A result past it fails as `invalid` before the guest receives a row.

Epoch interruption preempts CPU-bound guests, so an infinite loop cannot hold an executor thread past the timeout. Pool ceilings (`POOL_MAX_INSTANCES` and friends) cap aggregate resource use across concurrent requests.

## Filesystem: mounts

Mounts are the only filesystem doorway ([details](guides/multi-guest-deployments.md#mounts-giving-guests-a-workspace)):

- Explicit: a `[[mount]]` in the manifest or `--mount` on the command line. No mount, no filesystem.
- **Read-only by default**; writes require an explicit `writable`.
- Scoped: the preopen is rooted at the mounted directory. Paths cannot traverse above it.
- Fixed at startup: each mount's path is canonicalised and its directory opened once, and every guest's preopen is that open directory. Moving or relinking a mount's path on the host while guests run changes nothing they see.
- Never beneath a writable mount: a mount at or beneath a writable mount's directory fails startup, told by `(device, inode)` rather than by path, whatever its own permission. A guest writing through the writable mount could rename, remove, or link anything there. Read-only mounts nest freely.
- Never over a backend's private directory: a linked host may declare directories its backend keeps from every guest (`Host::private_directories`), such as a VCS backend's mirrors. Assembly refuses a mount that shares, contains, or lies beneath one, read-only or not, whether or not any guest holds it. The comparison uses `(device, inode)` along each path's ancestry, so a symlink or a second spelling is the same directory. For this check, each declared path must resolve to an existing directory and each mount path must still name the directory Omnia opened at startup.
- Standing access: an unrestricted guest sees every deployment mount with the deployment's access. A guest with a grants table sees only the standing mounts its `mounts` list names, read-only unless it asks for write access. To share a writable directory across calls, mount it once, name it plainly for readers and set `writable = true` in the writers' grants. A second, read-only mount of the same directory is refused.
- Lent access: a caller may add a preopen to a call for a directory beneath one it holds. The lend can be writable only if the caller can write to it. The host keeps the directory handle, not just its path. The guest loader refuses path loads through a lent preopen, whatever its access.

## Model completions: lending, not granting ambient access

The `omnia:model` design extends capability thinking to LLM backends, which are effectively untrusted executors:

- The backend gets **no ambient access**. It can touch a filesystem tree only if the guest lends one through `grants.workspace` — and that lend is a typed `wasi:filesystem` descriptor borrow from the guest's own preopen table, not a path string or integer handle a guest could forge. The host resolves it back to an authorized mount by identity, and hands the backend the open directory it resolved to, never a path: a guest can rearrange its mount while the completion runs, so a backend's processes are bound to that directory. What a backend's worker reaches beyond that lend — the hosts its commands connect to, the toolchain directories it reads, the variables it carries — is the lend's `worker` grant, spelled by the guest per completion and held by the host to its shape and its `egress` to the guest's `hosts`, never a deployment-wide setting: a target that knows it runs `cargo` names `~/.rustup` and the crates registry, and nothing else is opened.
- Host-injected tools (`read`, `list`, `write`) are **served and bounded by the host**: the names are reserved, and the backend can only execute them through the host's `ToolHost`, which requires the workspace grant and enforces read/listing bounds (genai advertises `read`/`list` when a workspace is lent; `write` stays unadvertised). Guest-declared function tools are answered by the guest itself over the completion session's streams; the backend forwards each call through the host, which enforces the declared-name allowlist, size cap, and timeout. Guests cannot impersonate the injected tools (reserved names are rejected).
- The **host does not validate the answer**. `format` only steers the provider, so the answer is model output the guest must not trust until it judges it: through `check`, or `Question<T>`, which accepts only a candidate that deserializes as the guest's type and passes its closure.
- Session limits bound runaway tool loops: a call budget and per-call timeout (`exhausted`) and a per-result size cap (`invalid`); the cursor backend additionally cancels its bridge-managed run (`CancelRun`) on timeout or when a session tool call fails hard. Its tool-callback channel is loopback-only and bearer-authenticated, and callbacks route through the same host-enforced `ToolHost::call_tool` path as genai's session tools.

The net effect: a prompt-injected or misbehaving model session is confined to the lent workspace and the granted tools, exactly as a guest is confined to its linked interfaces.

## What Omnia does not protect against

Honest limits, so you can layer the right controls on top:

- **A declared load runs under its entry, not the loader.** A guest whose `interfaces` reach `omnia:plugins` may load any declared guest its `guests` name, and that guest runs under its own entry's grants, however they compare with the loader's. A `path` or `release` load is held to the loader: a `path` lies beneath one of its `mounts`, and the guest admitted runs within its grants. A `release` the deployment routes is fetched from its route, whatever the loader's grants say. Only a `registry` the load names is held to the loader's `hosts`, at every hop of its fetch.
- **`hosts` holds names, not where they lead.** A list matches plain host names, and `*` matches every one. It refuses a host spelled as an address, but not a name that resolves to an internal address, such as `localhost`, a cloud metadata host name, or a granted name whose DNS record is rebound. It names no port. Hold ports and resolved addresses at the infrastructure layer (network policies, egress proxies).
- **What an `omnia:vcs` backend's programs reach is the backend's to hold.** A backend holds each local address a `clone`, `fetch`, or `push` dials to the guest's mounts, as it checks the address before anything runs. A backend that runs a program at a place, as `git` does, also reaches whatever that program reads there, and a link a guest lays beneath a writable mount leads such a program out unless the backend bounds it. Each backend says which it does, as [`omnia-git`](https://github.com/augentic/omnia-backends/tree/main/crates/git#trust) does. Where a backend does not bound its programs, leave `omnia:vcs` out of the `interfaces` of a guest whose reach must stay within its mounts.
- **Standing reach is per guest.** A guest's `hosts` hold its own requests alone. A link call or a `declared` load runs the callee under the callee's own grants, so a callee with wider reach acts further on its caller's behalf. A link call also gets the caller's live directory lends for the target at call start. Those lends are local to that call and do not disappear from it if the caller drops them while it runs. Keep a less-trusted guest's `guests` to callees whose reach you would give it.
- **The store is the operator's.** A release in the package store is served whoever wrote it and whatever registry a load names, and is never replaced while its file stands: the store is where the operator stages what a deployment may load — `wkg get` into it, or a plain copy — and removing a file is the one refresh. The runtime writes it on the deployment's word alone: a release the `registries` routing fetched is stored, one a load fetched from the `registry` it named is not, so a loading guest cannot plant what a later acquisition of the reference is served. Keep it under a directory no guest mount can write, which the runtime enforces, and no other user can.
- **An unrouted registry namespace is the caller's to route.** A `release` load whose reference the deployment's store lacks and `registries` routes nowhere — no package override, no namespace mapping, no `default_registry` — is fetched from the `registry` the load names: any `host[:port]` the loading guest's `hosts` reach, dialled by the host's `RegistryClient` rather than through `WasiHttp` (so a deployment that links no HTTP still has this egress path), with each request and redirect held to those `hosts`, and with the deployment's `auth` alone (its `[registry."<host>".oci]` settings, never the process environment or the Docker credential store). What it fetches is admitted for that load and never stored. The loader's reach is the deployment's routing plus, for the namespaces it leaves unrouted, any host a loader-importing guest's `hosts` reach; where such a guest is not the operator's own, give it a `hosts` list, set a `default_registry`, or route every namespace.
- **Backend credentials are host-side.** Guests never see connection strings, but any guest with the interface linked can use the backend's full capability (e.g. every bucket the Redis credential can reach). Scope service credentials to what the deployment needs.
- **Within one interface, granularity is the backend's.** No grant lists the buckets, topics, or config keys one guest may name. `omnia:keyvalue` does not partition buckets per guest: a deployment declares its buckets once, and every guest sharing the backend can open each of them. So every guest with key-value storage can read and replace what another stores there, the responses `omnia_sdk::http::cache` keeps included. A response one guest plants then answers another guest's identical request. `interfaces` decides whether a guest has the package at all.
- **Writable mounts are real writes.** A writable workspace lent to a model backend can be modified by the model. A read-only lend stays read-only to the model's processes too, since a backend lets them write the lend only beneath a writable mount. Review flows should mount read-only and route writes through validated tools.
- **Mount overlap is judged along each mount's own ancestry.** Startup and the loader identify a mount's directory and every directory above it by `(device, inode)`, which catches a second mount point of a mount's directory or of a directory above it. A mount that is a second view of a *subdirectory* beneath another mount — a bind mount of `code/out` at `/scratch`, say — presents as an unrelated directory and is not refused. What is written through the one shows through the other, so keep such views out of a deployment's mounts. The same holds for a backend's private directories, which are checked once, at assembly: a directory the host creates or moves later is not checked again.
- **Denial of service via legitimate traffic** is bounded per invocation, but request admission (rate limiting, auth) is upstream of the runtime. The HTTP trigger's connection limits and cap hold all clients together. One client can still open connections up to the cap, so limits for each client, such as connections or requests per address, belong in a proxy in front of the runtime.
- **Side channels** (timing, cache) are out of scope, as for most wasm runtimes.

Beyond these limits, known vulnerabilities that are not yet fixed are the open issues labelled `security` in [omnia](https://github.com/augentic/omnia/issues?q=is%3Aissue%20is%3Aopen%20label%3Asecurity) and [omnia-backends](https://github.com/augentic/omnia-backends/issues?q=is%3Aissue%20is%3Aopen%20label%3Asecurity).

## Defence-in-depth checklist

- [ ] Treat manifests and every artifact they name — pre-compiled ones above all — as trusted operator inputs; never build either from untrusted data
- [ ] Take only raw `.wasm` from less-trusted sources, and run it with minimal hosts and read-only mounts; declare such a guest as a `source.package`, or a `source.path` you leave unpinned, so the runtime itself refuses native code from it; never expect a package or a caller-named load to run `omnia compile` output; feed an embedder's `Runtime::register` raw wasm alone, and reach for `Verified::trusted` only for artifacts your own build produced
- [ ] Pin every `.bin` a manifest's `source.path` names — the pin is what admits it — and every other `[[guest]]` entry by `digest` wherever the artifact is known ahead of time; pin every `path` or `release` source whose bytes are known; treat an unpinned load's reported digest as the pin to commit
- [ ] Mount code read-only and keep writable state outside its directory. Name only code mounts in `plugins.paths`, and leave it empty if guests do not load by path
- [ ] Name a package store (`plugins.store`) outside every writable mount — the runtime refuses one beneath — and treat its contents as code: a release there loads on every start until it is removed
- [ ] Give the loader import only to worlds that genuinely request loads; keep loadable-plugin worlds free of it
- [ ] Set a `default_registry`, or route every namespace, in any deployment whose loader-importing components are not the operator's own; a namespace routed nowhere is fetched from whichever `registry` the load names
- [ ] Link only the interfaces each deployment's guests need
- [ ] Give each guest that calls out a `hosts` list naming only the hosts it needs, and hold ports and the addresses names resolve to in network policy
- [ ] State grants for every declared guest. Use a grants table for any guest you do not author, naming its packages one by one rather than by prefix. Set `[plugins.grants]` to narrow guests loaded by path or release further than their loader's own grants.
- [ ] Name in each such guest's `guests` only the guests it calls or loads, since a callee runs under its own grants
- [ ] Mount the minimum directory set, read-only unless writes are required
- [ ] Inherit only the host variables guests read (`[env] inherit`), and serve through `omnia:config` only the ones `CONFIG_KEYS` names; `*` in either hands every guest the whole process environment, credentials included
- [ ] Keep resource ceilings meaningful for the workload (don't blanket-raise timeouts and memory)
- [ ] Scope backend service credentials narrowly; prefer per-deployment credentials
- [ ] For model workloads, prefer read-only workspaces; treat `writable` lends as privileged
- [ ] Run the host container as non-root with a minimal image (see [Deploying Omnia](guides/deployment.md#container-images))
