//! Compiles the guest the macro-expressed `cli-static` host embeds to a
//! `wasm32-wasip3` component, and names its artifact in `CLI_WASM`, which the
//! host's `guests:` entry reads with `env!`, so that example builds and runs
//! with no guest build step first.
//!
//! The other examples read their guests at start from `target/wasm32-wasip3`
//! and are built as their READMEs say.

fn main() {
    let built = omnia_test::build::Components::in_workspace("..")
        .package("example-guests")
        .examples(["cli-wasm"])
        .build();
    for program in built.programs() {
        println!("cargo:rustc-env={}={}", program.constant, built.artifact(program).display());
    }
}
