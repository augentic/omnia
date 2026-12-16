#![doc = include_str!("../README.md")]

use std::marker::PhantomData;
use std::sync::Arc;

use omnia_core::{
    Backends, Connect, ErrorKind, Grants, Host, HostCtx, MountLend, NoOptions, StoreCtx,
};
use omnia_wasi_types::{Error, types};
use wasmtime::component::{Access, Accessor, HasData, Linker, Resource};
use wasmtime_wasi::ResourceTable;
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
///
/// In `runtime!`, use `WasiMounts: WasiMounts` to link it without an external backend.
#[derive(Clone, Debug)]
pub struct WasiMounts;

impl Connect for WasiMounts {
    type ConnectOptions = NoOptions;

    fn connect_with(_options: NoOptions) -> impl Future<Output = anyhow::Result<Self>> {
        std::future::ready(Ok(Self))
    }
}

// Lending uses the store directly. This empty view lets runtime! wire it as
// an explicit host without borrowing any backend state.
impl HasData for WasiMounts {
    type Data<'a> = ();
}

impl HostCtx for WasiMounts {
    type Borrow<'a> = &'a Self;

    fn view<'a>(_host: &'a Self, _table: &'a mut ResourceTable, _grants: &'a Arc<Grants>) {}
}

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
