//! Plugin-only: load a host-only handler and `noseam`, a component that
//! exports no `ops`, and exit. This guest imports no `ops`, so nothing links
//! it to what it loads; the host drives the loaded echoer through
//! `Dispatcher` after the run. Admission does not require a linked export.
//! Argv names the guest and the digest boot recorded for it, which loading
//! its own name attests.

#![cfg(target_arch = "wasm32")]

use omnia_sdk::plugins::{self, Source};

omnia_sdk::command::export!(scenario);

async fn scenario() {
    // loading its own name attests it, with the digest boot recorded for its bytes
    let arguments = wasip3::cli::environment::get_arguments();
    let [_, own, digest] = arguments.as_slice() else {
        panic!("expected `<own name> <own digest>`; got {arguments:?}");
    };
    let itself = plugins::load(Source::Declared(own.clone()))
        .await
        .expect("the load runs")
        .expect("the running guest attests");
    assert_eq!(&itself.name, own);
    assert_eq!(&itself.digest, digest, "the guest attests the digest boot recorded");

    let plugin = plugins::load(Source::Declared("plugin".to_owned()))
        .await
        .expect("the load runs")
        .expect("a host-only handler loads without a linked import");
    assert_eq!(plugin.name, "plugin");

    let noseam = plugins::load(Source::Declared("noseam".to_owned()))
        .await
        .expect("the load runs")
        .expect("a component with no `ops` export loads");
    assert_eq!(noseam.name, "noseam");
}
