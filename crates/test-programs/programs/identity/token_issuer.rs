//! The `omnia_test::contract::identity` rows over the `default` identity, so
//! the host's `omnia:identity` and its backend meet the contract.

#![cfg(target_arch = "wasm32")]

use omnia_sdk::identity::{self, DEFAULT};
use omnia_test::contract::identity as rows;

omnia_sdk::command::export!(scenario);

async fn scenario() {
    let identity = identity::open(DEFAULT).await.expect("open the default identity");
    // `read` is a scope the in-memory stub serves; an issuer passes one of its own
    let scope = "read";

    futures::join!(
        rows::undeclared(),
        rows::issued(&identity, scope),
        rows::scopes(&identity, scope),
    );
}
