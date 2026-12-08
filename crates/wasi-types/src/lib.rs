#![doc = include_str!("../README.md")]

//! # WASI Types
//!
//! This crate owns `omnia:types`, the WIT every interface crate vendors, and
//! binds it once so every host shares one [`Error`]. It also holds the rules
//! the store hosts apply alike: [`page_size`], [`distinct`], [`Revision`],
//! and [`Precondition`].

mod revision;

#[expect(missing_docs, reason = "bindgen documents no host trait or linker function")]
mod generated {
    pub use self::omnia::types::types::Error;

    wasmtime::component::bindgen!({
        world: "imports",
        path: "wit",
        trappable_error_type: {
            "omnia:types/types.error" => Error,
        },
    });
}

use std::collections::HashSet;
use std::fmt;

use omnia_core::HostView;
use wasmtime::component::ResourceTableError;

pub use self::generated::Error;
pub use self::generated::omnia::types::types;
pub use self::revision::{Precondition, Revision};

const MAX_BYTES: u64 = 256 * 1024 * 1024;

/// What one guest call may make a host buffer, as a backend states it.
///
/// A host holds each call to its backend's [`Limits`]. A call past them
/// fails as [`Error::Invalid`].
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The most bytes one guest call may make the host buffer, 256 `MiB` by
    /// default.
    pub max_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self { max_bytes: MAX_BYTES }
    }
}

/// The most entries one page of a listing holds, whatever its `limit` asks
/// for.
pub const MAX_PAGE: u32 = 1_000;

/// The entries one page holds for a guest's `limit`.
///
/// No `limit` holds [`MAX_PAGE`], and a larger one is capped at it.
///
/// # Errors
///
/// A zero `limit` is [`Error::Invalid`].
pub fn page_size(limit: Option<u32>) -> Result<u32, Error> {
    match limit {
        Some(0) => Err(Error::Invalid("a listing limit must be at least 1".to_owned())),
        limit => Ok(limit.map_or(MAX_PAGE, |limit| limit.min(MAX_PAGE))),
    }
}

/// Check that a batch names each of its keys once.
///
/// # Errors
///
/// The first key given more than once is [`Error::Invalid`].
pub fn distinct<'a>(keys: impl IntoIterator<Item = &'a str>) -> Result<(), Error> {
    let mut seen = HashSet::new();
    let repeated = keys.into_iter().find(|key| !seen.insert(*key));
    repeated.map_or(Ok(()), |key| Err(Error::Invalid(format!("`{key}` is given more than once"))))
}

impl<C: ?Sized> types::Host for HostView<'_, C> {
    fn convert_error(&mut self, err: Error) -> wasmtime::Result<Error> {
        Ok(err)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for Error {}

// a backend picks the kind by returning an `Error`; any other failure is
// `other`, with its full context chain
impl From<anyhow::Error> for Error {
    fn from(err: anyhow::Error) -> Self {
        err.downcast::<Self>().unwrap_or_else(|err| Self::Other(format!("{err:#}")))
    }
}

impl From<wasmtime::Error> for Error {
    fn from(err: wasmtime::Error) -> Self {
        Self::Other(format!("{err:#}"))
    }
}

impl From<ResourceTableError> for Error {
    fn from(err: ResourceTableError) -> Self {
        Self::Other(err.to_string())
    }
}
