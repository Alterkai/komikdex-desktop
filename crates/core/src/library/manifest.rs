//! The json files that describe a backup; the folder is the only record of it.

use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};

pub(crate) const FORMAT: u32 = 1;
pub(crate) const CHAPTER_FILE: &str = "chapter.json";
pub(crate) const MANGA_FILE: &str = "manga.json";
/// In the folder that holds the mangas of one WordPress site.
pub(crate) const SITE_FILE: &str = "situs.json";
/// Names of everything the app creates before it is complete.
pub(crate) const TEMP_PREFIX: &str = ".kdx-tmp-";
const MAX_JSON: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Manifest {
    pub format: u32,
    pub site: String,
    pub manga_id: String,
    pub manga_title: String,
    pub chapter_id: String,
    pub number: f64,
    #[serde(default)]
    pub title: String,
    pub group_id: Option<i64>,
    pub group_name: Option<String>,
    pub version: String,
    /// False when some pages could not be copied.
    pub complete: bool,
    /// In reading order.
    pub pages: Vec<ManifestPage>,
    /// Unix seconds; set once a newer copy took its place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct ManifestPage {
    pub entry: String,
    pub file: String,
    pub bytes: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct MangaManifest {
    pub format: u32,
    pub site: String,
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct SiteManifest {
    pub format: u32,
    pub site: String,
    pub name: String,
}

/// A file name that stays inside its folder.
fn is_plain(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && !name.contains(['/', '\\', ':'])
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_JSON {
        return None;
    }
    let data = std::fs::read(path).ok()?;
    // Editors on Windows like to add a byte order mark.
    serde_json::from_slice(data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data)).ok()
}

pub(crate) fn read_chapter(dir: &Path) -> Option<Manifest> {
    read_json::<Manifest>(&dir.join(CHAPTER_FILE))
        .filter(|m| m.format == FORMAT && m.pages.iter().all(|p| is_plain(&p.file)))
}

pub(crate) fn read_manga(dir: &Path) -> Option<MangaManifest> {
    read_json::<MangaManifest>(&dir.join(MANGA_FILE)).filter(|m| m.format == FORMAT)
}

pub(crate) fn read_site(dir: &Path) -> Option<SiteManifest> {
    read_json::<SiteManifest>(&dir.join(SITE_FILE)).filter(|m| m.format == FORMAT)
}

pub(crate) fn temp_name() -> String {
    format!("{TEMP_PREFIX}{:016x}", fastrand::u64(..))
}

/// Never leaves a half-written file behind under the real name.
pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> std::io::Result<()> {
    let data = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    let temp = path.with_file_name(temp_name());
    let written = std::fs::File::create(&temp)
        .and_then(|mut file| file.write_all(&data).and_then(|()| file.sync_all()))
        .and_then(|()| std::fs::rename(&temp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}
