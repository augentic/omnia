//! Imports and exports `omnia-test:native/stamp`, a package outside `wasi:` and
//! `omnia:` that a linked host declares and serves.

#![cfg(target_arch = "wasm32")]

wit_bindgen::generate!({
    world: "native",
    path: "wit-native",
});

struct Native;

export!(Native);

impl exports::omnia_test::native::stamp::Guest for Native {
    fn stamp(target: String, message: String) -> String {
        format!("guest stamped {target}: {message}")
    }
}

impl Guest for Native {
    fn poke(message: String) -> String {
        crate::omnia_test::native::stamp::stamp("native", &message)
    }
}
