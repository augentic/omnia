//! The seam between the guest registry and guest→guest linking.
//!
//! The registry owns guest lifecycle, and [`LinkSeam`] decides how a guest's
//! linked imports are satisfied. A deployment built without omnia's `link`
//! feature installs [`NoLinks`]. One built with it installs an implementation
//! whose polyfilled imports call through the calling store's
//! [`Dispatcher`](crate::Dispatcher).

use anyhow::Result;
use wasmtime::component::{Component, InstancePre, Linker};

use crate::registry::{Guest, GuestId};
use crate::store::StoreCtx;

/// Guest→guest linking as the registry drives it, over the backend bundle `B`.
#[doc(hidden)]
pub trait LinkSeam<B: 'static>: Send + Sync + 'static {
    /// Pre-instantiate a component without changing the native host linker.
    ///
    /// # Errors
    ///
    /// Returns an error if an import cannot be relayed or resolved.
    fn instantiate_pre(
        &self, native_linker: &Linker<StoreCtx<B>>, id: &GuestId, component: &Component,
    ) -> Result<InstancePre<StoreCtx<B>>>;

    /// Refuse `guest` when a linked function it shares with a guest in
    /// `standing` has another signature.
    ///
    /// The registry calls it as a late guest is published, passing every
    /// guest then registered, under the guest map's write lock. It must not
    /// call back into the registry. At assembly, each boot guest is checked
    /// against the boot guests before it.
    ///
    /// # Errors
    ///
    /// Returns an error naming both guests and the function when the two
    /// signatures differ.
    fn check(&self, guest: &Guest<B>, standing: &[&Guest<B>]) -> Result<()>;
}

/// The seam of a deployment built without omnia's `link` feature.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default)]
pub struct NoLinks;

impl<B: 'static> LinkSeam<B> for NoLinks {
    fn instantiate_pre(
        &self, native_linker: &Linker<StoreCtx<B>>, _id: &GuestId, component: &Component,
    ) -> Result<InstancePre<StoreCtx<B>>> {
        Ok(native_linker.instantiate_pre(component)?)
    }

    fn check(&self, _guest: &Guest<B>, _standing: &[&Guest<B>]) -> Result<()> {
        Ok(())
    }
}
