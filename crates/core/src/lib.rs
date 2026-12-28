//! Upload engine for KomikDex Desktop. Reports progress through [`Events`] and never prints.

pub mod api;
pub mod auth;
mod awake;
pub mod background;
mod database;
pub mod engine;
mod error;
mod events;
mod library;
pub mod pages;
pub mod process;
pub mod project;
pub mod rules;
pub mod schedule;
mod secret;
pub mod site;
#[cfg(test)]
mod test_images;
pub mod update;
pub mod upload;

pub use error::{Error, PageFailure, Result, SiteProblem};
pub use events::{Event, Events, no_events};
pub use secret::Secret;
pub use tokio_util::sync::CancellationToken;

pub(crate) fn hash_data(data: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(data))
}

/// Stable hex digest of several strings, for file names.
pub(crate) fn hash_hex(parts: &[&str]) -> String {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    for part in parts {
        hasher.update(part.len().to_le_bytes());
        hasher.update(part.as_bytes());
    }
    hex::encode(hasher.finalize())
}
