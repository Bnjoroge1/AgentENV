#![allow(
    missing_docs,
    trivial_casts,
    unused_variables,
    unused_mut,
    unused_extern_crates,
    non_camel_case_types,
    unused_imports,
    unused_attributes
)]
#![allow(
    clippy::derive_partial_eq_without_eq,
    clippy::disallowed_names,
    clippy::too_many_arguments,
    // Generated signatures take `&PathBuf`/`&Vec`/`&String` by reference;
    // rewriting them is the generator's job, not a hand edit.
    clippy::ptr_arg,
    // `async_trait` puts `#[must_use]` on an already `#[must_use]` future.
    clippy::double_must_use
)]

pub const BASE_PATH: &str = "";
pub const API_VERSION: &str = "0.1.0";

#[cfg(feature = "server")]
pub mod server;

pub mod apis;
pub mod models;
pub mod types;

#[cfg(feature = "server")]
pub(crate) mod header;
