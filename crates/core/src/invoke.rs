//! The primitive that drives a fresh callee instance for every dispatched call.

use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinHandle;
use tracing::Instrument as _;
use wasmtime::Store;
use wasmtime::component::{ComponentExportIndex, Val};

use crate::chain::ChainCtx;
use crate::error::Error;
use crate::host::Backends;
use crate::mount::Reach;
use crate::registry::Guest;
use crate::runtime::{Runtime, Slot};
use crate::store::StoreCtx;
use crate::value::handle_kind;

pub struct FreshCall<B: 'static> {
    pub runtime: Runtime<B>,
    pub guest: Arc<Guest<B>>,
    pub export: ComponentExportIndex,
    pub results: usize,
    pub mounts: Arc<Reach>,
}

// The callee's store carries `ctx`, so nested hops count against the same
// chain, and drops when the call ends (instance-per-call). A root call's
// `slot` admits it for as long as that store lives, however the callee task
// ends.
pub async fn call_fresh<B: Backends>(
    call: FreshCall<B>, slot: Option<Slot>, args: Vec<Val>, ctx: ChainCtx, bound: Option<Duration>,
) -> Result<Vec<Val>, Error> {
    // own task, so the caller cannot starve the callee and an abandoned caller
    // aborts it; the bound wraps the whole call, as wasmtime's `run_concurrent`
    // docs recommend; the span `spawn` drops is re-entered for otel parenting
    let callee = async move {
        let FreshCall {
            runtime,
            guest,
            export,
            results,
            mounts,
        } = call;
        let mut ctx = runtime.store_ctx(&guest, ctx, None);
        ctx.base.mounts = mounts;
        let mut callee = Callee {
            store: runtime.build_store(ctx),
            _slot: slot,
        };
        let instance = guest
            .instance_pre()
            .instantiate_async(&mut callee.store)
            .await
            .map_err(Error::wasmtime)?;
        let func = instance.get_func(&mut callee.store, export).ok_or_else(|| {
            Error::trap(anyhow::anyhow!("export resolved before instantiation vanished"))
        })?;
        let mut out = vec![Val::Bool(false); results];
        func.call_async(&mut callee.store, &args, &mut out).await.map_err(Error::wasmtime)?;
        Ok(out)
    }
    .in_current_span();

    let mut callee = AbortOnDrop(tokio::spawn(callee));

    let out = match bound {
        Some(limit) => tokio::time::timeout(limit, &mut callee.0)
            .await
            .map_err(|_elapsed| Error::timeout(limit))?,
        None => (&mut callee.0).await,
    }
    .map_err(|error| Error::other(error.to_string()))??;

    if let Some(kind) = out.iter().find_map(handle_kind) {
        return Err(Error::invalid(format!("a {kind} handle cannot cross the link seam")));
    }

    Ok(out)
}

struct Callee<B: 'static> {
    // fields drop in declaration order, so the pool has the store's instance
    // back before the slot admits the next invocation
    store: Store<StoreCtx<B>>,
    _slot: Option<Slot>,
}

struct AbortOnDrop<T>(JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}
