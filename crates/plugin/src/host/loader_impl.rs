use omnia_core::{Digest, ErrorKind};
use tracing::Instrument as _;
use wasmtime::component::Accessor;

use crate::host::generated::Error;
use crate::host::generated::omnia::plugins::{loader, types};
use crate::host::{WasiPlugins, WasiPluginsView};
use crate::loader::{LoadConflict, Plugin, no_plugins};
use crate::source::Location;

impl<T> loader::HostWithStore<T> for WasiPlugins {
    async fn load(
        accessor: &Accessor<T, Self>, source: types::Source,
    ) -> Result<Result<types::Plugin, types::Conflict>, Error> {
        let (from, pin) = source.into_parts();
        let (plugins, guest, grants, mounts) = accessor.with(|mut store| {
            let view = store.get();
            (view.plugins, view.guest, view.grants, view.mounts)
        });
        let plugins = plugins.ok_or_else(|| wire(&no_plugins(&from)))?;
        let pin = pin
            .map(|digest| digest.parse::<Digest>())
            .transpose()
            .map_err(|error| Error::Invalid(format!("{error:#}")))?;
        let span = tracing::info_span!("plugin-load", loader = %guest);
        let loaded = plugins
            .load(from, pin, &grants, &mounts)
            .instrument(span)
            .await
            .map_err(|error| wire(&error))?;
        Ok(loaded.map(|plugin| types::Plugin::from(&plugin)).map_err(types::Conflict::from))
    }
}

impl loader::Host for WasiPluginsView {}

// The orphan rule keeps this a fn rather than a `From`. A conflict reaches
// the guest as a `types::Conflict` before here, so the kinds the WIT error
// has no case for are `other`.
fn wire(error: &omnia_core::Error) -> Error {
    let detail = error.to_string();
    match error.kind() {
        ErrorKind::NotFound => Error::NotFound(detail),
        ErrorKind::Denied => Error::Denied(detail),
        ErrorKind::Invalid => Error::Invalid(detail),
        ErrorKind::Unsupported => Error::Unsupported(detail),
        ErrorKind::Unavailable => Error::Unavailable(detail),
        _ => Error::Other(detail),
    }
}

impl types::Source {
    fn into_parts(self) -> (Location, Option<types::Digest>) {
        match self {
            Self::Declared(name) => (Location::Declared(name), None),
            Self::Path(types::File { path, pin }) => (Location::Path(path), pin),
            Self::Release(types::Release {
                reference,
                registry,
                pin,
            }) => (
                Location::Registry {
                    package: reference,
                    endpoint: registry,
                },
                pin,
            ),
        }
    }
}

impl From<&Plugin> for types::Plugin {
    fn from(plugin: &Plugin) -> Self {
        Self {
            name: plugin.id().to_string(),
            digest: plugin.digest().to_string(),
            exports: plugin.exports().to_vec(),
        }
    }
}

impl From<LoadConflict> for types::Conflict {
    fn from(conflict: LoadConflict) -> Self {
        Self {
            found: conflict.found().to_string(),
            current: conflict.current().map(types::Plugin::from),
        }
    }
}
