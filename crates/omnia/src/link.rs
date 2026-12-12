//! In-process guest linking through the calling store's [`Dispatcher`](omnia_core::Dispatcher).

mod polyfill;
mod signature;

use std::collections::BTreeSet;

use anyhow::Result;
use omnia_core::wasmtime::component::{Component, InstancePre, Linker};
use omnia_core::{Guest, GuestId, LinkSeam, StoreCtx};

/// Whether `interface` is under one of the runtime's built-in namespaces (`wasi:`, `omnia:`).
///
/// An import under one, or in a package a linked [`Host`](omnia_core::Host)
/// declares with [`Host::packages`](omnia_core::Host::packages), is a host
/// capability linked before any guest; an export under one is a trigger the
/// host drives. Everything else crosses between guests: the seam relays the
/// import to the target's export of the same name.
#[must_use]
pub fn is_host(interface: &str) -> bool {
    ["wasi:", "omnia:"].iter().any(|namespace| interface.starts_with(namespace))
}

#[derive(Default)]
pub struct InProcessLinks {
    host_packages: BTreeSet<String>,
}

impl InProcessLinks {
    pub const fn new(host_packages: BTreeSet<String>) -> Self {
        Self { host_packages }
    }

    pub(super) fn relays(&self, interface: &str) -> bool {
        !is_host(interface) && !self.host_packages.contains(omnia_core::wit_package(interface))
    }
}

impl<B: Send + 'static> LinkSeam<B> for InProcessLinks {
    fn instantiate_pre(
        &self, native_linker: &Linker<StoreCtx<B>>, id: &GuestId, component: &Component,
    ) -> Result<InstancePre<StoreCtx<B>>> {
        self.instantiate_with_relays(native_linker, id, component)
    }

    fn check(&self, guest: &Guest<B>, standing: &[&Guest<B>]) -> Result<()> {
        signature::check(self, guest, standing)
    }
}
