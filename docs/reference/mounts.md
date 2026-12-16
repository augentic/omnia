# Mount Lending Reference

`omnia:mounts/lend@0.1.0` lets a guest give a named directory preopen to a guest it calls. The preopen is additional to the callee's standing mounts. It does not change the callee's grants or the deployment's mount registry.

## Requirements

- Enable Omnia's `link` feature. Import `omnia_wasi_mounts::WasiMounts` and add `WasiMounts: WasiMounts` to the `hosts:` map in `omnia::runtime!`. With manual wiring, call `deployment.host::<WasiMounts>()?`. Neither an external backend nor the guest loader is required.
- The lender's `interfaces` grant includes `omnia:mounts` and the linked package it calls. Its `guests` grant reaches the target.
- The lender holds the root preopen and may ask for write access only if that preopen is writable. The callee needs no new grant to receive the preopen. To use an interface such as `omnia:model`, it still needs that interface in its own grants.

## Interface

`lend(root, subpath, target, name, writable)` returns a `lending` resource. `root` is a borrowed descriptor for a preopen the lender holds. An empty `subpath` lends the root; otherwise `subpath` is a relative path with no empty, `.` or `..` components. `name` is one path component and is the callee's preopen name.

Rust guests use `omnia_sdk::mounts::lend_directory(path, target, name, writable)`. It selects the longest held preopen name that matches `path` at a component boundary. The host opens the directory through that preopen, so moving or replacing its original host path does not redirect the lend.

A name or directory already held by the target or already lent to it by this invocation is `denied`. The host checks for conflicts again when a call starts, in case the target's registration has changed.

## Call lifetime

The link relay snapshots the invocation's live lends for the named target as it starts each call. Dropping a `lending` resource or ending the lending invocation removes it from later calls, not from a call already in flight. A call from another invocation gets only its own lends, if any. Lends are not forwarded automatically.

The callee can use the preopen for filesystem access, pass it to a model as a workspace, or use it for version control. A callee can also lend it onward under the same rules. For a version-control place on a lent mount, relative local addresses resolve beneath the held directory. The guest loader never loads code by path through a lent mount, even a read-only one.
