//! In-process guest linking through the calling store's [`Dispatcher`](omnia_core::Dispatcher).

mod polyfill;
mod signature;

use std::collections::BTreeSet;
use std::sync::{Mutex, PoisonError};

use anyhow::Result;
use omnia_core::{Guest, GuestId, LinkSeam, LoadedGuest, StoreCtx};
use wasmtime::Engine;
use wasmtime::component::{Component, Linker};

use self::polyfill::WiredLinks;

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
    // the bootstrap wiring; a late guest polyfills on a linker clone against a copy
    wired: Mutex<WiredLinks>,
}

impl InProcessLinks {
    pub const fn new(host_packages: BTreeSet<String>) -> Self {
        Self {
            host_packages,
            wired: Mutex::new(WiredLinks::new()),
        }
    }

    pub(super) fn relays(&self, interface: &str) -> bool {
        !is_host(interface) && !self.host_packages.contains(omnia_core::wit_package(interface))
    }
}

impl<B: Send + 'static> LinkSeam<B> for InProcessLinks {
    fn polyfill(
        &self, engine: &Engine, linker: &mut Linker<StoreCtx<B>>, guests: &[LoadedGuest],
    ) -> Result<()> {
        let mut wired = WiredLinks::new();
        for LoadedGuest { id, component, .. } in guests {
            polyfill::polyfill_component(self, engine, linker, id, component, &mut wired)?;
        }
        *self.wired.lock().unwrap_or_else(PoisonError::into_inner) = wired;
        Ok(())
    }

    fn polyfill_late(
        &self, engine: &Engine, linker: &mut Linker<StoreCtx<B>>, id: &GuestId,
        component: &Component,
    ) -> Result<()> {
        // a copy, so a linker clone's wiring never leaks into the bootstrap record
        let mut wired = self.wired.lock().unwrap_or_else(PoisonError::into_inner).clone();
        polyfill::polyfill_component(self, engine, linker, id, component, &mut wired)
    }

    fn check(&self, guest: &Guest<B>, standing: &[&Guest<B>]) -> Result<()> {
        signature::check(self, guest, standing)
    }
}
