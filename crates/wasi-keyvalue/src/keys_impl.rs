use omnia_core::HostView;
use omnia_wasi_types::page_size;
use wasmtime::component::{Accessor, Resource};

use crate::bucket_impl::BucketHandle;
use crate::generated::omnia::keyvalue::keys::{Host, HostWithStore, Page};
use crate::{KeyValueClient, Result, WasiKeyValue};

impl<T> HostWithStore<T> for WasiKeyValue {
    async fn list(
        accessor: &Accessor<T, Self>, bucket: Resource<BucketHandle>, prefix: String,
        after: Option<String>, limit: Option<u32>,
    ) -> Result<Page> {
        let limit = page_size(limit)? as usize;
        let keys = BucketHandle::lookup(accessor, &bucket)?.keys().await?;
        Ok(page(keys, &prefix, after.as_deref(), limit))
    }
}

// A backend lists every key at once, so the host filters, orders, and pages.
fn page(mut keys: Vec<String>, prefix: &str, after: Option<&str>, limit: usize) -> Page {
    keys.retain(|key| key.starts_with(prefix) && after.is_none_or(|after| key.as_str() > after));
    keys.sort_unstable();
    let next = (keys.len() > limit).then(|| keys[limit - 1].clone());
    keys.truncate(limit);
    Page { keys, next }
}

impl Host for HostView<'_, dyn KeyValueClient> {}
