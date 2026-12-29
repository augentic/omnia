//! The fixture pipeline a consumer's `build.rs` drives.
//!
//! Guest programs are compiled to `wasm32-wasip3` components in a nested
//! cargo build, then `gen.rs` is generated with one path constant per
//! program plus a `foreach_<group>!` completeness macro per group.
//!
//! The nested build lands in `target/wasm32-fixtures`, a sibling of the outer
//! profile directory shared by every outer feature set, profile, and
//! build-script hash, so a version or toolchain bump rebuilds the fixtures
//! incrementally rather than leaving the previous tree behind under a
//! per-hash `OUT_DIR`. Because every outer feature set reads the same guests,
//! [`Components::features`] takes one fixed list.
//!
//! ```no_run
//! // build.rs
//! omnia_test::build::Components::in_workspace("../..")
//!     .package("test-programs")
//!     .scan("crates/test-programs/programs")
//!     .sync_examples("crates/test-programs/Cargo.toml")
//!     .track(["crates/test-programs/wit"])
//!     .build()
//!     .write_gen("gen.rs");
//! ```
//!
//! Programs are `[[example]]` targets of one package — listed with
//! [`Components::examples`] or discovered with [`Components::scan`] — or
//! `cdylib` packages compiled as the components they ship as, listed with
//! [`Components::packages`]. One build may draw from several sources, so the
//! shipped components and the programs that drive them land in one `gen.rs`;
//! [`Components::group`] names the source added just before it:
//!
//! ```no_run
//! // build.rs — each listed crate is a component under test, named
//! // ADAPTER_<NAME> with a foreach_adapter! arm; the programs under
//! // crates/test-programs/programs/<group>/ drive them.
//! omnia_test::build::Components::in_workspace("../..")
//!     .packages(["python", "typescript"])
//!     .group("adapter")
//!     .package("test-programs")
//!     .scan("crates/test-programs/programs")
//!     .sync_examples("crates/test-programs/Cargo.toml")
//!     .build()
//!     .write_gen("gen.rs");
//! ```
//!
//! The nested build is a no-op when the outer target is itself `wasm32`;
//! `gen.rs` then holds only its header.
//!
//! A check-only run, `cargo clippy` or rust-analyzer's check, never runs what
//! it compiles. It skips the nested `wasm32-wasip3` build and writes an empty
//! `<name>.wasm` stand-in per program under `OUT_DIR`. `gen.rs`, its
//! `foreach_<group>!` macros and any `include_bytes!` of an artifact still
//! compile.

mod components;
mod env;
mod render;

pub use components::{Built, Components, EXAMPLES_MARKER, Program};
