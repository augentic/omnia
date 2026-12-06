//! Compiles every guest program under `programs/<capability>/` to a
//! `wasm32-wasip3` component and generates `gen.rs`: one path constant per
//! program plus a `foreach_<capability>!` completeness macro per capability
//! directory, for the native side of this crate to `include!`.
//!
//! It then composes the key-value provider into the contract guest, and
//! appends that composite's path to `gen.rs`.
//!
//! The nested build compiles this same package for `wasm32`, running this
//! script again; `Components` is a no-op under that target, so the recursion
//! stops there. Composition skips the same way.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use omnia_test::build::{Built, Components};
use wac_graph::types::Package;
use wac_graph::{CompositionGraph, EncodeOptions};

fn main() {
    let built = Components::in_workspace("../..")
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
        .build();
    built.write_gen("gen.rs");
    compose(&built);
}

// the provider's exports fill the guest's imports, and the composite stays a command
fn compose(built: &Built) {
    if built.programs().is_empty() {
        return;
    }
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let path = plug_into(
        built,
        "keyvalue_provider",
        "keyvalue_state_store",
        &out_dir.join("keyvalue-plugged.wasm"),
    );
    let path = path.to_str().expect("composite path is UTF-8");
    let mut generated =
        OpenOptions::new().append(true).open(out_dir.join("gen.rs")).expect("gen.rs");
    writeln!(
        generated,
        "/// Path to `keyvalue_state_store` with `keyvalue_provider` composed into it.\n\
         pub const KEYVALUE_PLUGGED: &str = {path:?};"
    )
    .expect("gen.rs");
}

fn plug_into(built: &Built, plug: &str, socket: &str, out: &Path) -> PathBuf {
    let mut graph = CompositionGraph::new();
    let plug_id = register(&mut graph, plug, &built.artifact(program(built, plug)));
    let socket_id = register(&mut graph, socket, &built.artifact(program(built, socket)));
    wac_graph::plug(&mut graph, vec![plug_id], socket_id)
        .unwrap_or_else(|err| panic!("composing `{plug}` into `{socket}`: {err}"));
    let bytes = graph
        .encode(EncodeOptions::default())
        .unwrap_or_else(|err| panic!("encoding `{plug}` into `{socket}`: {err}"));
    fs::write(out, bytes).unwrap_or_else(|err| panic!("writing {}: {err}", out.display()));
    out.to_path_buf()
}

fn register(graph: &mut CompositionGraph, name: &str, path: &Path) -> wac_graph::PackageId {
    let package = Package::from_file(name, None, path, graph.types_mut())
        .unwrap_or_else(|err| panic!("reading {} as `{name}`: {err}", path.display()));
    graph.register_package(package).unwrap_or_else(|err| panic!("registering `{name}`: {err}"))
}

fn program<'a>(built: &'a Built, name: &str) -> &'a omnia_test::build::Program {
    built
        .programs()
        .iter()
        .find(|program| program.name == name)
        .unwrap_or_else(|| panic!("no guest program `{name}`"))
}
