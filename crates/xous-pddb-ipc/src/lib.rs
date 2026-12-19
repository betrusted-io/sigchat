pub mod api;
pub mod client;

pub use api::{Error, ErrorKind};
pub use client::{KeyHandle, OpenOptions, PddbClient};
