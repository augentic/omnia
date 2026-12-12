//! The linking example's router guest, which imports `example:link/echo`.
//!
//! It exposes a plain `run(message)` entry. The import is *not* satisfied by
//! this component: the host polyfills it, so calling it dispatches to the
//! guest that exports `echo` (here, `responder`).
//!
//! The router names its target with the leading argument (`"responder"`), which
//! the host reads and forwards through.

#![cfg(target_arch = "wasm32")]

wit_bindgen::generate!({
    world: "router",
    path: "guest-link/wit",
});

struct Router;

export!(Router);

impl Guest for Router {
    // the host reads the target, dispatches to a fresh responder, returns its result
    fn run(message: String) -> String {
        example::link::echo::echo("responder", &message)
    }

    // an arbitrary target: the path that reaches guests registered after startup
    fn run_to(target: String, message: String) -> String {
        example::link::echo::echo(&target, &message)
    }
}
