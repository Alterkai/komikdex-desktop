//! Looking titles up on the KomikDex website and adding one that is not there.

use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{Api, Group, Manga};
use crate::error::{Error, Result};

#[derive(Debug, Clone, Default, Deserialize)]
pub struct TitleAccess {
    /// Staff: a new title is public at once.
    #[serde(default)]
    pub direct: bool,
    /// Otherwise the groups this account may add a title for.
    #[serde(default)]
    pub groups: Vec<TitleGroup>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TitleGroup {
    pub id: i64,
    pub name: String,
}

impl From<Group> for TitleGroup {
    fn from(group: Group) -> Self {
        Self {
            id: group.id,
            name: group.name,
        }
    }
}

/// What AniList knows about a title.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Metadata {
    pub anilist_id: Option<i64>,
    pub mal_id: Option<i64>,
    pub title: String,
    #[serde(default)]
    pub alternative_titles: Option<Vec<String>>,
    pub synopsis: Option<String>,
    #[serde(default)]
    pub genres: Option<Vec<String>>,
    pub status: Option<String>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub year: Option<i32>,
    #[serde(default)]
    pub authors: Option<Vec<String>>,
    pub site_url: Option<String>,
    /// The website has this title already.
    pub existing: Option<Existing>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Existing {
    pub id: String,
    pub title: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NewTitle {
    pub title: String,
    /// Left out when the account adds titles directly.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_id: Option<i64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub author_name: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub alternative_titles: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anilist_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mal_id: Option<i64>,
}

/// Cuts `text` to what the website takes, which counts UTF-16 units.
fn cut(text: &mut String, max: usize) {
    let mut units = 0;
    let end = text.char_indices().find(|(_, c)| {
        units += c.len_utf16();
        units > max
    });
    if let Some((at, _)) = end {
        text.truncate(at);
    }
    *text = text.trim().to_string();
}

impl NewTitle {
    /// Within the limits of the website.
    fn fitted(&self) -> Self {
        let mut title = self.clone();
        cut(&mut title.title, 300);
        cut(&mut title.author_name, 200);
        cut(&mut title.description, 10_000);
        let lists = [
            (&mut title.alternative_titles, 50, 300),
            (&mut title.genres, 40, 60),
        ];
        for (list, count, max) in lists {
            list.iter_mut().for_each(|entry| cut(entry, max));
            list.retain(|entry| !entry.is_empty());
            list.truncate(count);
        }
        title
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedTitle {
    pub id: String,
    pub title: String,
    /// Staff still have to review it.
    #[serde(default)]
    pub is_draft: bool,
}

/// The route is not there, as on a server from before it.
fn missing(error: &Error) -> bool {
    matches!(error, Error::Server { status, .. } if *status == StatusCode::NOT_FOUND.as_u16())
}

impl Api {
    /// The titles the account can upload to, those of its groups that staff did not
    /// review yet among them; `None` when the server does not have the route.
    pub(super) async fn own_titles(&self, query: &str, limit: u32) -> Result<Option<Vec<Manga>>> {
        let mut url = self.url(&["desktop", "titles"]);
        url.query_pairs_mut()
            .append_pair("search", query)
            .append_pair("limit", &limit.to_string());
        match self.retrying(Method::GET, url, None, true).await {
            Ok(list) => Ok(Some(list)),
            Err(error) if missing(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Whether this account may add titles. A server from before that says no.
    pub async fn title_access(&self) -> Result<TitleAccess> {
        match self.get(&["desktop", "titles", "access"]).await {
            Err(error) if missing(&error) => Ok(TitleAccess::default()),
            answer => answer,
        }
    }

    /// Asks AniList through the website, by title, link or id. Not retried: only a
    /// few of these are allowed a minute.
    pub async fn title_metadata(&self, query: &str) -> Result<Vec<Metadata>> {
        let mut url = self.url(&["desktop", "titles", "metadata"]);
        url.query_pairs_mut().append_pair("title", query);
        self.once(Method::GET, url, None, true).await
    }

    /// Never retried: a repeat could make a second title.
    pub async fn create_title(&self, title: &NewTitle) -> Result<CreatedTitle> {
        let url = self.url(&["desktop", "titles"]);
        let body = json!(title.fitted());
        self.once(Method::POST, url, Some(&body), true).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_fields_are_cut_to_fit() {
        let title = NewTitle {
            title: format!("{}😀", "a".repeat(299)),
            author_name: "b".repeat(201),
            alternative_titles: vec![" ".into(), "c".repeat(301)]
                .into_iter()
                .chain((0..60).map(|i| i.to_string()))
                .collect(),
            description: "d".repeat(10_001),
            genres: vec!["e".repeat(61); 41],
            ..Default::default()
        }
        .fitted();
        // Not half of a character that takes two units.
        assert_eq!(title.title, "a".repeat(299));
        assert_eq!(title.author_name.len(), 200);
        assert_eq!(title.alternative_titles.len(), 50);
        assert_eq!(title.alternative_titles[0].len(), 300);
        assert_eq!(title.description.len(), 10_000);
        assert_eq!((title.genres.len(), title.genres[0].len()), (40, 60));
    }
}
