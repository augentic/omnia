//! The `omnia_test::contract::vault` rows over the `default` locker, all at
//! once, so the host's `omnia:vault` and its backend meet the contract.

#![cfg(target_arch = "wasm32")]

use omnia_sdk::vault::{DEFAULT, store};
use omnia_test::contract::vault;

omnia_sdk::command::export!(scenario);

async fn scenario() {
    let locker = store::open(DEFAULT.to_owned()).await.expect("open the default locker");

    futures::join!(
        vault::undeclared(),
        vault::replace(&locker),
        vault::absent(&locker),
        vault::delete_absent(&locker),
        vault::listing(&locker),
        vault::named(&locker),
        vault::portable(&locker),
    );
}
