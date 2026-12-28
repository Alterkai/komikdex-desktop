//! The text of translation files, and finding a line in them.

use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use crate::project::read::{Title, Version};

/// A file larger than this is no translation.
const MAX_FILE: u64 = 20 * 1024 * 1024;
const MAX_TEXT: u64 = 20 * 1024 * 1024;
/// More than anyone reads through.
pub(crate) const SHOWN: usize = 200;

/// A translation that matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub path: PathBuf,
    /// The file name.
    pub file: String,
    pub title: String,
    /// Such as "Chapter 12"; empty for a file of the whole title.
    pub chapter: String,
    /// The line that matches best; empty when only the names do.
    pub line: String,
    /// Unix seconds.
    pub modified: i64,
    /// The same chapter has a newer or a chosen one.
    pub old: bool,
    /// All of it; `None` when this kind of file cannot be read here.
    pub text: Option<Arc<str>>,
}

/// Small letters without accents, so that both are found by either.
fn fold(text: &str) -> String {
    text.nfkd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .collect()
}

#[derive(Debug)]
pub(crate) struct Content {
    text: Option<Arc<str>>,
    /// The lines as compared, with where each is in the text.
    lines: Vec<(String, usize, usize)>,
}

impl Content {
    fn new(text: Option<String>) -> Self {
        let text: Option<Arc<str>> = text.map(Arc::from);
        let whole = text.as_deref().unwrap_or_default();
        let mut lines = Vec::new();
        for line in whole.lines().map(str::trim).filter(|line| !line.is_empty()) {
            let at = line.as_ptr() as usize - whole.as_ptr() as usize;
            lines.push((fold(line), at, at + line.len()));
        }
        Self { text, lines }
    }
}

/// A file that search knows.
#[derive(Debug)]
pub(crate) struct Doc {
    title: String,
    chapter: String,
    /// Title, chapter and file name as compared.
    names: String,
    version: Version,
    old: bool,
    content: Arc<Content>,
}

/// What was read, by when the file changed and its size, so that only what is new
/// is read again.
pub(crate) type Cache = HashMap<PathBuf, (i64, u64, Arc<Content>)>;

/// Reads every translation of the titles; what is gone leaves the cache.
pub(crate) fn index(titles: &[Title], cache: &mut Cache) -> Vec<Doc> {
    let mut kept = Cache::new();
    let mut docs = Vec::new();
    let mut add = |title: &str, chapter: &str, version: &Version, old: bool| {
        let content = match cache
            .remove(&version.path)
            .or_else(|| kept.get(&version.path).cloned())
        {
            Some((modified, size, content))
                if (modified, size) == (version.modified, version.size) =>
            {
                content
            }
            _ => Arc::new(Content::new(read(&version.path))),
        };
        kept.insert(
            version.path.clone(),
            (version.modified, version.size, content.clone()),
        );
        docs.push(Doc {
            title: title.to_string(),
            chapter: chapter.to_string(),
            names: fold(&format!("{title} {chapter} {}", version.name)),
            version: version.clone(),
            old,
            content,
        });
    };
    for title in titles {
        for chapter in &title.chapters {
            let stage = &chapter.translation;
            let current = stage.chosen.unwrap_or(0);
            for (nth, version) in stage.versions.iter().enumerate() {
                add(&title.name, &chapter.name, version, nth != current);
            }
        }
        for version in &title.notes {
            add(&title.name, "", version, false);
        }
    }
    *cache = kept;
    docs
}

/// Files that have every word of the query, in their names or their text: first
/// those with all of them in one line, then the newest. Also how many there are.
pub(crate) fn search(docs: &[Doc], query: &str, title: Option<&str>) -> (usize, Vec<Hit>) {
    let query = fold(query);
    let words: Vec<&str> = query.split_whitespace().collect();
    let mut found: Vec<(usize, &Doc, Option<usize>)> = docs
        .iter()
        .filter(|doc| title.is_none_or(|title| doc.title == title))
        .filter_map(|doc| {
            let lines = &doc.content.lines;
            let there = |word: &str| {
                doc.names.contains(word) || lines.iter().any(|(line, ..)| line.contains(word))
            };
            if !words.iter().all(|word| there(word)) {
                return None;
            }
            let score = |line: &str| words.iter().filter(|word| line.contains(**word)).count();
            // The first of the best lines.
            let best = lines
                .iter()
                .enumerate()
                .map(|(at, (line, ..))| (score(line), at))
                .filter(|(score, _)| *score > 0)
                .max_by_key(|(score, at)| (*score, std::cmp::Reverse(*at)));
            Some((best.map_or(0, |b| b.0), doc, best.map(|b| b.1)))
        })
        .collect();
    found.sort_by(|a, b| {
        let rank = |f: &(usize, &Doc, _)| (f.0, !f.1.old, f.1.version.modified);
        rank(b).cmp(&rank(a))
    });
    let hits = found.iter().take(SHOWN).map(|(_, doc, line)| {
        let text = &doc.content.text;
        let line = line.and_then(|at| {
            let (_, from, to) = doc.content.lines[at];
            Some(text.as_deref()?[from..to].to_string())
        });
        Hit {
            path: doc.version.path.clone(),
            file: doc.version.name.clone(),
            title: doc.title.clone(),
            chapter: doc.chapter.clone(),
            line: line.unwrap_or_default(),
            modified: doc.version.modified,
            old: doc.old,
            text: text.clone(),
        }
    });
    (found.len(), hits.collect())
}

fn read(path: &Path) -> Option<String> {
    let kind = path.extension()?.to_string_lossy().to_lowercase();
    if std::fs::metadata(path).ok()?.len() > MAX_FILE {
        return None;
    }
    match kind.as_str() {
        "txt" | "md" => Some(plain(&std::fs::read(path).ok()?)),
        "docx" => docx(&std::fs::read(path).ok()?),
        _ => None,
    }
}

/// Text as Windows programs save it: UTF-8, UTF-16 with a mark, or the old way.
fn plain(data: &[u8]) -> String {
    let wide = |data: &[u8], unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = data.chunks_exact(2).map(|b| unit([b[0], b[1]])).collect();
        String::from_utf16_lossy(&units)
    };
    match data {
        [0xff, 0xfe, rest @ ..] => wide(rest, u16::from_le_bytes),
        [0xfe, 0xff, rest @ ..] => wide(rest, u16::from_be_bytes),
        [0xef, 0xbb, 0xbf, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        data => match std::str::from_utf8(data) {
            Ok(text) => text.to_string(),
            Err(_) => data.iter().map(|b| western(*b)).collect(),
        },
    }
}

/// Windows-1252, of which only the quotes and dashes differ from Unicode in a way
/// that matters here.
fn western(byte: u8) -> char {
    match byte {
        0x85 => '…',
        0x91 => '‘',
        0x92 => '’',
        0x93 => '“',
        0x94 => '”',
        0x96 => '–',
        0x97 => '—',
        other => char::from(other),
    }
}

fn docx(data: &[u8]) -> Option<String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(data)).ok()?;
    let part = archive.by_name("word/document.xml").ok()?;
    let mut xml = Vec::new();
    part.take(MAX_TEXT).read_to_end(&mut xml).ok()?;
    Some(words_of(&String::from_utf8_lossy(&xml)))
}

/// The visible text of a Word document, one paragraph per line.
fn words_of(xml: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    // Text boxes are written twice, the second time for old programs.
    let mut twice = 0;
    let mut rest = xml;
    while let Some(open) = rest.find('<') {
        if inside && twice == 0 {
            unescape(&rest[..open], &mut out);
        }
        rest = &rest[open + 1..];
        let Some(close) = rest.find('>') else { break };
        let tag = &rest[..close];
        rest = &rest[close + 1..];
        let alone = tag.ends_with('/');
        let name = tag
            .split(|c: char| c.is_whitespace() || c == '/')
            .find(|part| !part.is_empty())
            .unwrap_or_default();
        match (tag.starts_with('/'), name) {
            (closing, "w:t") => inside = !closing && !alone,
            (false, "mc:Fallback") if !alone => twice += 1,
            (true, "mc:Fallback") => twice -= 1,
            (true, "w:p") | (false, "w:br" | "w:cr") if twice == 0 => out.push('\n'),
            // Also what sets the tabs of a style, which is no text.
            (false, "w:tab") if twice == 0 && !tag.contains("w:val") => out.push('\t'),
            _ => {}
        }
    }
    out.trim().to_string()
}

fn unescape(text: &str, out: &mut String) {
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let known = rest.find(';').filter(|end| *end < 12).and_then(|end| {
            let name = &rest[1..end];
            let number =
                |digits: &str, base| char::from_u32(u32::from_str_radix(digits, base).ok()?);
            let c = match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                _ => match name.strip_prefix('#')? {
                    hex if hex.starts_with('x') => number(&hex[1..], 16)?,
                    digits => number(digits, 10)?,
                },
            };
            Some((c, end))
        });
        match known {
            Some((c, end)) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
}

#[cfg(test)]
mod tests;
