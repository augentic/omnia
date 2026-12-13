use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use bytes::Bytes;
use omnia_core::HostView;
use omnia_wasi_types::page_size;
use wasmtime::component::{Access, Accessor, FutureReader, Resource, StreamReader};

use crate::generated::omnia::blobstore::container::{
    self as wit, ByteRange, Content, Host, HostContainer, HostContainerWithStore, Listing,
};
use crate::generated::omnia::blobstore::types::{self, Attributes, Conflict, ObjectEntry, Stored};
use crate::transfer::StagedPut;
use crate::{
    BlobStoreClient, Container, Error, Etag, Limits, ObjectMetadata, Precondition, Result,
    WasiBlobStore,
};

// Ends the cursor past a folded prefix. It sorts after every portable name
// under the prefix, so a backend skips them, but a name that continues past
// it still sorts after the cursor, so the host skips that name on resume.
const PAST_PREFIX: char = '\u{10FFFF}';

// The host's side of a guest's `container` handle. A backend's `Container`
// reports no name, so the handle keeps the one the guest opened.
#[derive(Clone, Debug)]
pub struct ContainerHandle {
    name: String,
    inner: Arc<dyn Container>,
}

impl ContainerHandle {
    pub fn push<T>(
        accessor: &Accessor<T, WasiBlobStore>, name: String, inner: Arc<dyn Container>,
    ) -> Result<Resource<Self>> {
        let handle = Self { name, inner };
        Ok(accessor.with(|mut store| store.get().table.push(handle))?)
    }

    fn lookup<T>(accessor: &Accessor<T, WasiBlobStore>, resource: &Resource<Self>) -> Result<Self> {
        Ok(accessor.with(|mut store| store.get().table.get(resource).cloned())?)
    }

    fn info(&self) -> Result<wit::ContainerMetadata> {
        let info = self.inner.info()?;
        Ok(wit::ContainerMetadata {
            name: self.name.clone(),
            created_at: (info.created_at > 0).then(|| millis(info.created_at)),
        })
    }

    pub async fn write(
        &self, name: String, data: Bytes, when: Option<Precondition>,
    ) -> Result<std::result::Result<Stored, Conflict>> {
        let written = self.inner.write_data(name, data, when).await?;
        Ok(written.map(Stored::from).map_err(Conflict::from))
    }

    async fn duplicate(
        &self, name: String, dest: &Self, dest_name: String, when: Option<Precondition>,
        limits: Limits,
    ) -> Result<std::result::Result<Stored, Conflict>> {
        let Some(object) = self.inner.object_info(name.clone()).await? else {
            return Err(self.missing(&name));
        };
        within(format_args!("`{name}` is"), object.size, limits)?;

        // one byte past the limit tells an object that grew since its size was
        // read, without copying it cut short
        let cap = limits.max_bytes.saturating_add(1);
        let Some(data) = self.inner.get_data(name.clone(), 0..cap).await? else {
            return Err(self.missing(&name));
        };
        within(format_args!("`{name}` grew to at least"), data.len() as u64, limits)?;
        dest.write(dest_name, data, when).await
    }

    fn missing(&self, name: &str) -> Error {
        Error::NotFound(format!("source object not found: {}/{name}", self.name))
    }

    // A backend lists every name under a prefix, so the host folds and limits.
    async fn list(
        &self, prefix: String, listing: Listing, after: Option<String>, limit: Option<u32>,
    ) -> Result<wit::Page> {
        let limit = page_size(limit)? as usize;
        let delimited = matches!(listing, Listing::Delimited);
        let mut objects = Vec::new();
        let mut common_prefixes: Vec<String> = Vec::new();
        let mut next = None;

        // a delimited cursor holds a `/` past the prefix only when its page
        // ended on a folded prefix, so every name under that prefix was listed
        let resumed = after
            .as_deref()
            .filter(|_| delimited)
            .and_then(|after| common_prefix(&prefix, after))
            .map(str::to_owned);
        let mut cursor = after;

        loop {
            let listed = self.inner.list_objects(prefix.clone(), cursor).await?;
            for object in listed.objects {
                let folded = if delimited { common_prefix(&prefix, &object.name) } else { None };
                let last = common_prefixes.last().map(String::as_str).or(resumed.as_deref());
                if folded.is_some() && folded == last {
                    continue;
                }
                if objects.len() + common_prefixes.len() == limit {
                    return Ok(wit::Page {
                        objects,
                        common_prefixes,
                        next,
                    });
                }
                if let Some(folded) = folded {
                    next = Some(format!("{folded}{PAST_PREFIX}"));
                    common_prefixes.push(folded.to_owned());
                } else {
                    next = Some(object.name.clone());
                    objects.push(object.into());
                }
            }
            match listed.next {
                Some(more) => cursor = Some(more),
                None => {
                    return Ok(wit::Page {
                        objects,
                        common_prefixes,
                        next: None,
                    });
                }
            }
        }
    }
}

// the folded prefix of `name`, through its first `/` past `prefix`
fn common_prefix<'a>(prefix: &str, name: &'a str) -> Option<&'a str> {
    let at = name.strip_prefix(prefix)?.find('/')?;
    Some(&name[..=prefix.len() + at])
}

// Retries when a write changes an object's size between `object_info` and
// `get_data`.
const MAX_GET_ATTEMPTS: usize = 4;

impl<T> HostContainerWithStore<T> for WasiBlobStore {
    fn name(
        mut host: Access<'_, T, Self>, self_: Resource<ContainerHandle>,
    ) -> wasmtime::Result<String> {
        Ok(host.get().table.get(&self_)?.name.clone())
    }

    fn info(
        accessor: &Accessor<T, Self>, self_: Resource<ContainerHandle>,
    ) -> impl Future<Output = Result<wit::ContainerMetadata>> + Send {
        std::future::ready(
            ContainerHandle::lookup(accessor, &self_).and_then(|handle| handle.info()),
        )
    }

    async fn get(
        accessor: &Accessor<T, Self>, self_: Resource<ContainerHandle>, name: String,
        range: Option<ByteRange>,
    ) -> Result<Option<Content>> {
        let container = ContainerHandle::lookup(accessor, &self_)?.inner;
        let limits = accessor.with(|mut store| store.get().client.limits());

        let mut fetched = None;
        for _ in 0..MAX_GET_ATTEMPTS {
            let Some(object) = container.object_info(name.clone()).await? else {
                return Ok(None);
            };
            let selected = bounds(range, object.size);
            let len = selected.end - selected.start;
            within(format_args!("reading `{name}` selects"), len, limits)?;

            // probe one byte past `object.size` when the selection reaches it,
            // so an object that grew in between is never cut short
            let end = selected.end.saturating_add(u64::from(reaches_end(range, object.size)));
            let Some(bytes) = container.get_data(name.clone(), selected.start..end).await? else {
                return Ok(None);
            };
            if bytes.len() as u64 == len {
                fetched = Some((object, bytes));
                break;
            }
        }
        let Some((object, bytes)) = fetched else {
            return Err(Error::Unavailable(format!(
                "`{name}` kept changing size while it was read"
            )));
        };
        let metadata = types::ObjectMetadata::from(object);

        // the bytes are all in hand, so `finished` resolves at once
        accessor.with(|mut store| {
            let resolved = std::future::ready(Ok::<_, wasmtime::Error>(Ok(())));
            let mut finished = FutureReader::new(&mut store, resolved)?;
            let data = match StreamReader::new(&mut store, bytes) {
                Ok(data) => data,
                Err(error) => {
                    finished.close(&mut store)?;
                    return Err(error.into());
                }
            };
            Ok(Some(Content {
                metadata,
                data,
                finished,
            }))
        })
    }

    fn put(
        mut host: Access<'_, T, Self>, self_: Resource<ContainerHandle>, name: String,
        size: Option<u64>, mut data: StreamReader<u8>, mut finished: FutureReader<Result<()>>,
        attributes: Attributes, when: Option<types::Precondition>,
    ) -> wasmtime::Result<FutureReader<Result<std::result::Result<Stored, Conflict>>>> {
        let limits = host.get().client.limits();
        let container = host.get().table.get(&self_)?.clone();

        // refuse what the backend cannot store
        let refused = no_attributes(&attributes).and_then(|()| {
            size.map_or(Ok(()), |size| within(format_args!("`{name}` was put as"), size, limits))
        });
        if let Err(refusal) = refused {
            data.close(&mut host)?;
            finished.close(&mut host)?;
            let reply = std::future::ready(Ok::<_, wasmtime::Error>(Err(refusal)));
            return FutureReader::new(&mut host, reply);
        }

        let when = when.map(Precondition::from);
        StagedPut::new(container, name, size, limits.max_bytes, when)
            .pipe(&mut host, data, finished)
    }

    async fn stat(
        accessor: &Accessor<T, Self>, self_: Resource<ContainerHandle>, name: String,
    ) -> Result<Option<types::ObjectMetadata>> {
        let container = ContainerHandle::lookup(accessor, &self_)?.inner;
        Ok(container.object_info(name).await?.map(Into::into))
    }

    async fn exists(
        accessor: &Accessor<T, Self>, self_: Resource<ContainerHandle>, name: String,
    ) -> Result<bool> {
        let container = ContainerHandle::lookup(accessor, &self_)?.inner;
        Ok(container.has_object(name).await?)
    }

    async fn delete(
        accessor: &Accessor<T, Self>, self_: Resource<ContainerHandle>, name: String,
        when: Option<String>,
    ) -> Result<std::result::Result<(), Conflict>> {
        let container = ContainerHandle::lookup(accessor, &self_)?.inner;
        let deleted = container.delete_object(name, when.map(Etag::from)).await?;
        Ok(deleted.map_err(Conflict::from))
    }

    async fn delete_many(
        accessor: &Accessor<T, Self>, self_: Resource<ContainerHandle>, names: Vec<String>,
    ) -> Result<()> {
        let container = ContainerHandle::lookup(accessor, &self_)?.inner;
        for name in names {
            container.remove(name).await?;
        }
        Ok(())
    }

    async fn clear(accessor: &Accessor<T, Self>, self_: Resource<ContainerHandle>) -> Result<()> {
        let container = ContainerHandle::lookup(accessor, &self_)?.inner;
        for name in container.names().await? {
            container.remove(name).await?;
        }
        Ok(())
    }

    async fn list(
        accessor: &Accessor<T, Self>, self_: Resource<ContainerHandle>, prefix: String,
        listing: Listing, after: Option<String>, limit: Option<u32>,
    ) -> Result<wit::Page> {
        ContainerHandle::lookup(accessor, &self_)?.list(prefix, listing, after, limit).await
    }

    async fn copy(
        accessor: &Accessor<T, Self>, self_: Resource<ContainerHandle>, name: String,
        dest: Resource<ContainerHandle>, dest_name: String, when: Option<types::Precondition>,
    ) -> Result<std::result::Result<Stored, Conflict>> {
        let source = ContainerHandle::lookup(accessor, &self_)?;
        let dest = ContainerHandle::lookup(accessor, &dest)?;
        let limits = accessor.with(|mut store| store.get().client.limits());
        source.duplicate(name, &dest, dest_name, when.map(Precondition::from), limits).await
    }

    async fn rename(
        accessor: &Accessor<T, Self>, self_: Resource<ContainerHandle>, name: String,
        dest: Resource<ContainerHandle>, dest_name: String, when: Option<types::Precondition>,
    ) -> Result<std::result::Result<Stored, Conflict>> {
        let source = ContainerHandle::lookup(accessor, &self_)?;
        let dest = ContainerHandle::lookup(accessor, &dest)?;
        let when = when.map(Precondition::from);

        // deleting the source would destroy the destination
        if source.name == dest.name && name == dest_name {
            let Some(object) = source.inner.object_info(name.clone()).await? else {
                return Err(source.missing(&name));
            };
            if let Some(when) = when
                && !when.holds(Some(&object.etag))
            {
                return Ok(Err(Conflict::from(Some(object.etag))));
            }
            return Ok(Ok(Stored::from(object.etag)));
        }

        let limits = accessor.with(|mut store| store.get().client.limits());
        let stored = source.duplicate(name.clone(), &dest, dest_name, when, limits).await?;
        if stored.is_ok() {
            source.inner.remove(name).await?;
        }
        Ok(stored)
    }

    fn drop(mut host: Access<'_, T, Self>, rep: Resource<ContainerHandle>) -> wasmtime::Result<()> {
        host.get().table.delete(rep)?;
        Ok(())
    }
}

// The half-open range `range` selects in an object of `size` bytes, clamped
// to the object, so the host asks a backend for no byte past the size it
// checked. A range past the end, or one that ends before it starts, is empty.
const fn bounds(range: Option<ByteRange>, size: u64) -> Range<u64> {
    let (start, end) = match range {
        None => (0, size),
        Some(ByteRange::Span((start, end))) => (start, if end < size { end } else { size }),
        Some(ByteRange::Offset(start)) => (start, size),
        Some(ByteRange::Suffix(len)) => (size.saturating_sub(len), size),
    };
    (if start < end { start } else { end })..end
}

// Whether `range` reaches or passes the end of an object of `size` bytes, so
// growing the object can add bytes to what `range` selects.
const fn reaches_end(range: Option<ByteRange>, size: u64) -> bool {
    match range {
        None | Some(ByteRange::Offset(_)) => true,
        Some(ByteRange::Suffix(len)) => len > 0,
        Some(ByteRange::Span((start, end))) => start < end && end > size,
    }
}

fn no_attributes(attributes: &Attributes) -> Result<()> {
    let Attributes {
        content_type,
        content_encoding,
        content_language,
        content_disposition,
        cache_control,
        metadata,
    } = attributes;
    let headers =
        [content_type, content_encoding, content_language, content_disposition, cache_control];
    if headers.iter().all(|header| header.is_none()) && metadata.is_empty() {
        return Ok(());
    }
    Err(Error::Unsupported("this backend stores no object attributes".to_owned()))
}

// Refuses a call that would make the host hold `bytes` past its backend's
// limit. `what` leads the refusal, as in "`doc` is".
fn within(what: fmt::Arguments<'_>, bytes: u64, limits: Limits) -> Result<()> {
    if bytes <= limits.max_bytes {
        return Ok(());
    }
    Err(Error::Invalid(format!(
        "{what} {bytes} bytes, past its backend's limit of {} bytes",
        limits.max_bytes
    )))
}

// a `Container` reports seconds, and the WIT carries milliseconds
const fn millis(seconds: u64) -> u64 {
    seconds.saturating_mul(1000)
}

impl From<types::Precondition> for Precondition {
    fn from(when: types::Precondition) -> Self {
        match when {
            types::Precondition::Absent => Self::Absent,
            types::Precondition::Matches(etag) => Self::Matches(etag.into()),
        }
    }
}

impl From<ObjectMetadata> for types::ObjectMetadata {
    fn from(object: ObjectMetadata) -> Self {
        Self {
            etag: object.etag.into(),
            name: object.name,
            size: object.size,
            modified_at: millis(object.modified_at),
            version: None,
            attributes: Attributes {
                content_type: None,
                content_encoding: None,
                content_language: None,
                content_disposition: None,
                cache_control: None,
                metadata: Vec::new(),
            },
        }
    }
}

impl From<ObjectMetadata> for ObjectEntry {
    fn from(object: ObjectMetadata) -> Self {
        Self {
            etag: object.etag.into(),
            name: object.name,
            size: object.size,
            modified_at: millis(object.modified_at),
        }
    }
}

impl From<Etag> for Stored {
    fn from(etag: Etag) -> Self {
        Self {
            etag: etag.into(),
            version: None,
        }
    }
}

impl From<Option<Etag>> for Conflict {
    fn from(current: Option<Etag>) -> Self {
        Self {
            current: current.map(Into::into),
        }
    }
}

impl Host for HostView<'_, dyn BlobStoreClient> {}

impl HostContainer for HostView<'_, dyn BlobStoreClient> {}
