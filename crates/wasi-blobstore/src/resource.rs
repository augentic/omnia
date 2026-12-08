use std::fmt::Debug;
use std::ops::Range;

use bytes::Bytes;
pub use omnia_core::FutureResult;
pub use omnia_wasi_types::{Precondition, Revision as Etag};

/// One container of objects, as a backend serves it to the host.
///
/// An [`Etag`] changes whenever an object's bytes change, and a backend that
/// keeps none of its own reports [`Etag::of`] the stored bytes. A
/// precondition is checked in the same step as the write or delete it
/// guards. A backend that cannot check one that way fails the call with
/// [`Error::Unsupported`](crate::Error::Unsupported).
pub trait Container: Debug + Send + Sync + 'static {
    /// Returns the metadata for the container.
    ///
    /// # Errors
    ///
    /// Returns an error if the container metadata cannot be retrieved.
    fn info(&self) -> anyhow::Result<ContainerMetadata>;

    /// The bytes of the object `name` in `range`, or `None` when the object is absent.
    ///
    /// The range is half-open and clamped to the object's length, so a range
    /// past the end, or one that ends before it starts, reads as empty.
    fn get_data(&self, name: String, range: Range<u64>) -> FutureResult<Option<Bytes>>;

    /// Store `data` as the object `name`, and with `when` only while it
    /// holds, returning the etag written.
    ///
    /// A precondition that does not hold changes nothing and returns the
    /// object's current etag, or `None` when the object is absent.
    fn write_data(
        &self, name: String, data: Bytes, when: Option<Precondition>,
    ) -> FutureResult<Result<Etag, Option<Etag>>>;

    /// One page of the objects whose names start with `prefix`, in name order.
    ///
    /// `after` is one of:
    ///
    /// - `None`, which starts at the first name;
    /// - the [`next`](Page::next) of this backend's previous page, which the
    ///   host passes back unchanged to resume that listing;
    /// - a bound the host made, which is exclusive in name order and need
    ///   not be any object's name. The page holds only names that sort after
    ///   it.
    ///
    /// A backend may answer every object in one page.
    fn list_objects(&self, prefix: String, after: Option<String>) -> FutureResult<Page>;

    /// Delete the object `name`, and with `when` only while it has that etag.
    ///
    /// Without `when`, deleting an absent object succeeds. An etag that does
    /// not match changes nothing and returns the object's current etag, or
    /// `None` when the object is absent.
    fn delete_object(
        &self, name: String, when: Option<Etag>,
    ) -> FutureResult<Result<(), Option<Etag>>>;

    /// Check if the object exists.
    fn has_object(&self, name: String) -> FutureResult<bool>;

    /// The metadata of the object `name`, or `None` when the object is absent.
    fn object_info(&self, name: String) -> FutureResult<Option<ObjectMetadata>>;
}

impl dyn Container {
    // every object's name, across every page of the listing
    pub(crate) async fn names(&self) -> anyhow::Result<Vec<String>> {
        let mut names = Vec::new();
        let mut after = None;
        loop {
            let page = self.list_objects(String::new(), after).await?;
            names.extend(page.objects.into_iter().map(|object| object.name));
            match page.next {
                Some(next) => after = Some(next),
                None => return Ok(names),
            }
        }
    }

    pub(crate) async fn remove(&self, name: String) -> anyhow::Result<()> {
        self.delete_object(name, None).await?.map_err(|current| {
            anyhow::anyhow!("a delete with no precondition conflicted with {current:?}")
        })
    }
}

/// A container's metadata, as [`Container::info`] reports it.
#[derive(Clone, Debug)]
pub struct ContainerMetadata {
    /// When the container was created, in seconds since the Unix epoch, or
    /// zero where the store records no time.
    pub created_at: u64,
}

/// An object's metadata, as [`Container::object_info`] reports it.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ObjectMetadata {
    /// The object's name.
    pub name: String,
    /// The object's size in bytes.
    pub size: u64,
    /// When the object's bytes were last written, in seconds since the Unix
    /// epoch.
    pub modified_at: u64,
    /// The etag of the object's stored bytes.
    pub etag: Etag,
}

impl ObjectMetadata {
    /// The metadata of the object `name`, holding `size` bytes written at
    /// `modified_at` with `etag`.
    #[must_use]
    pub const fn new(name: String, size: u64, modified_at: u64, etag: Etag) -> Self {
        Self {
            name,
            size,
            modified_at,
            etag,
        }
    }
}

/// One page of the objects [`Container::list_objects`] lists.
#[derive(Clone, Debug)]
pub struct Page {
    /// The objects on this page, in name order.
    pub objects: Vec<ObjectMetadata>,
    /// The `after` that resumes this backend's listing past this page, `None`
    /// on the last page.
    ///
    /// The host passes it back unchanged.
    pub next: Option<String>,
}
