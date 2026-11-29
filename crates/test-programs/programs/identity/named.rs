//! Named identities through the `omnia_sdk` identity helpers: two declared
//! names issue distinct tokens, and a token's expiry arrives as the instant
//! it lapses.

#![cfg(target_arch = "wasm32")]

use std::time::Duration;

use omnia_sdk::Result;
use omnia_sdk::identity::{self, AccessToken, DEFAULT};

omnia_sdk::command::export!(scenario);

async fn scenario() {
    let default = token(DEFAULT, &["read"]).await.expect("default token");
    let reports = token("reports", &["read"]).await.expect("reports token");

    assert_ne!(default.token, reports.token, "each identity has its own token");
    // the stub's hour, less what passed before the guest read the clock
    let lifetime = Duration::from_secs(59 * 60)..=Duration::from_secs(3600);
    assert!(lifetime.contains(&reports.expires_in()), "lifetime {:?}", reports.expires_in());
}

async fn token(name: &str, scopes: &[&str]) -> Result<AccessToken> {
    identity::open(name).await?.token(scopes).await
}
