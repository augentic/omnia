//! The guest grows its memory a page at a time until a growth is refused:
//! argv names the limit its memory must then equal.

// the memory intrinsics exist only on wasm32
#![cfg(target_arch = "wasm32")]

use core::arch::wasm32;
use std::hint::black_box;

omnia_sdk::command::export!(scenario);

const PAGE: usize = 65_536;

async fn scenario() {
    let arguments = wasip3::cli::environment::get_arguments();
    let [_, limit] = arguments.as_slice() else {
        panic!("expected `<limit>`; got {arguments:?}");
    };
    let limit: usize = limit.parse().expect("the limit is a byte count");

    // HACK: the SDK allocates after the scenario returns, exporting telemetry
    // and flushing stdout, and a memory grown to its limit has no room left.
    // A block freed here stays with the allocator, since wasm memory never
    // shrinks, so those allocations come from it.
    black_box(vec![0_u8; 1 << 20]);

    while wasm32::memory_grow(0, 1) != usize::MAX {}
    assert_eq!(wasm32::memory_size(0) * PAGE, limit, "memory grows to the limit and no further");
}
