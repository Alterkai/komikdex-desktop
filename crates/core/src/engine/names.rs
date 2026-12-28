//! Reads the series, chapter number and title out of folder names. Pure, and
//! deliberately shy: an empty answer is better than a wrong one.

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Parsed {
    pub series: String,
    /// E.g. "12.5"; empty when absent or unclear.
    pub number: String,
    pub title: String,
}

const CHAPTER: &[&str] = &[
    "chapter", "chap", "chp", "ch", "c", "bab", "eps", "ep", "episode",
];
const VOLUME: &[&str] = &["volume", "vol", "v", "jilid"];
const SEASON: &[&str] = &["season", "s", "part"];
const SPECIAL: &[&str] = &[
    "extra", "omake", "bonus", "prolog", "prologue", "epilog", "epilogue", "special", "spesial",
    "oneshot",
];
/// Words that may trail a chapter number without being its title.
const ENDINGS: &[&str] = &["end", "tamat", "fin", "fix", "raw"];
/// Folders between a series and its chapters: look further up.
const PASS_THROUGH: &[&str] = &[
    "raw", "raws", "clean", "typeset", "final", "hasil", "chapter", "chapters", "bab",
];
/// Folders that hold many unrelated things: no series above here.
const STOP: &[&str] = &[
    "downloads",
    "download",
    "unduhan",
    "desktop",
    "documents",
    "dokumen",
    "pictures",
    "gambar",
    "onedrive",
    "users",
    "home",
    "komik",
    "komiks",
    "comic",
    "comics",
    "manga",
    "manhwa",
    "manhua",
    "webtoon",
    "upload",
    "uploads",
    "temp",
    "tmp",
    "newfolder",
    "folderbaru",
];

/// Case, punctuation, spacing and accents never make two titles different.
pub(crate) fn normalise(title: &str) -> String {
    title
        .nfkd()
        .filter(|c| !is_combining_mark(*c))
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Word,
    Num,
    Sep,
}

#[derive(Debug, Clone)]
struct Token {
    kind: Kind,
    start: usize,
    end: usize,
    lower: String,
}

impl Token {
    fn is_word_in(&self, list: &[&str]) -> bool {
        self.kind == Kind::Word && list.contains(&self.lower.as_str())
    }
}

fn tokens(text: &str) -> Vec<Token> {
    let mut out: Vec<Token> = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        if c.is_whitespace() {
            continue;
        }
        let mut end = start + c.len_utf8();
        let kind = if c.is_ascii_digit() {
            while let Some(&(i, next)) = chars.peek() {
                let decimal = matches!(next, '.' | ',')
                    && text[i + 1..].starts_with(|d: char| d.is_ascii_digit());
                if !next.is_ascii_digit() && !decimal {
                    break;
                }
                end = i + next.len_utf8();
                chars.next();
            }
            Kind::Num
        } else if c.is_alphabetic() {
            while let Some(&(i, next)) = chars.peek() {
                if !(next.is_alphabetic() || next == '\'' || is_combining_mark(next)) {
                    break;
                }
                end = i + next.len_utf8();
                chars.next();
            }
            Kind::Word
        } else {
            Kind::Sep
        };
        out.push(Token {
            kind,
            start,
            end,
            lower: text[start..end].to_lowercase(),
        });
    }
    out
}

/// Whether a bracketed note says nothing about the chapter.
fn is_tag(inner: &str) -> bool {
    let inner = inner.trim().to_lowercase();
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    inner.strip_prefix('v').is_some_and(digits)
        || inner.strip_suffix('p').is_some_and(digits)
        || inner.len() == 4
            && digits(&inner)
            && (inner.starts_with("19") || inner.starts_with("20"))
        || [
            "end", "tamat", "fix", "fixed", "raw", "raws", "digital", "hq", "hd", "indo", "id",
            "en", "eng", "jp", "sub indo", "color", "colored",
        ]
        .contains(&inner.as_str())
}

/// Drops release tags and turns underscores into spaces.
fn clean(name: &str) -> String {
    let mut out = String::new();
    let mut rest = name;
    while let Some(c) = rest.chars().next() {
        let close = match c {
            '[' => Some(']'),
            '{' => Some('}'),
            '【' => Some('】'),
            '(' => Some(')'),
            _ => None,
        };
        if let Some(close) = close
            && let Some(at) = rest.find(close)
        {
            let inner = &rest[c.len_utf8()..at];
            if c != '(' || is_tag(inner) {
                out.push(' ');
                rest = &rest[at + close.len_utf8()..];
                continue;
            }
        }
        out.push(if c == '_' { ' ' } else { c });
        rest = &rest[c.len_utf8()..];
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn trim_edges(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || "-–—:|.~,#_".contains(c))
}

/// Just a marker and its number, such as "Vol 3" or "Season 2".
fn is_only(name: &str, markers: &[&str]) -> bool {
    let tokens = tokens(name);
    tokens.first().is_some_and(|t| t.is_word_in(markers))
        && tokens.iter().filter(|t| t.kind == Kind::Word).count() == 1
}

fn is_generic(name: &str) -> bool {
    STOP.contains(&normalise(name).as_str())
}

fn tidy_series(text: &str) -> String {
    let text = trim_edges(text.trim_end_matches(['(', ' ']));
    if !text.chars().any(char::is_alphanumeric) {
        return String::new();
    }
    if text.contains(' ') {
        return text.to_string();
    }
    let hyphenated = text.matches('-').count() >= 2;
    text.replace('.', " ")
        .replace('-', if hyphenated { " " } else { "-" })
}

fn tidy_title(text: &str) -> String {
    let text = text.trim_start_matches(|c: char| c.is_whitespace() || "-–—:|.~,#_)".contains(c));
    let text = text.trim_end_matches(|c: char| c.is_whitespace() || "-–—:|~,#_(".contains(c));
    match text.chars().any(char::is_alphanumeric) {
        true => text.to_string(),
        false => String::new(),
    }
}

/// "012" is "12", "10,50" is "10.5"; more than two decimals is no chapter number.
fn tidy_number(text: &str) -> Option<String> {
    let text = text.replace(',', ".");
    let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
    let fraction = fraction.trim_end_matches('0');
    if fraction.len() > 2 || fraction.contains('.') || whole.len() > 6 {
        return None;
    }
    let whole = whole.trim_start_matches('0');
    let whole = if whole.is_empty() { "0" } else { whole };
    Some(match fraction.is_empty() {
        true => whole.to_string(),
        false => format!("{whole}.{fraction}"),
    })
}

struct Name<'a> {
    text: &'a str,
    tokens: Vec<Token>,
}

impl Name<'_> {
    fn touching(&self, a: usize, b: usize) -> bool {
        self.tokens[a].end == self.tokens[b].start
    }

    /// The number a marker word at `i` introduces, as in "Ch. 12" or "vol-3".
    fn number_after(&self, i: usize) -> Option<usize> {
        let short = self.tokens[i].lower.len() == 1;
        let mut j = i + 1;
        while j < self.tokens.len() && j <= i + 3 {
            let token = &self.tokens[j];
            match token.kind {
                // A lone letter only counts when written onto its number.
                Kind::Num if short && !self.touching(j - 1, j) => return None,
                Kind::Num => return Some(j),
                Kind::Sep if ".-:#".contains(&token.lower) => j += 1,
                _ => return None,
            }
        }
        None
    }

    /// A number directly joined to another one is a range or a date.
    fn in_range(&self, i: usize) -> bool {
        let dash = |j: usize| matches!(self.tokens[j].lower.as_str(), "-" | "~" | "–");
        let t = &self.tokens;
        let before = i >= 2
            && dash(i - 1)
            && t[i - 2].kind == Kind::Num
            && self.touching(i - 2, i - 1)
            && self.touching(i - 1, i);
        let after = i + 2 < t.len()
            && dash(i + 1)
            && t[i + 2].kind == Kind::Num
            && self.touching(i, i + 1)
            && self.touching(i + 1, i + 2);
        before || after
    }

    /// Release notes at the end, such as "END", "v2" or "1080p".
    fn strip_endings(&mut self) {
        loop {
            let n = self.tokens.len();
            if n < 2 || !self.tokens[..n - 1].iter().any(|t| t.kind == Kind::Num) {
                return;
            }
            let last = &self.tokens[n - 1];
            let previous = &self.tokens[n - 2];
            let number_before = previous.kind == Kind::Num;
            let version = last.kind == Kind::Num
                && previous.lower == "v"
                && self.touching(n - 2, n - 1)
                && n >= 3
                && self.tokens[n - 3].kind == Kind::Num;
            let resolution = number_before
                && last.lower == "p"
                && ["480", "720", "1080", "1440", "2160"].contains(&previous.lower.as_str());
            let cut = if last.is_word_in(ENDINGS) || last.kind == Kind::Sep && last.lower != ")" {
                1
            } else if version || resolution {
                2
            } else {
                return;
            };
            self.tokens.truncate(n - cut);
        }
    }

    fn slice(&self, from: usize, to: usize) -> &str {
        &self.text[from..to.max(from)]
    }

    fn end(&self) -> usize {
        self.tokens.last().map_or(0, |t| t.end)
    }

    /// Where a "Vol 3" part starts, if it comes before `limit`.
    fn volume_start(&self, limit: usize) -> usize {
        (0..self.tokens.len())
            .find(|&i| self.tokens[i].is_word_in(VOLUME) && self.number_after(i).is_some())
            .map_or(limit, |i| self.tokens[i].start.min(limit))
    }

    fn explicit(&self) -> Option<(usize, usize)> {
        (0..self.tokens.len()).find_map(|i| {
            let marker = self.tokens[i].is_word_in(CHAPTER) || self.tokens[i].lower == "#";
            marker.then(|| self.number_after(i).map(|n| (i, n)))?
        })
    }

    /// Whether the number at `i` stands on its own as a chapter number.
    fn is_bare_chapter(&self, i: usize) -> bool {
        let t = &self.tokens;
        if t[i].kind != Kind::Num || self.in_range(i) {
            return false;
        }
        if i > 0 && t[i - 1].kind == Kind::Word && self.touching(i - 1, i) {
            return false;
        }
        if i + 1 < t.len() && t[i + 1].kind == Kind::Word && self.touching(i, i + 1) {
            return false;
        }
        let marked = |j: usize| {
            t[j].is_word_in(VOLUME) || t[j].is_word_in(SEASON) || t[j].is_word_in(SPECIAL)
        };
        let before = (0..i).rev().find(|&j| t[j].kind != Kind::Sep);
        if before.is_some_and(marked) {
            return false;
        }
        let Some(next) = t.get(i + 1) else {
            return true;
        };
        // Otherwise it must be set apart from what follows, or it is part of a name.
        let separated = next.kind == Kind::Sep
            && "-–—:|~.(".contains(&next.lower)
            && (!self.touching(i, i + 1)
                || t.get(i + 2).is_none_or(|_| !self.touching(i + 1, i + 2)));
        let padded = i == 0 && t[i].lower.starts_with('0');
        separated || padded
    }
}

/// How much of `folder` just repeats the series folder above it.
fn repeated_prefix(folder: &Name<'_>, parent: &str) -> Option<usize> {
    let words = |tokens: &[Token]| -> Vec<(String, usize)> {
        tokens
            .iter()
            .filter(|t| t.kind != Kind::Sep)
            .map(|t| (normalise(&t.lower), t.end))
            .collect()
    };
    let parent = tokens(parent);
    if !parent.iter().any(|t| t.kind == Kind::Word) {
        return None;
    }
    let parent = words(&parent);
    let own = words(&folder.tokens);
    let matches = parent.len() <= own.len() && parent.iter().zip(&own).all(|(a, b)| a.0 == b.0);
    matches.then(|| own[parent.len() - 1].1)
}

/// The series a chapter folder belongs to, judging by the folders above it.
fn parent_series(parents: &[&str]) -> Option<String> {
    for (i, parent) in parents.iter().enumerate() {
        let name = clean(parent);
        let key = normalise(&name);
        let above = parents.get(i + 1).map(|p| normalise(p));
        let home = above.is_some_and(|a| a == "users" || a == "home");
        let drive = parent.trim_end_matches(['\\', '/']).ends_with(':');
        if home || drive || STOP.contains(&key.as_str()) {
            return None;
        }
        if is_only(&name, VOLUME) || PASS_THROUGH.contains(&key.as_str()) || key.is_empty() {
            continue;
        }
        return Some(tidy_series(&name)).filter(|s| !s.is_empty());
    }
    None
}

/// Whether a name says "chapter 12" in some way, not just a number.
pub(crate) fn has_marker(name: &str) -> bool {
    let text = clean(name);
    let tokens = tokens(&text);
    let name = Name {
        text: &text,
        tokens,
    };
    name.explicit().is_some()
}

/// `parents` are the names of the folders above, nearest first.
pub(crate) fn parse(folder: &str, parents: &[&str]) -> Parsed {
    let text = clean(folder);
    let from_parents = parent_series(parents);
    let mut name = Name {
        tokens: tokens(&text),
        text: &text,
    };
    name.strip_endings();

    // "Mob Psycho 100/Mob Psycho 100 - 5": the 100 belongs to the name.
    let mut repeated = false;
    if let Some(series) = &from_parents
        && let Some(upto) = repeated_prefix(&name, series)
    {
        name.tokens.retain(|t| t.start >= upto);
        repeated = true;
    }

    let choose = |own: &str| {
        let own = tidy_series(own);
        match repeated || own.is_empty() || is_only(&own, SEASON) || is_generic(&own) {
            true => from_parents.clone().unwrap_or_default(),
            false => own,
        }
    };
    let found = |marker_start: usize, number: usize| {
        let token = &name.tokens[number];
        let Some(value) = tidy_number(&token.lower).filter(|_| !name.in_range(number)) else {
            return Parsed {
                series: choose(name.slice(0, name.volume_start(marker_start))),
                ..Parsed::default()
            };
        };
        let rest = name.slice(token.end, name.end());
        let volume = tokens(rest)
            .iter()
            .find(|t| t.is_word_in(VOLUME))
            .map_or(rest.len(), |t| t.start);
        Parsed {
            series: choose(name.slice(0, name.volume_start(marker_start))),
            number: value,
            title: tidy_title(&rest[..volume]),
        }
    };

    if let Some((marker, number)) = name.explicit() {
        return found(name.tokens[marker].start, number);
    }
    if let Some(number) = (0..name.tokens.len())
        .rev()
        .find(|&i| name.is_bare_chapter(i))
    {
        return found(name.tokens[number].start, number);
    }

    let marker = name
        .tokens
        .iter()
        .find(|t| t.is_word_in(SPECIAL))
        .map(|t| t.start);
    let own = name.slice(0, name.volume_start(marker.unwrap_or(name.end())));
    let first = tokens(own).into_iter().next();
    let unusable = first.is_none_or(|t| t.is_word_in(CHAPTER) || t.lower == "side")
        || !own.chars().any(char::is_alphabetic);
    let series = match (&from_parents, marker) {
        (_, Some(_)) if !tidy_series(own).is_empty() && !unusable => tidy_series(own),
        (Some(parent), _) => parent.clone(),
        (None, _) if !unusable => choose(own),
        _ => String::new(),
    };
    Parsed {
        series,
        ..Parsed::default()
    }
}

#[cfg(test)]
mod tests;
