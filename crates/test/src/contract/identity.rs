//! The `omnia:identity` rows, over an [`Identity`].
//!
//! A row that asks for a token takes the one scope the issuer serves. The
//! deployment must declare the identity the caller opens, and leave
//! [`UNDECLARED`] undeclared.

use std::time::Duration;

use omnia_sdk::identity::{self, AccessToken, Identity};

use super::{expect_code, is_code};

/// An identity the deployment does not declare.
pub const UNDECLARED: &str = "undeclared";

/// Runs every row of this module at once.
///
/// The rows that ask for a token share `identity` and `scope`.
/// [This module](crate::contract::identity) says what a deployment must provide.
///
/// # Panics
///
/// Panics when the backend breaks a row's rule.
pub async fn all(identity: &Identity, scope: &str) {
    futures::join!(undeclared(), issued(identity, scope), scopes(identity, scope));
}

/// Opening an identity the deployment does not declare fails with the code
/// `not-found`.
///
/// # Panics
///
/// Panics if [`UNDECLARED`] opens or fails with another code.
pub async fn undeclared() {
    let opened = identity::open(UNDECLARED).await;

    expect_code(opened, "not-found", "opening an undeclared identity");
}

/// A declared identity issues a token for `scope`, and the token's expiry
/// is in the future.
///
/// # Panics
///
/// Panics if no token is issued, the token is empty, or it has already
/// expired.
pub async fn issued(identity: &Identity, scope: &str) {
    let token = identity.token(&[scope]).await.expect("a token for one scope");

    live(&token, "one scope");
}

/// Asking for no scopes, or for two, either issues a token or fails with
/// the code `unsupported`.
///
/// The two are two copies of `scope`, the one scope the issuer serves.
///
/// # Panics
///
/// Panics if either call fails with another code, or a token it issues is
/// empty or already expired.
pub async fn scopes(identity: &Identity, scope: &str) {
    match identity.token(&[]).await {
        Ok(token) => live(&token, "no scopes"),
        Err(err) => assert!(is_code(&err, "unsupported"), "no scopes failed with `{err}`"),
    }
    match identity.token(&[scope, scope]).await {
        Ok(token) => live(&token, "two scopes"),
        Err(err) => assert!(is_code(&err, "unsupported"), "two scopes failed with `{err}`"),
    }
}

fn live(token: &AccessToken, call: &str) {
    assert!(!token.token.is_empty(), "{call} issued an empty token");
    assert!(token.expires_in() > Duration::ZERO, "{call} issued a token that has expired");
}
