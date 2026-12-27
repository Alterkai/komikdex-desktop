//! The routes for backups and smaller pages; see `docs/library-api.md`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::MutexGuard;

use reqwest::header::{AUTHORIZATION, REFERER};
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use url::Url;

use super::{ATTEMPTS, Api, Envelope, ErrorBody, is_safe_url, is_transient, network};
use crate::error::{Error, Result};
use crate::secret::Secret;

/// Far above any page.
const MAX_PAGE_BYTES: u64 = 200 * 1024 * 1024;

/// After so many pages in a row that could not be had, a host gets one try per page.
/// An old site may have thousands of them on a host that no longer exists.
const UNREACHABLE_AFTER: u32 = 3;

#[derive(Debug, Clone, Deserialize)]
pub struct MissingPages {
    pub version: String,
    pub missing: Vec<MissingPage>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MissingPage {
    /// From 0, in reading order.
    pub index: usize,
    /// Such as `image/webp`.
    #[serde(rename = "type")]
    pub content_type: String,
}

#[derive(Debug, Deserialize)]
pub struct RepairSlot {
    pub index: usize,
    pub key: String,
    pub url: Secret,
}

#[derive(Debug)]
pub enum RepairOutcome {
    Repaired,
    /// The chapter is another version by now.
    Changed,
    Rejected(Vec<BadPage>),
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Backups {
    /// Chapters on record for this computer.
    pub reported: usize,
    pub reported_at: Option<String>,
    /// Titles the account can reach.
    pub network: Vec<Copies>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Copies {
    pub manga_id: String,
    /// Accounts that hold the chapter of it that the fewest hold.
    pub copies: usize,
}

/// A chapter an admin wants the lost images of from this computer.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Wanted {
    pub id: String,
    pub manga_title: String,
    pub number: f64,
    pub images: usize,
}

#[derive(Deserialize)]
struct WantedChapters {
    chapters: Vec<Wanted>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BackupReport {
    /// Forget what was on record before.
    pub full: bool,
    pub scope: &'static str,
    /// Of the whole backup.
    pub bytes: u64,
    pub saved: Vec<SavedChapter>,
    pub removed: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SavedChapter {
    pub id: String,
    pub version: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryData {
    pub can_optimize: bool,
    pub mangas: Vec<LibraryTitle>,
    pub groups: Vec<LibraryGroup>,
    pub chapters: Vec<LibraryChapter>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LibraryTitle {
    pub id: String,
    pub title: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LibraryGroup {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryChapter {
    pub id: String,
    pub manga_id: String,
    pub number: f64,
    pub title: Option<String>,
    pub group_id: Option<i64>,
    pub pages: usize,
    pub heavy_pages: usize,
    pub version: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChapterPages {
    pub id: String,
    pub manga_id: String,
    pub number: f64,
    pub title: Option<String>,
    pub group_id: Option<i64>,
    pub version: String,
    pub pages: Vec<RemotePage>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RemotePage {
    pub entry: String,
    /// Presigned for an hour; absent when the file is not in our storage.
    pub url: Option<Secret>,
}

#[derive(Debug, Serialize)]
pub struct Replacement {
    pub index: usize,
    pub entry: String,
    /// One file, or the slices of a long strip from top to bottom.
    pub keys: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Replaced {
    pub version: String,
    pub restorable_until: String,
}

#[derive(Debug, Deserialize)]
pub struct Restored {
    pub restored: usize,
    pub version: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BadPage {
    pub index: usize,
    pub message: String,
}

#[derive(Debug)]
pub enum ReplaceOutcome {
    Replaced(Replaced),
    /// A page is no longer the one that was converted.
    Changed,
    Rejected(Vec<BadPage>),
}

impl Api {
    pub async fn library(&self) -> Result<LibraryData> {
        self.get(&["desktop", "library"]).await
    }

    pub async fn library_chapter(&self, id: &str) -> Result<ChapterPages> {
        self.get(&["desktop", "library", "chapters", id]).await
    }

    pub async fn presign_replacements(
        &self,
        chapter: &str,
        sizes: &[u64],
    ) -> Result<Vec<super::Presigned>> {
        let url = self.url(&[
            "desktop",
            "library",
            "chapters",
            chapter,
            "replacements",
            "presign",
        ]);
        let body = json!({ "sizes": sizes });
        self.retrying(Method::POST, url, Some(&body), true).await
    }

    /// Not retried: the caller loads the chapter again to learn what happened.
    pub async fn replace_pages(
        &self,
        chapter: &str,
        pages: &[Replacement],
    ) -> Result<ReplaceOutcome> {
        #[derive(Default, Deserialize)]
        struct Rejection {
            #[serde(default)]
            errors: Vec<BadPage>,
        }
        let url = self.url(&["desktop", "library", "chapters", chapter, "replacements"]);
        self.check_version()?;
        let token = self.token().ok_or(Error::NotSignedIn)?;
        let response = self
            .http
            .post(url)
            // The website checks and copies every page before it answers.
            .timeout(self.timing.request * 4)
            .header(AUTHORIZATION, format!("Bearer {}", token.expose()))
            .json(&json!({ "pages": pages }))
            .send()
            .await
            .map_err(network)?;
        let status = response.status();
        if status == StatusCode::UNAUTHORIZED {
            return Err(Error::SignedOut);
        }
        let bytes = response.bytes().await.map_err(network)?;
        if status.is_success() {
            return serde_json::from_slice::<Envelope<Replaced>>(&bytes)
                .map(|e| ReplaceOutcome::Replaced(e.data))
                .map_err(|_| Error::BadResponse("bad answer to a replacement".into()));
        }
        let body: ErrorBody = serde_json::from_slice(&bytes).unwrap_or_default();
        match (status.as_u16(), body.code.as_deref()) {
            (409, Some("PAGES_CHANGED")) => Ok(ReplaceOutcome::Changed),
            (422, _) => {
                let rejection: Rejection = serde_json::from_slice(&bytes).unwrap_or_default();
                Ok(ReplaceOutcome::Rejected(rejection.errors))
            }
            (code, _) => Err(self.refusal(code, body, None)),
        }
    }

    /// Pages of a chapter whose files the website no longer has.
    pub async fn missing_pages(&self, chapter: &str) -> Result<MissingPages> {
        self.get(&["desktop", "library", "chapters", chapter, "missing"])
            .await
    }

    /// Upload addresses for the files of missing pages, as (index, size).
    pub async fn presign_repair(
        &self,
        chapter: &str,
        files: &[(usize, u64)],
    ) -> Result<Vec<RepairSlot>> {
        let url = self.url(&[
            "desktop", "library", "chapters", chapter, "repair", "presign",
        ]);
        let files: Vec<Value> = files
            .iter()
            .map(|(index, size)| json!({ "index": index, "size": size }))
            .collect();
        let body = json!({ "files": files });
        self.retrying(Method::POST, url, Some(&body), true).await
    }

    /// Not retried: what is still missing is asked again instead.
    pub async fn repair(
        &self,
        chapter: &str,
        version: &str,
        pages: &[(usize, String)],
    ) -> Result<RepairOutcome> {
        #[derive(Default, Deserialize)]
        struct Rejection {
            #[serde(default)]
            errors: Vec<BadPage>,
        }
        let url = self.url(&["desktop", "library", "chapters", chapter, "repair"]);
        self.check_version()?;
        let token = self.token().ok_or(Error::NotSignedIn)?;
        let pages: Vec<Value> = pages
            .iter()
            .map(|(index, key)| json!({ "index": index, "key": key }))
            .collect();
        let response = self
            .http
            .post(url)
            // The website checks every file before it answers.
            .timeout(self.timing.request * 4)
            .header(AUTHORIZATION, format!("Bearer {}", token.expose()))
            .json(&json!({ "version": version, "pages": pages }))
            .send()
            .await
            .map_err(network)?;
        let status = response.status();
        if status == StatusCode::UNAUTHORIZED {
            return Err(Error::SignedOut);
        }
        let bytes = response.bytes().await.map_err(network)?;
        if status.is_success() {
            return Ok(RepairOutcome::Repaired);
        }
        let body: ErrorBody = serde_json::from_slice(&bytes).unwrap_or_default();
        match (status.as_u16(), body.code.as_deref()) {
            (409, Some("PAGES_CHANGED")) => Ok(RepairOutcome::Changed),
            (422, _) => {
                let rejection: Rejection = serde_json::from_slice(&bytes).unwrap_or_default();
                Ok(RepairOutcome::Rejected(rejection.errors))
            }
            (code, _) => Err(self.refusal(code, body, None)),
        }
    }

    pub async fn restore_images(&self, chapter: &str) -> Result<Restored> {
        let url = self.url(&["desktop", "library", "chapters", chapter, "restore-images"]);
        self.retrying(Method::POST, url, None, true).await
    }

    /// The public details of a manga, in whatever shape the server has them.
    pub async fn manga_details(&self, id: &str) -> Result<Value> {
        let url = self.url(&["manga", id]);
        self.retrying(Method::GET, url, None, self.is_wordpress())
            .await
    }

    /// What is on record of the backups of this computer and of the others.
    pub async fn backups(&self) -> Result<Backups> {
        self.get(&["desktop", "backups"]).await
    }

    /// Adds to and takes from the record of this computer.
    pub async fn report_backups(&self, report: &BackupReport) -> Result<()> {
        let url = self.url(&["desktop", "backups"]);
        let body = serde_json::to_value(report).unwrap_or_default();
        // Sending the same again changes nothing.
        let _: Value = self.retrying(Method::POST, url, Some(&body), true).await?;
        Ok(())
    }

    /// Removes the record of this computer.
    pub async fn forget_backups(&self) -> Result<()> {
        let url = self.url(&["desktop", "backups"]);
        let _: Value = self.retrying(Method::DELETE, url, None, true).await?;
        Ok(())
    }

    /// What is asked of this computer; also tells what the person allows.
    pub async fn wanted_images(&self, sends: &str) -> Result<Vec<Wanted>> {
        let url = self.url(&["desktop", "backups", "requests"]);
        let body = json!({ "sends": sends });
        let found: WantedChapters = self.retrying(Method::POST, url, Some(&body), true).await?;
        Ok(found.chapters)
    }

    /// Tells that these chapters will not come from this account.
    pub async fn refuse_images(&self, chapters: &[String], reason: &str) -> Result<()> {
        let url = self.url(&["desktop", "backups", "requests", "refuse"]);
        for part in chapters.chunks(100) {
            let body = json!({ "chapterIds": part, "reason": reason });
            let _: Value = self
                .retrying(Method::POST, url.clone(), Some(&body), true)
                .await?;
        }
        Ok(())
    }

    /// Saves one presigned file, without the API token; returns its size.
    pub async fn get_page(&self, url: &Secret, to: &Path) -> Result<u64> {
        let url = Url::parse(url.expose())
            .ok()
            .filter(is_safe_url)
            .ok_or_else(|| Error::BadResponse("unusable download address".into()))?;
        let host = url.host_str().unwrap_or_default().to_owned();
        let mut attempt = 0;
        loop {
            let error = match self.get_once(url.clone(), to).await {
                Ok(size) => {
                    self.reached(&host);
                    return Ok(size);
                }
                Err(error) => error,
            };
            attempt += 1;
            // A host that asks to slow down is there.
            let down = is_transient(&error) && !matches!(error, Error::Storage(429));
            if !down {
                self.reached(&host);
            }
            if attempt >= ATTEMPTS || !is_transient(&error) || down && self.is_unreachable(&host) {
                if !self.is_wordpress() || !self.is_gone(&url, &error).await {
                    return Err(error);
                }
                if down {
                    *self.unreachable().entry(host).or_default() += 1;
                }
                return Err(Error::Storage(404));
            }
            self.back_off(attempt, None).await;
        }
    }

    fn unreachable(&self) -> MutexGuard<'_, HashMap<String, u32>> {
        self.unreachable.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn is_unreachable(&self, host: &str) -> bool {
        self.unreachable()
            .get(host)
            .is_some_and(|pages| *pages >= UNREACHABLE_AFTER)
    }

    fn reached(&self, host: &str) {
        self.unreachable().remove(host);
    }

    /// WordPress sites also show pages from other places, some of which no longer
    /// exist. Waiting for those as for a lost connection would never end.
    async fn is_gone(&self, url: &Url, error: &Error) -> bool {
        if url.host() == self.base.host() {
            return false;
        }
        match error {
            Error::Storage(_) => true,
            Error::Network(_) => {
                let info = self.url(&["info"]);
                let answer = self.retrying::<Value>(Method::GET, info, None, false);
                answer.await.is_ok()
            }
            _ => false,
        }
    }

    async fn get_once(&self, url: Url, to: &Path) -> Result<u64> {
        let mut request = self.storage.get(url);
        if self.is_wordpress() {
            // Image hosts often answer only for the site that shows the image.
            request = request.header(REFERER, self.base.origin().ascii_serialization() + "/");
        }
        let mut response = request.send().await.map_err(network)?;
        if !response.status().is_success() {
            return Err(Error::Storage(response.status().as_u16()));
        }
        let expected = response.content_length();
        let mut file = tokio::fs::File::create(to).await?;
        let mut size = 0;
        while let Some(chunk) = response.chunk().await.map_err(network)? {
            size += chunk.len() as u64;
            if size > MAX_PAGE_BYTES {
                return Err(Error::BadResponse("page too large".into()));
            }
            file.write_all(&chunk).await?;
        }
        if expected.is_some_and(|expected| expected != size) {
            return Err(Error::Network("download cut short".into()));
        }
        file.flush().await?;
        file.sync_all().await?;
        Ok(size)
    }
}
