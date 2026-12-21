//! `omnia:config`, the configuration a deployment sets for its guest.
//!
//! [`get`] reads a key as text. [`require`] and [`parse`] read it as a typed
//! value, and a [`Settings`](crate::Settings) struct loads a part's keys
//! together.

use std::fmt;
use std::str::FromStr;

pub use crate::bindings::imports::omnia::config::*;
use crate::{Error, Result};

/// The value set for `key`, or `None` when it is unset.
///
/// # Errors
///
/// The host's failure, under its code, when the configuration source does
/// not answer.
pub async fn get(key: &str) -> Result<Option<String>> {
    Ok(store::get(key.to_owned()).await?)
}

/// The value set for `key`, parsed as `T`.
///
/// # Errors
///
/// - [`ServerError`](crate::ErrorKind::ServerError) with the code `not-found` when `key`
///   is unset, or `other` when its value does not parse as `T`. Both are
///   transient, since an operator can fix the setting.
/// - The host's failure, under its code, when the configuration source does
///   not answer.
pub async fn require<T>(key: &str) -> Result<T>
where
    T: FromStr,
    T::Err: fmt::Display,
{
    parse(key).await?.ok_or_else(|| Error::server_error("not-found", format!("`{key}` is not set")))
}

/// The value set for `key` parsed as `T`, or `None` when it is unset.
///
/// # Errors
///
/// - [`ServerError`](crate::ErrorKind::ServerError) with the code `other` when the
///   value does not parse as `T`. It is transient, since an operator can fix
///   the setting.
/// - The host's failure, under its code, when the configuration source does
///   not answer.
pub async fn parse<T>(key: &str) -> Result<Option<T>>
where
    T: FromStr,
    T::Err: fmt::Display,
{
    get(key)
        .await?
        .map(|value| {
            value
                .parse::<T>()
                .map_err(|err| Error::server_error("other", format!("`{key}` is invalid: {err}")))
        })
        .transpose()
}
