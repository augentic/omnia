//! Traits implemented by WASI host crates (`wasi-*`).
//!
//! Each host crate provides a `WasiXxx` type implementing [`Host`] plus a
//! default backend type implementing [`Connect`].

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use futures::future::BoxFuture;
use wasmtime::component::{HasData, Linker, ResourceTable};

use crate::grants::Grants;
use crate::runtime::Runtime;
use crate::store::StoreCtx;

/// Result type for asynchronous host operations.
pub type FutureResult<T> = BoxFuture<'static, Result<T>>;

/// A deployment's backend bundle: what [`Runtime<B>`](Runtime) clones into
/// every store and every trigger server.
///
/// Implemented by every type with the shape, so a bound names the role
/// rather than its parts. The `runtime!` macro generates one bundle per
/// deployment; a hand-built bundle is any `Clone + Send + Sync + 'static`
/// type carrying the [`Provides`] impls its hosts need.
pub trait Backends: Clone + Send + Sync + 'static {}

impl<B: Clone + Send + Sync + 'static> Backends for B {}

/// A WASI host over the deployment's backend bundle `B`: linked into the
/// shared linker before instantiation, then run beside the guests.
///
/// The `runtime!` macro runs every linked host uniformly. A long-lived
/// trigger server (`WasiHttp`, `WasiMessaging`, `WasiWebSocket`) overrides
/// [`run`](Self::run) to loop on its transport until shutdown; a capability
/// host (`WasiKeyValue`, `WasiBlobStore`, `WasiOtel`) keeps the no-op
/// default, which resolves at once. A host serving a package outside `wasi:`
/// and `omnia:` lists it in [`packages`](Self::packages).
pub trait Host<B: Backends>: Send + Sync {
    /// The WIT packages (`namespace:name`) this host serves.
    ///
    /// Guest-to-guest linking leaves imports in these packages to the host,
    /// beside `wasi:` and `omnia:`. A host under `wasi:` or `omnia:` keeps the
    /// empty default. An entry that is not a WIT package name (`namespace:name`)
    /// fails when the host is linked.
    #[must_use]
    fn packages() -> &'static [&'static str] {
        &[]
    }

    /// Link the host's generated bindings into the deployment linker.
    ///
    /// # Errors
    ///
    /// Returns the linking error from the service's generated bindings.
    fn add_to_linker(linker: &mut Linker<StoreCtx<B>>) -> Result<()>;

    /// The directories this host's backend keeps from every guest.
    ///
    /// The deployment asks once, at assembly, before any guest runs. It
    /// refuses to start when a mount shares, contains, or lies beneath one
    /// of them, whether or not a guest holds that mount. Overlap is judged
    /// as [`MountRegistry::overlapping`](crate::MountRegistry::overlapping)
    /// judges it, bind-mount limit included.
    ///
    /// - Each must be an existing directory, or assembly fails.
    /// - A relative path resolves against the process's current directory.
    /// - A host whose backend keeps none keeps the empty default.
    #[must_use]
    fn private_directories(_backends: &mut B) -> Vec<PathBuf> {
        Vec::new()
    }

    /// Run the host until shutdown.
    ///
    /// A trigger server takes no new work once [`Runtime::shutdown`] is called.
    /// It waits for the work it already holds, then returns. A capability
    /// host returns at once.
    ///
    /// # Errors
    ///
    /// Returns an error if a trigger server cannot start, if its transport
    /// ends before the stop, or if its backend fails while it drains.
    fn run(_runtime: &Runtime<B>) -> impl Future<Output = Result<()>> + Send {
        async { Ok(()) }
    }
}

/// One host's linker-facing data assembly, carried in the type system.
///
/// [`Borrow`](Self::Borrow) is what the host borrows from the deployment's
/// backend bundle; [`view`](Self::view) assembles the linker-facing
/// [`HasData::Data`] view from that borrow, the store's resource table, and
/// the [`Grants`] of the guest the store runs.
/// The `runtime!` macro never derives names from the host type — everything
/// it needs rides these associated items.
///
/// A host over one client trait derives the impl with
/// [`#[derive(HostCtx)]`](derive@crate::HostCtx), naming the trait in
/// `#[host_ctx(client = ..)]`; its view is [`HostView`] over that trait object.
/// Given a bundle `B: Provides<Self>`, [`StoreCtx::view`] assembles the view
/// for every store. A host with another borrow shape, such as `WasiHttp`,
/// implements it by hand.
///
/// # Examples
///
/// ```
/// use omnia_core::{HostCtx, HostView, Provides, StoreCtx};
///
/// pub trait FooClient {}
///
/// /// Host-side service for `omnia:foo`.
/// #[derive(Debug, HostCtx)]
/// #[host_ctx(client = FooClient)]
/// pub struct WasiFoo;
///
/// #[derive(Clone)]
/// struct Backends<C: Clone>(C);
///
/// impl<C: FooClient + Clone + Send + Sync + 'static> Provides<WasiFoo> for Backends<C> {
///     fn borrow(&mut self) -> &dyn FooClient {
///         &self.0
///     }
/// }
///
/// fn view<C: FooClient + Clone + Send + Sync + 'static>(
///     store: &mut StoreCtx<Backends<C>>,
/// ) -> HostView<'_, dyn FooClient> {
///     store.view::<WasiFoo>()
/// }
/// ```
pub trait HostCtx: HasData {
    /// What this host borrows from the backend bundle.
    type Borrow<'a>;

    /// Assemble the linker-facing view from the borrow, the store's resource
    /// table, and the grants of the guest the store runs.
    ///
    /// A host whose backend reaches past the store, such as `WasiHttp`'s
    /// outbound requests, holds that reach to `grants`.
    fn view<'a>(
        borrow: Self::Borrow<'a>, table: &'a mut ResourceTable, grants: &'a Arc<Grants>,
    ) -> Self::Data<'a>;
}

/// The one bundle-accessor trait: a [`Backends`] bundle that yields host `H`'s
/// borrow.
///
/// `runtime!` deployments generate one impl per `hosts:` row; hand-built
/// bundles implement it directly.
pub trait Provides<H: HostCtx>: Backends {
    /// Borrow what host `H` needs from the bundle.
    fn borrow(&mut self) -> H::Borrow<'_>;
}

/// The linker-facing view of a host over one client: its backend and the
/// store's resource table.
///
/// A host that names its client in [`#[derive(HostCtx)]`](derive@crate::HostCtx)
/// has `HostView<'a, dyn XClient>` as its [`HasData::Data`]. A host function
/// borrows the view inside [`Accessor::with`], then reaches the backend
/// through [`client`](Self::client) and WIT resources through
/// [`table`](Self::table). [`StoreCtx::view`] assembles the view for each
/// borrow.
///
/// [`Accessor::with`]: wasmtime::component::Accessor::with
// `C: 'a` is not redundant: it makes `HostView<'a, dyn XClient>` default the
// object lifetime to `'a`, the same as the `&'a dyn XClient` it is built
// from, for a client trait with or without a `'static` bound.
pub struct HostView<'a, C: ?Sized + 'a> {
    /// The host's backend, borrowed from the deployment's bundle.
    pub client: &'a C,
    /// The store's resource table.
    pub table: &'a mut ResourceTable,
}

/// Connect a host backend resource during runtime startup.
pub trait Connect: Sized + Sync + Send {
    /// The options used to connect to the backend.
    type ConnectOptions: FromEnv;

    /// Connect to the resource.
    fn connect() -> impl Future<Output = Result<Self>> {
        async { Self::connect_with(Self::ConnectOptions::load_env()?).await }
    }

    /// Connect with the specified options.
    fn connect_with(options: Self::ConnectOptions) -> impl Future<Output = Result<Self>>;
}

/// Create backend connection options from environment variables.
///
/// An options struct derives the impl with
/// [`#[derive(FromEnv)]`](derive@crate::FromEnv), naming each field's
/// variable in `#[env(..)]`. The derive also emits inherent `load_env` and
/// `load_from` loaders, and a [`Default`] where every field has a `default`
/// or is an `Option`.
///
/// # Examples
///
/// ```
/// use omnia_core::FromEnv;
///
/// /// Options for an outbound client.
/// #[derive(Debug, FromEnv)]
/// pub struct ConnectOptions {
///     /// Connect timeout in seconds (`CLIENT_CONNECT_TIMEOUT`, default 10).
///     #[env(from = "CLIENT_CONNECT_TIMEOUT", default = "10")]
///     pub connect_timeout: u64,
///     /// Hosts the client may reach (`CLIENT_HOSTS`, comma-separated).
///     #[env(from = "CLIENT_HOSTS", with = omnia_core::env::list)]
///     pub hosts: Option<Vec<String>>,
/// }
///
/// let options = ConnectOptions::load_from(|name| match name {
///     "CLIENT_HOSTS" => Some("a.example, b.example".to_owned()),
///     _ => None,
/// })?;
/// assert_eq!(options.connect_timeout, 10);
/// assert_eq!(options.hosts, Some(vec!["a.example".to_owned(), "b.example".to_owned()]));
///
/// let err = ConnectOptions::load_from(|name| match name {
///     "CLIENT_CONNECT_TIMEOUT" => Some("soon".to_owned()),
///     _ => None,
/// })
/// .unwrap_err();
/// assert_eq!(
///     err.to_string(),
///     "`CLIENT_CONNECT_TIMEOUT` is invalid: invalid digit found in string"
/// );
/// # Ok::<(), anyhow::Error>(())
/// ```
pub trait FromEnv: Sized {
    /// Load connection options from environment variables.
    ///
    /// # Errors
    ///
    /// Returns an error if required environment variables are missing or invalid.
    fn load_env() -> Result<Self>;
}

/// Connection options for a [`Connect`] that needs none.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoOptions;

impl FromEnv for NoOptions {
    fn load_env() -> Result<Self> {
        Ok(Self)
    }
}
