//! The linking example's responder guest, which exports `example:link/echo`.
//!
//! It declares no HTTP/messaging trigger, so the host never routes inbound
//! traffic to it directly: it is reached *only* when another guest's
//! host-mediated import is dispatched here (the `router` calls it).
//!
//! The host instantiates this guest fresh for every dispatched call
//! (instance-per-call) and discards it afterwards.

#![cfg(target_arch = "wasm32")]

wit_bindgen::generate!({
    world: "responder",
    path: "guest-link/wit",
});

struct Responder;

export!(Responder);

impl exports::example::link::echo::Guest for Responder {
    // `target` is the identity the host routed on, forwarded unchanged
    fn echo(target: String, message: String) -> String {
        format!("{target} echoes: {message}")
    }
}
