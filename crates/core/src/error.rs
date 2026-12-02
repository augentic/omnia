//! The one error loading and calling a guest fails with: [`Error`] and its [`ErrorKind`].

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use wasmtime::PoolConcurrencyLimitError;

use crate::digest::Digest;

/// Why the runtime could not acquire, admit, or call a guest.
///
/// - [`kind`](Self::kind) is what a caller matches on.
/// - It displays its detail alone. A guest loading through `omnia:plugins`
///   receives that detail under the kind's WIT case.
/// - A [`Trap`](ErrorKind::Trap) carries the rest of the guest's failure as
///   its [`source`](std::error::Error::source). The alternate form, `{:#}`,
///   displays that whole chain.
///
/// It is `Clone`, so every first use that shares a failed load receives the
/// failure.
#[derive(Clone, Debug)]
pub struct Error {
    kind: ErrorKind,
    detail: Detail,
}

#[derive(Clone, Debug)]
enum Detail {
    Message(String),
    // shown by its own top message, the rest of its chain the source
    Trap(Arc<anyhow::Error>),
}

impl Error {
    /// An error of `kind` whose detail is `message`.
    #[must_use]
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            detail: Detail::Message(message.into()),
        }
    }

    /// A [`NotFound`](ErrorKind::NotFound) error.
    #[must_use]
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::NotFound, message)
    }

    /// A [`Denied`](ErrorKind::Denied) error.
    #[must_use]
    pub fn denied(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Denied, message)
    }

    /// An [`Invalid`](ErrorKind::Invalid) error.
    #[must_use]
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Invalid, message)
    }

    /// An [`Unsupported`](ErrorKind::Unsupported) error.
    #[must_use]
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Unsupported, message)
    }

    /// An [`Unavailable`](ErrorKind::Unavailable) error.
    #[must_use]
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Unavailable, message)
    }

    /// An [`Other`](ErrorKind::Other) error.
    #[must_use]
    pub fn other(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Other, message)
    }

    pub(crate) fn conflict(found: Digest, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Conflict { found }, message)
    }

    pub(crate) fn timeout(limit: Duration) -> Self {
        Self::new(ErrorKind::Timeout(limit), format!("timed out after {limit:?}"))
    }

    pub(crate) fn trap(error: anyhow::Error) -> Self {
        Self {
            kind: ErrorKind::Trap,
            detail: Detail::Trap(Arc::new(error)),
        }
    }

    // A full pool is a sizing fault, so its message names the variable that
    // sizes the resource the pool ran out of, then wasmtime's own words.
    pub(crate) fn wasmtime(error: wasmtime::Error) -> Self {
        let Some(limit) = error.downcast_ref::<PoolConcurrencyLimitError>() else {
            return Self::trap(anyhow::Error::from(error));
        };
        let resource = PoolResource::from_message(&limit.to_string());
        let advice = match resource {
            Some(PoolResource::ComponentInstances) => ": every component instance is in use; set \
                                                       MAX_CONCURRENT_INVOCATIONS below \
                                                       POOL_MAX_INSTANCES to leave room for \
                                                       calls between guests, or raise \
                                                       POOL_MAX_INSTANCES"
                .to_owned(),
            Some(resource) => format!(
                ": every {} is in use; raise {}, or POOL_MAX_INSTANCES while it is unset",
                resource.noun(),
                resource.variable(),
            ),
            None => String::new(),
        };
        let message = format!("the instance pool is full{advice}: {limit}");
        Self::new(ErrorKind::PoolFull(resource), message)
    }

    /// What failed, for a caller to match on.
    #[must_use]
    pub const fn kind(&self) -> ErrorKind {
        self.kind
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.detail {
            Detail::Message(message) => f.write_str(message),
            Detail::Trap(error) if f.alternate() => write!(f, "{error:#}"),
            Detail::Trap(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.detail {
            Detail::Message(_) => None,
            Detail::Trap(error) => error.chain().nth(1),
        }
    }
}

/// What an [`Error`] failed on.
///
/// The first six are the cases of the `omnia:plugins` WIT error.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The source names nothing.
    ///
    /// No guest is registered or declared under the name, no file is at the
    /// path, or nothing routes the package or holds the release.
    NotFound,
    /// The deployment or the loading guest's grants do not allow it.
    Denied,
    /// The request or the bytes are invalid.
    ///
    /// Examples: a malformed reference, bytes that miss a declared pin or do
    /// not load as a component, or a store-bound handle in a call's results.
    Invalid,
    /// A valid request this runtime cannot serve.
    Unsupported,
    /// The file, the store, or the registry did not produce the bytes.
    ///
    /// A retry may succeed.
    Unavailable,
    /// Any other failure, such as a first-use load that panicked.
    Other,
    /// Caller-named bytes missed their pin, or the name is active under other bytes.
    Conflict {
        /// The digest of the bytes offered.
        found: Digest,
    },
    /// The instance pool had no room for the guest's instance.
    ///
    /// The concurrency gate admitted the invocation, but the pool had no free
    /// slot of a kind the instance takes. A retry can succeed once another
    /// invocation ends. It carries the resource the pool ran out of, `None`
    /// when it is one omnia does not size, such as wasmtime's GC heaps.
    PoolFull(Option<PoolResource>),
    /// The deadline passed before the call returned.
    ///
    /// It carries the limit the deadline was armed with last.
    Timeout(Duration),
    /// The guest could not be instantiated, or its call failed.
    Trap,
}

/// A resource the instance pool holds, each sized by a field of [`RuntimeOptions`](crate::RuntimeOptions).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PoolResource {
    /// Component instances, sized by [`pool_max_instances`](crate::RuntimeOptions::pool_max_instances).
    ComponentInstances,
    /// Core instances, sized by [`pool_total_core_instances`](crate::RuntimeOptions::pool_total_core_instances).
    CoreInstances,
    /// Linear memories, sized by [`pool_total_memories`](crate::RuntimeOptions::pool_total_memories).
    Memories,
    /// Tables, sized by [`pool_total_tables`](crate::RuntimeOptions::pool_total_tables).
    Tables,
    /// Async stacks, sized by [`pool_total_stacks`](crate::RuntimeOptions::pool_total_stacks).
    Stacks,
}

impl PoolResource {
    /// The environment variable that sizes the resource, such as `POOL_TOTAL_MEMORIES`.
    #[must_use]
    pub const fn variable(self) -> &'static str {
        match self {
            Self::ComponentInstances => "POOL_MAX_INSTANCES",
            Self::CoreInstances => "POOL_TOTAL_CORE_INSTANCES",
            Self::Memories => "POOL_TOTAL_MEMORIES",
            Self::Tables => "POOL_TOTAL_TABLES",
            Self::Stacks => "POOL_TOTAL_STACKS",
        }
    }

    const fn noun(self) -> &'static str {
        match self {
            Self::ComponentInstances => "component instance",
            Self::CoreInstances => "core instance",
            Self::Memories => "linear memory",
            Self::Tables => "table",
            Self::Stacks => "async stack",
        }
    }

    // wasmtime keeps the kind private, so it is read back from the message,
    // `maximum concurrent limit of {limit} for {kind} reached`
    fn from_message(message: &str) -> Option<Self> {
        let (_, kind) = message.strip_suffix(" reached")?.split_once(" for ")?;
        match kind {
            "component instances" => Some(Self::ComponentInstances),
            "core instances" => Some(Self::CoreInstances),
            "tables" => Some(Self::Tables),
            "fibers" => Some(Self::Stacks),
            kind if kind.starts_with("memory stripe ") => Some(Self::Memories),
            _ => None,
        }
    }
}

// The harness suite's `full_pool` reads every kind omnia sizes back from a
// real pool, which pins wasmtime's messages. A kind omnia does not size
// reaches no boundary.
#[cfg(test)]
mod tests {
    use super::{Error, PoolResource};

    #[test]
    fn unsized_kind() {
        let message = "maximum concurrent limit of 3 for GC heaps reached";
        assert_eq!(PoolResource::from_message(message), None);
    }

    // a trigger logs a trap with `{:#}`, so the alternate form carries its causes
    #[test]
    fn trap_chain() {
        let error = Error::trap(anyhow::anyhow!("out of fuel").context("instantiating"));
        assert_eq!(error.to_string(), "instantiating");
        assert_eq!(format!("{error:#}"), "instantiating: out of fuel");
        assert_eq!(format!("{:#}", anyhow::Error::from(error)), "instantiating: out of fuel");
    }
}
