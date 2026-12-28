//! The source images of one chapter folder.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::error::{Error, Result};

#[derive(Debug, Clone)]
pub struct PageFile {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    /// Modification time in nanoseconds since the epoch.
    pub modified: u128,
    /// Only these rows of the upright picture, from the first up to the second.
    pub part: Option<(u32, Option<u32>)>,
}

impl PageFile {
    pub(crate) fn rows(&self, from: u32, to: Option<u32>) -> Self {
        Self {
            part: Some((from, to)),
            ..self.clone()
        }
    }

    /// The size of what is used of a picture of this size.
    pub(crate) fn used(&self, (width, height): (u32, u32)) -> (u32, u32) {
        let (from, to) = self.span(height);
        (width, to - from)
    }

    pub(crate) fn span(&self, height: u32) -> (u32, u32) {
        let (from, to) = self.part.unwrap_or((0, None));
        let to = to.map_or(height, |to| to.min(height));
        (from.min(to), to)
    }
}

#[derive(Debug)]
pub struct PageList {
    pub pages: Vec<PageFile>,
    pub warnings: Vec<String>,
}

pub fn list_pages(dir: &Path) -> Result<PageList> {
    let mut pages = Vec::new();
    let mut warnings = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(Error::Folder)? {
        let entry = entry.map_err(Error::Folder)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let meta = std::fs::metadata(entry.path()).map_err(Error::Folder)?;
        // The descriptions a backup keeps beside its pages.
        let described = ["chapter.json", "manga.json"]
            .iter()
            .any(|n| name.eq_ignore_ascii_case(n));
        if is_junk(&name, &meta) || (described && meta.is_file()) {
            continue;
        }
        if meta.is_dir() {
            warnings.push(format!("Folder \"{name}\" di dalamnya tidak ikut dibaca."));
            continue;
        }
        let supported = entry.path().extension().is_some_and(|e| {
            ["jpg", "jpeg", "png", "webp"]
                .iter()
                .any(|s| e.eq_ignore_ascii_case(s))
        });
        if !supported {
            warnings.push(format!(
                "File \"{name}\" dilewati karena bukan jpg, png, atau webp."
            ));
            continue;
        }
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        pages.push(PageFile {
            path: entry.path(),
            name,
            size: meta.len(),
            modified,
            part: None,
        });
    }
    if pages.is_empty() {
        return Err(Error::NoPages);
    }
    pages.sort_by(|a, b| natural_cmp(&a.name, &b.name));
    warnings.sort();
    Ok(PageList { pages, warnings })
}

fn is_junk(name: &str, meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    let hidden = {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x2 != 0
    };
    #[cfg(not(windows))]
    let hidden = {
        let _ = meta;
        false
    };
    hidden
        || name.starts_with('.')
        || name.eq_ignore_ascii_case("thumbs.db")
        || name.eq_ignore_ascii_case("desktop.ini")
}

/// Digit runs compare as numbers (2 before 10), everything else ignoring case.
pub(crate) fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a, b);
    while let (Some(cx), Some(cy)) = (x.chars().next(), y.chars().next()) {
        let order = if cx.is_ascii_digit() && cy.is_ascii_digit() {
            let (nx, rest_x) = split_digits(x);
            let (ny, rest_y) = split_digits(y);
            (x, y) = (rest_x, rest_y);
            let (tx, ty) = (nx.trim_start_matches('0'), ny.trim_start_matches('0'));
            tx.len().cmp(&ty.len()).then_with(|| tx.cmp(ty))
        } else {
            (x, y) = (&x[cx.len_utf8()..], &y[cy.len_utf8()..]);
            cx.to_lowercase().cmp(cy.to_lowercase())
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    x.len().cmp(&y.len()).then_with(|| a.cmp(b))
}

fn split_digits(s: &str) -> (&str, &str) {
    s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()))
}

#[cfg(test)]
mod tests;
