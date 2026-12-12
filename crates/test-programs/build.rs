//! Compiles every guest program under `programs/<capability>/` and generates
//! `gen.rs`, as `docs/guides/testing-policy.md` describes.

use omnia_test::build::Components;

fn main() {
    Components::in_workspace("../..")
        .package("test-programs")
        .scan("crates/test-programs/programs")
        .sync_examples("crates/test-programs/Cargo.toml")
        .track([
            "crates/test-programs/wit",
            "crates/test-programs/wit-native",
            "crates/test-programs/wit-skew",
            "crates/test-programs/wit-versioned",
            "crates/test-programs/src",
            "crates/test-programs/Cargo.toml",
        ])
        .build()
        .write_gen("gen.rs");
}
