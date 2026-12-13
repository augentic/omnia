#![doc = include_str!("../README.md")]

#[cfg(feature = "cranelift")]
mod compile;
mod options;

#[cfg(feature = "cranelift")]
pub use self::compile::compile;
pub use self::options::CompileOptions;
