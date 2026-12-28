//! Manga projects on this computer: what is in their folders, looking through the
//! translations, and the extra pages that chapters get when they are uploaded.

pub mod promo;
pub mod read;
pub mod text;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

pub use promo::{Inserts, Placement, Promo, Slot, arrange};
pub use read::{Chapter, Stage, StageKind, Title, Version};
pub use text::Hit;

use crate::engine::{Thumb, names};

/// The same for every way of writing a title.
pub fn title_key(title: &str) -> String {
    names::normalise(title)
}

/// What the engine keeps of it between runs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Settings {
    pub folder: Option<PathBuf>,
    pub hidden: bool,
    /// The version chosen where there are several, by [`read::pick_key`].
    pub picks: BTreeMap<String, PathBuf>,
    pub promos: Vec<Promo>,
    pub placement: Placement,
}

/// The project page.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Project {
    pub folder: Option<PathBuf>,
    /// The person does not want to see the page.
    pub hidden: bool,
    /// The folder is being read.
    pub busy: bool,
    pub error: Option<String>,
    pub titles: Arc<Vec<Title>>,
    pub search: TranslationSearch,
    pub promos: Vec<PromoItem>,
    pub placement: Placement,
}

/// The latest search through the translations.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TranslationSearch {
    pub query: String,
    /// The folder name of the only title looked in.
    pub title: Option<String>,
    pub busy: bool,
    /// All that match; `hits` has the first of them.
    pub total: usize,
    pub hits: Arc<Vec<Hit>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PromoItem {
    pub promo: Promo,
    pub thumb: Option<Thumb>,
}
