# Omnia WASI VCS

This crate provides the version-control interface for the Omnia runtime: the `omnia:vcs` boundary a guest reaches repositories and working copies through, in the nouns git and jj share.

## Interface

Implements `omnia:vcs` ([`wit/vcs.wit`](wit/vcs.wit)), the interface the
SDK's `vcs` module binds, over one `VcsClient` per backend.

- A guest opens the repository or working copy at a `location`, and calls
  it through the `workspace` handle `open` returns. A place that holds none
  fails with `not-found`. `init` lays a repository down, and answers
  `occupied` where one already is.
- A `location` is a mount root the guest holds and a plain relative
  subpath, as `omnia:model`'s is. `init`, `add`, and `clone` lay its
  directory down where nothing stands. The host resolves it before any
  backend runs, and refuses:
  - a root that is not a mount, or a subpath that leads out of one, with
    `denied`;
  - a subpath that is not plainly spelled, or a name a file or a symlink
    holds where a directory would be laid down, with `invalid`;
  - a change beneath a read-only mount with `denied`.
- A backend works through a `Place`, an open directory handle beneath the
  mount that the host holds for the whole call. A guest that rearranges its
  tree meanwhile cannot redirect the call, and the backend never sees a
  descriptor.
- The backend receives the guest's `hosts` grants, including port limits,
  on `clone`, `fetch` and `push`. It must refuse a destination outside
  those grants with `denied` before connecting, including on redirects. A
  backend that checks just the name needs a grant without a port. A
  `fetch` or `push` remote is a name the repository records, so an address
  there is `not-found`.
- A local address, a path or a `file://` URL, is held to the guest's mounts
  instead. The backend locates each one the call would dial through
  `Place::locate`, and each further directory the dial reaches, such as
  the repository a `.git` file names:
  - one outside the mounts the guest holds, or a push's beneath no writable
    mount, is `denied` before anything runs;
  - one beneath a mount that holds no repository is `not-found`.

  A backend that runs a program at a place holds what the program reaches
  to the same mounts, or says in its own docs that it does not.
- A lookup that finds nothing is `none`, not an error. That covers a
  revision, a bookmark, a remote's bookmark, and the `head` of a workspace
  with no commits.
- `workspace.read` reads a plain relative path at a revision, even under
  a read-only mount. Unlike a read through the working copy, it returns
  the committed bytes without checkout conversions. A link returns its
  target, a directory or submodule `other`, and an absent path `none`.
  An unknown revision is `not-found`. The host refuses an invalid path
  before calling the backend. The backend refuses a file over the caller's
  byte limit before reading it. Both refusals are `invalid`.
- An outcome a guest acts on is a result of its own, not an `error`:
  - `init`, `add`, and `clone` into a place already taken answer
    `occupied`;
  - a merge that leaves conflicts answers `unmerged` naming their paths,
    and a merge into pending changes answers `unmerged` naming those,
    with nothing merged;
  - a push the remote moved past answers `diverged`, with the commit the
    repository last saw the remote's bookmark at.
- `log` and `status` answer a page of at most 1,000 entries, and its
  `next` cursor resumes the listing.
- `workspaces` is optional, and adds and removes a further workspace of a
  repository. `remotes` is optional, and clones, fetches, reads a remote's
  bookmark, and pushes. `WasiVcs` serves both.
- A backend picks a failure's case by returning an `omnia_wasi_vcs::Error`:
  - `NotARepository` and `NotFound` are `not-found`;
  - `Denied` is `denied`, for an address the guest's grants or mounts
    refuse, or a remote that refuses the caller;
  - `Invalid` is `invalid`, for a request that fails the same way if made
    again;
  - `Unsupported` is `unsupported`, for an interface the backend does not
    serve, a merge strategy it does not have, or a bookmark precondition it
    cannot check in the step that moves the bookmark;
  - `Access` is `unavailable`, for a remote that cannot be reached;
  - `Exists` is the `occupied` outcome of `init`, `add`, and `clone`;
  - `Pending` is a merge's `unmerged` outcome;
  - `Diverged` is a push's `diverged` outcome;
  - each of those three from any other call, `Other`, and any untyped
    failure are `other`.
- `set-bookmark` hands its precondition to `VcsClient::label`, which checks
  it and moves the bookmark as one step. A precondition that does not hold
  is the `conflict` outcome, with the commit the bookmark points at.
- The host answers `unsupported` for what `VcsClient` cannot express yet: a
  `log` with no base.

## Backend

There is no default backend: nothing in memory stands for a repository. A deployment that names no `WasiVcs` row links no `omnia:vcs` import, and a guest that imports it fails to instantiate there.

- **Production**: [`omnia-git`](https://github.com/augentic/omnia-backends/tree/main/crates/git) — the operator's `git` binary, one process per operation (see the [Production Backends guide](https://github.com/augentic/omnia/blob/main/docs/guides/production-backends.md)).
- **Tests**: a scripted `VcsClient` of the suite's own, set with `omnia_test::host::Backends::vcs`; the bundle holds `NoVcs` in the slot until then, so a deployment linking `WasiVcs` over the defaults fails to link.

A backend that keeps directories of its own, such as scratch space or mirrors, lists them in `VcsClient::private_directories`. Return each existing directory, resolved when the backend connects. The default lists none. Before any guest runs, the deployment refuses to start when a mount shares, contains, or lies beneath one of them, whether or not a guest holds that mount. The error names the mount and the directory.

## Usage

Add this crate to your `Cargo.toml` and name a backend in your runtime configuration:

```rust,ignore
use omnia_git::Client as Git;
use omnia_wasi_vcs::WasiVcs;

omnia::runtime!({
    hosts: {
        WasiVcs: Git,
    }
});
```

A guest opens a workspace with `omnia_sdk::vcs::open`, `init`, or `clone`, naming its location as a deployment-local path (`"."` the project mount, `"./.cache/repo"` beneath it), and calls the generated `Workspace` methods. `?` on an `occupied`, `unmerged`, or `diverged` outcome gives an `omnia_sdk::Error` of kind `Conflict` (a `409`, exit 5) under the outcome's name. The raw `omnia_sdk::vcs::{store, workspace, workspaces, remotes}` bindings take a lent `location` instead.

## License

MIT OR Apache-2.0
