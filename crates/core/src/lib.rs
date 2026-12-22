//! Upload engine for KomikDex Desktop. Reports progress through [`Events`] and never prints.

pub mod api;
mod error;
mod events;
pub mod pages;
pub mod process;
pub mod rules;
mod secret;
#[cfg(test)]
mod test_images;

pub use error::{Error, PageFailure, Result};
pub use events::{Event, Events, no_events};
pub use secret::Secret;
pub use tokio_util::sync::CancellationToken;
