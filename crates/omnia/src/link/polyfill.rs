//! Linker polyfill for host-mediated imports.

use std::iter::zip;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context as _, Result, bail, ensure};
use omnia_core::wasmtime::component::types::{ComponentExtern, ComponentInstance, ComponentItem};
use omnia_core::wasmtime::component::{Component, InstancePre, Linker, Type, Val, types};
use omnia_core::wasmtime::{self, Engine};
use omnia_core::{CallMounts, ChainCtx, Dispatcher, Grants, GuestId, StoreCtx};

use super::InProcessLinks;

impl InProcessLinks {
    pub(super) fn instantiate_with_relays<B: Send + 'static>(
        &self, native_linker: &Linker<StoreCtx<B>>, id: &GuestId, component: &Component,
    ) -> Result<InstancePre<StoreCtx<B>>> {
        let engine = native_linker.engine();
        let mut relay_linker = None;
        for (name, ComponentExtern { ty, .. }) in component.component_type().imports(engine) {
            let ComponentItem::ComponentInstance(instance) = ty else {
                continue;
            };
            if self.relays(name) {
                let linker = relay_linker.get_or_insert_with(|| native_linker.clone());
                define_relays(linker, engine, id, name, &instance)?;
            }
        }

        Ok(relay_linker.as_ref().unwrap_or(native_linker).instantiate_pre(component)?)
    }
}

fn define_relays<B: Send + 'static>(
    linker: &mut Linker<StoreCtx<B>>, engine: &Engine, id: &GuestId, name: &str,
    instance: &ComponentInstance,
) -> Result<()> {
    let mut interface = linker
        .instance(name)
        .map_err(anyhow::Error::from)
        .with_context(|| format!("defining host-mediated interface `{name}`"))?;
    let interface_name: Arc<str> = Arc::from(name);
    for (func, ComponentExtern { ty, .. }) in instance.exports(engine) {
        let ComponentItem::ComponentFunc(ty) = ty else {
            continue;
        };
        if let Err(kind) = plain_signature(&ty) {
            bail!(
                "guest `{id}` imports `{name}/{func}` whose signature carries a \
                 {kind}; only plain values cross the link seam"
            );
        }
        let interface_name = Arc::clone(&interface_name);
        let func_name: Arc<str> = Arc::from(func);
        let registered = if ty.async_() {
            interface.func_new_concurrent(func, move |accessor, _, params, results| {
                let interface_name = Arc::clone(&interface_name);
                let func_name = Arc::clone(&func_name);
                let origin = accessor.with(|mut access| Origin::of(access.data_mut(), params));
                Box::pin(async move {
                    relay(origin, &interface_name, &func_name, params, results)
                        .await
                        .map_err(wasmtime::Error::from_anyhow)
                })
            })
        } else {
            interface.func_new_async(func, move |store, _, params, results| {
                let interface_name = Arc::clone(&interface_name);
                let func_name = Arc::clone(&func_name);
                let origin = Origin::of(store.data(), params);
                Box::new(async move {
                    relay(origin, &interface_name, &func_name, params, results)
                        .await
                        .map_err(wasmtime::Error::from_anyhow)
                })
            })
        };
        registered.map_err(|err| {
            let err = anyhow::Error::from(err);
            let context = if err.to_string().contains("defined twice") {
                let package = omnia_core::wit_package(name);
                format!(
                    "polyfilling `{name}` function `{func}`: the host that links `{name}` \
                     must declare `{package}` in `Host::packages`"
                )
            } else {
                format!("polyfilling `{name}` function `{func}`")
            };
            err.context(context)
        })?;
    }
    Ok(())
}

// Read from the calling store before the future is built, so no store borrow
// crosses the dispatch.
struct Origin {
    guest: GuestId,
    grants: Arc<Grants>,
    chain: ChainCtx,
    dispatcher: Arc<dyn Dispatcher>,
    target: Option<(GuestId, CallMounts)>,
}

impl Origin {
    fn of<B>(data: &StoreCtx<B>, params: &[Val]) -> Self {
        let target = match params.first() {
            Some(Val::String(target)) => {
                let target = GuestId::from(target.as_str());
                let mounts = data.call_mounts(&target);
                Some((target, mounts))
            }
            _ => None,
        };
        Self {
            guest: data.guest().clone(),
            grants: data.grants(),
            chain: data.chain(),
            dispatcher: data.dispatcher(),
            target,
        }
    }
}

// One call: read the target from the leading argument, hold the caller to
// its grants, then call the target through the caller's dispatcher. Every
// argument, the target's included, is forwarded unchanged, since caller and
// callee share one interface.
async fn relay(
    origin: Origin, interface: &str, func: &str, params: &[Val], results: &mut [Val],
) -> Result<()> {
    let start = Instant::now();
    let Origin {
        guest,
        grants,
        chain,
        dispatcher,
        target,
    } = origin;

    let Some((target, mounts)) = target else {
        bail!(
            "call to `{interface}/{func}` must carry a leading string identity argument, found \
             {:?}",
            params.first()
        );
    };
    ensure!(
        grants.allows_guest(target.as_str()),
        "guest `{guest}` may not call `{target}` (call to `{interface}/{func}`): its grants \
         reach no such guest"
    );

    let out = dispatcher
        .invoke_with_mounts(
            chain,
            target.clone(),
            Some(interface.to_owned()),
            func.to_owned(),
            params.to_vec(),
            mounts,
        )
        .await?;
    ensure!(
        out.len() == results.len(),
        "`{target}` returned {} results for `{interface}/{func}`, which expects {}",
        out.len(),
        results.len(),
    );
    for (slot, value) in zip(results, out) {
        *slot = value;
    }

    let elapsed_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    tracing::debug!(
        target: "omnia_link::polyfill",
        target = %target,
        interface,
        func,
        elapsed_ms,
        "dispatched host-mediated call",
    );
    Ok(())
}

// names the kind of the first store-bound handle type the signature carries
fn plain_signature(func: &types::ComponentFunc) -> Result<(), &'static str> {
    func.params().map(|(_, ty)| ty).chain(func.results()).try_for_each(|ty| plain_type(&ty))
}

fn plain_type(ty: &Type) -> Result<(), &'static str> {
    match ty {
        Type::Own(_) | Type::Borrow(_) => Err("resource"),
        Type::Future(_) => Err("future"),
        Type::Stream(_) => Err("stream"),
        Type::ErrorContext => Err("error-context"),
        Type::List(list) => plain_type(&list.ty()),
        Type::FixedLengthList(list) => plain_type(&list.ty()),
        Type::Map(map) => plain_type(&map.key()).and_then(|()| plain_type(&map.value())),
        Type::Record(record) => record.fields().try_for_each(|field| plain_type(&field.ty)),
        Type::Tuple(tuple) => tuple.types().try_for_each(|ty| plain_type(&ty)),
        Type::Variant(variant) => {
            variant.cases().try_for_each(|case| case.ty.as_ref().map_or(Ok(()), plain_type))
        }
        Type::Option(option) => plain_type(&option.ty()),
        Type::Result(result) => result
            .ok()
            .as_ref()
            .map_or(Ok(()), plain_type)
            .and_then(|()| result.err().as_ref().map_or(Ok(()), plain_type)),
        Type::Bool
        | Type::S8
        | Type::U8
        | Type::S16
        | Type::U16
        | Type::S32
        | Type::U32
        | Type::S64
        | Type::U64
        | Type::Float32
        | Type::Float64
        | Type::Char
        | Type::String
        | Type::Enum(_)
        | Type::Flags(_) => Ok(()),
    }
}
