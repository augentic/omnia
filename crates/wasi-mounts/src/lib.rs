#![doc = include_str!("../README.md")]

use std::marker::PhantomData;
use std::sync::Arc;

use omnia_core::{Backends, ErrorKind, Host, MountLend, StoreCtx};
use omnia_wasi_types::{Error, types};
use wasmtime::component::{Access, Accessor, HasData, Linker, Resource};
use wasmtime_wasi::filesystem::Descriptor;

use self::generated::omnia::mounts::lend;

mod generated {
    use std::sync::Arc;

    use omnia_core::MountLend;
    use omnia_wasi_types::Error;

    pub type Lending = Arc<MountLend>;

    wasmtime::component::bindgen!({
        world: "imports",
        path: "wit",
        imports: {
            default: store | trappable,
        },
        with: {
            "wasi:clocks": wasmtime_wasi::p3::bindings::clocks,
            "wasi:filesystem": wasmtime_wasi::p3::bindings::filesystem,
            "omnia:mounts/lend.lending": Lending,
            "omnia:types/types": omnia_wasi_types::types,
        },
        trappable_error_type: {
            "omnia:types/types.error" => Error,
        },
    });
}

/// Host-side service for lending preopens to a guest call.
#[derive(Debug)]
pub struct WasiMounts;

struct MountsData<B>(PhantomData<fn() -> B>);
struct MountsView<'a, B>(&'a mut StoreCtx<B>);

impl<B: Backends> HasData for MountsData<B> {
    type Data<'a> = MountsView<'a, B>;
}

impl<B: Backends> Host<B> for WasiMounts {
    fn add_to_linker(linker: &mut Linker<StoreCtx<B>>) -> anyhow::Result<()> {
        types::add_to_linker::<_, MountsData<B>>(linker, |store| MountsView(store))?;
        Ok(lend::add_to_linker::<_, MountsData<B>>(linker, |store| MountsView(store))?)
    }
}

impl<B: Backends> lend::HostWithStore<StoreCtx<B>> for MountsData<B> {
    fn lend(
        accessor: &Accessor<StoreCtx<B>, Self>, root: Resource<Descriptor>, subpath: String,
        target: String, name: String, writable: bool,
    ) -> impl Future<Output = Result<Resource<Arc<MountLend>>, Error>> {
        std::future::ready(accessor.with(|mut access| {
            access.get().0.lend_mount(&root, &subpath, target.into(), name, writable).map_err(
                |error| match error.kind() {
                    ErrorKind::Denied => Error::Denied(error.to_string()),
                    ErrorKind::NotFound => Error::NotFound(error.to_string()),
                    ErrorKind::Invalid => Error::Invalid(error.to_string()),
                    _ => Error::Other(error.to_string()),
                },
            )
        }))
    }
}

impl<B: Backends> lend::HostLendingWithStore<StoreCtx<B>> for MountsData<B> {
    fn drop(
        mut access: Access<'_, StoreCtx<B>, Self>, resource: Resource<Arc<MountLend>>,
    ) -> wasmtime::Result<()> {
        access.get().0.drop_mount_lend(resource)?;
        Ok(())
    }
}

impl<B> types::Host for MountsView<'_, B> {
    fn convert_error(&mut self, error: Error) -> wasmtime::Result<Error> {
        Ok(error)
    }
}

impl<B: Send> lend::Host for MountsView<'_, B> {}
impl<B> lend::HostLending for MountsView<'_, B> {}
