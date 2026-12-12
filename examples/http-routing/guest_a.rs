//! A minimal HTTP guest that identifies itself as `a`.
//!
//! The deployment manifest (`omnia.toml`) routes the `/a` path prefix to this
//! guest.

#![cfg(target_arch = "wasm32")]

omnia_sdk::http::export!(router);

// a fallback answers every path under the prefix, which needs axum's own router
fn router() -> axum::Router {
    axum::Router::new().fallback(respond)
}

// `omnia.toml` passes the host's `HTTP_ADDR`, the address the server binds
// when set, so a guest can advertise its own endpoint
async fn respond() -> String {
    let addr = std::env::var("HTTP_ADDR").unwrap_or_else(|_| "unset".into());
    format!("http-routing example: guest a (HTTP_ADDR={addr})\n")
}
