//! Lend a directory to another guest for calls started while the lend lives.

use wasip3::filesystem::preopens;

pub use crate::bindings::imports::omnia::mounts::lend::Lending;
use crate::bindings::imports::omnia::mounts::lend::lend;
use crate::lend::resolve_lend;
use crate::{Error, Result};

/// Give `target` a preopen named `name` for calls started while the lend lives.
///
/// `path` is a deployment-local path beneath one of the caller's preopens.
/// Dropping the returned resource ends the lend for subsequent calls.
///
/// # Errors
///
/// Returns [`Error`] if no preopen answers `path`, the lender lacks the
/// requested access, or the host refuses the lend.
pub async fn lend_directory(
    path: &str, target: &str, name: &str, writable: bool,
) -> Result<Lending> {
    let directories = preopens::get_directories();
    let (root, subpath) = resolve_lend(&directories, path)
        .ok_or_else(|| Error::server_error("denied", format!("no preopen answers `{path}`")))?;
    Ok(lend(root, subpath.to_owned(), target.to_owned(), name.to_owned(), writable).await?)
}
