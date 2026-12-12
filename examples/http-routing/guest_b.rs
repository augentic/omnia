//! A minimal HTTP guest that identifies itself as `b`.
//!
//! The deployment manifest (`omnia.toml`) routes the `/b` path prefix to this
//! guest.

#![cfg(target_arch = "wasm32")]

omnia_sdk::http::export!(router);

fn router() -> axum::Router {
    axum::Router::new().fallback(respond)
}

async fn respond() -> &'static str {
    "http-routing example: guest b\n"
}
