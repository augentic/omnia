//! The `omnia:plugins` capability: the guest loader, which acquires a
//! guest's bytes inside the deployment's grant and admits them.

#![cfg(not(target_arch = "wasm32"))]

mod admission;
mod host;
mod loader;
mod registry;
mod source;
mod store;

pub use self::host::{WasiPlugins, WasiPluginsView};
pub use self::loader::{LoadConflict, Plugin, PluginLoader, Plugins};
pub use self::registry::RegistryClient;
pub use self::source::Location;
pub use self::store::{FsStore, NoStore, PackageStore, Reference};
