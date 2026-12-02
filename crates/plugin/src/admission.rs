//! The privileged runtime half the loader drives, erased of the deployment's
//! backend type.

use futures::FutureExt as _;
use futures::future::BoxFuture;
use omnia_core::{
    Backends, Digest, Error, ErrorKind, Grants, GuestId, Policy, SourceSpec, WeakRuntime,
};

use crate::loader::{LoadConflict, Plugin};

/// The runtime's first-use, acquisition, and admission seams — erased of the
/// deployment's backend type so [`Plugins`](crate::Plugins) can live in the
/// runtime's extensions.
pub trait Admission: Send + Sync + 'static {
    /// Whether caller-named bytes may seat as `id` at all, asked before any
    /// are acquired; a name the deployment declares is refused.
    fn admits(&self, id: &GuestId) -> Result<(), Error>;

    /// Ensure the guest the deployment declares as `id` is loaded, and
    /// return its handle.
    fn guest(&self, id: &GuestId) -> BoxFuture<'static, Result<Plugin, Error>>;

    /// The bytes the exact `package` reference names, fetched through the
    /// runtime's registry source — from `endpoint`, held to `grants`, when
    /// the deployment's routing leaves the namespace open.
    fn acquire(
        &self, package: &str, endpoint: Option<&str>, grants: &Grants,
    ) -> BoxFuture<'static, Result<Vec<u8>, Error>>;

    /// Admit caller-named `bytes` as `id`, held to `pin` and running under
    /// `grants`, and return the handle of the guest standing under `id`
    /// afterwards, or the conflict that kept the bytes out.
    fn admit_bytes(
        &self, id: GuestId, bytes: Vec<u8>, pin: Option<Digest>, grants: Grants,
    ) -> BoxFuture<'static, Result<Result<Plugin, LoadConflict>, Error>>;
}

// Weak: a strong handle would cycle through the extension.
impl<B: Backends> Admission for WeakRuntime<B> {
    fn admits(&self, id: &GuestId) -> Result<(), Error> {
        live(self)?.admits(
            id,
            &Policy::CallerNamed {
                pin: None,
                grants: &Grants::all(),
            },
        )
    }

    fn guest(&self, id: &GuestId) -> BoxFuture<'static, Result<Plugin, Error>> {
        let weak = self.clone();
        let id = id.clone();
        async move { live(&weak)?.guest(&id).await.map(|guest| Plugin::of(&guest)) }.boxed()
    }

    fn acquire(
        &self, package: &str, endpoint: Option<&str>, grants: &Grants,
    ) -> BoxFuture<'static, Result<Vec<u8>, Error>> {
        let weak = self.clone();
        let spec = SourceSpec::package(package);
        let endpoint = endpoint.map(str::to_owned);
        let grants = grants.clone();
        async move { live(&weak)?.acquire(&spec, endpoint.as_deref(), &grants).await }.boxed()
    }

    fn admit_bytes(
        &self, id: GuestId, bytes: Vec<u8>, pin: Option<Digest>, grants: Grants,
    ) -> BoxFuture<'static, Result<Result<Plugin, LoadConflict>, Error>> {
        let weak = self.clone();
        async move {
            let runtime = live(&weak)?;
            let policy = Policy::CallerNamed { pin, grants: &grants };
            match runtime.admit_bytes(id.clone(), bytes, policy).await {
                Ok(guest) => Ok(Ok(Plugin::of(&guest))),
                Err(error) => match error.kind() {
                    ErrorKind::Conflict { found } => {
                        let current = runtime.registry().get(&id).map(|guest| Plugin::of(&guest));
                        Ok(Err(LoadConflict::new(found, current)))
                    }
                    _ => Err(error),
                },
            }
        }
        .boxed()
    }
}

fn live<B: Backends>(weak: &WeakRuntime<B>) -> Result<omnia_core::Runtime<B>, Error> {
    weak.upgrade().ok_or_else(|| Error::other("the runtime has shut down"))
}
