//! The linking example's extra guest, which joins the deployment after startup.
//!
//! It exports `example:link/echo` like `responder`, but is *absent from the
//! deployment manifest*: it joins the running deployment through dynamic
//! registration (`Runtime::register`) and is then reachable via the same
//! host-mediated dispatch as any static guest (see `register.rs`).
//!
//! Its replies are tagged `from extra` so callers can distinguish it from the
//! responder — e.g. after a deregister + re-register upgrade swap.

#![cfg(target_arch = "wasm32")]

wit_bindgen::generate!({
    world: "responder",
    path: "guest-link/wit",
});

struct Extra;

export!(Extra);

impl exports::example::link::echo::Guest for Extra {
    fn echo(target: String, message: String) -> String {
        format!("{target} echoes from extra: {message}")
    }
}
