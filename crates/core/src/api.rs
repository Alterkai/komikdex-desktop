//! Typed client for the KomikDex API and its presigned storage, and for
//! WordPress sites, where our plugin answers the same requests.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use reqwest::header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, DATE, RETRY_AFTER};
use reqwest::{Method, StatusCode, redirect};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;
use url::{Host, Url};

use crate::engine::Outdated;
use crate::error::{Error, Result};
use crate::library::time::http_date;
use crate::rules::ImageRules;
use crate::secret::Secret;

mod titles;
pub use titles::{CreatedTitle, Existing, Metadata, NewTitle, TitleAccess, TitleGroup};

mod library;
pub use library::{
    BackupReport, Backups, BadPage, ChapterPages, Copies, LibraryChapter, LibraryData,
    LibraryGroup, LibraryTitle, MissingPage, MissingPages, RemotePage, RepairOutcome, RepairSlot,
    ReplaceOutcome, Replaced, Replacement, Restored, SavedChapter, Wanted,
};

pub const DEFAULT_API: &str = "https://komikdex.net/api";

/// The last part of the address of a WordPress site's API.
pub(crate) const WORDPRESS: &str = "admin-ajax.php";
/// Many WordPress hosts drop the usual header before the plugin can see it.
const TOKEN_HEADER: &str = "X-KomikDex-Token";

const ATTEMPTS: u32 = 4;
const MAX_RETRY_AFTER: u64 = 60;

/// Delays, shortened by tests.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    pub retry_base: Duration,
    /// Length of one "second" of the login poll interval.
    pub second: Duration,
    pub job_poll: Duration,
    /// How long to wait for a finalize job before giving up.
    pub job_limit: Duration,
    pub request: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            retry_base: Duration::from_millis(500),
            second: Duration::from_secs(1),
            job_poll: Duration::from_secs(2),
            job_limit: Duration::from_secs(30 * 60),
            request: Duration::from_secs(30),
        }
    }
}

impl Timing {
    pub fn fast() -> Self {
        Self {
            retry_base: Duration::from_millis(1),
            second: Duration::from_millis(1),
            job_poll: Duration::from_millis(5),
            job_limit: Duration::from_secs(10),
            request: Duration::from_secs(5),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct User {
    pub id: i64,
    /// Older accounts may have none.
    pub username: Option<String>,
    pub display_name: Option<String>,
}

impl User {
    pub fn label(&self) -> &str {
        [&self.display_name, &self.username]
            .into_iter()
            .flatten()
            .find(|name| !name.trim().is_empty())
            .map_or("akunmu", |name| name)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Device {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Me {
    pub user: User,
    pub device: Device,
    /// Set while an admin uses the rights of another role. Older servers leave it out.
    #[serde(default, rename = "viewAs")]
    pub view_as: Option<ViewAs>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewAs {
    pub label: String,
    /// ISO 8601.
    pub expires_at: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginStart {
    pub device_code: Secret,
    pub user_code: String,
    pub verify_url: String,
    pub expires_in: u64,
    pub interval: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum LoginPoll {
    Pending,
    Denied,
    Expired,
    Approved { token: Secret, user: User },
}

#[derive(Debug, Clone, Deserialize)]
pub struct Group {
    pub id: i64,
    pub slug: String,
    pub name: String,
    /// `Some(None)` is a group of which this account is no member, such as any
    /// for staff. Servers that send no role list only the groups it is in.
    #[serde(default, deserialize_with = "present")]
    pub role: Option<Option<String>>,
}

impl Group {
    pub fn is_member(&self) -> bool {
        self.role != Some(None)
    }
}

/// Keeps a field that is null apart from one that is missing.
fn present<'de, D: serde::Deserializer<'de>>(
    from: D,
) -> std::result::Result<Option<Option<String>>, D::Error> {
    Option::deserialize(from).map(Some)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manga {
    pub id: String,
    pub title: String,
    /// Whatever shape the server uses for it; read it through [`Manga::other_titles`].
    #[serde(default)]
    pub alternative_titles: serde_json::Value,
    /// Staff did not review it yet; only its group sees it.
    #[serde(default, rename = "isDraft")]
    pub is_draft: bool,
}

impl Manga {
    /// The other names of the title; anything unexpected is ignored.
    pub fn other_titles(&self) -> Vec<&str> {
        fn collect<'a>(value: &'a serde_json::Value, depth: u8, out: &mut Vec<&'a str>) {
            use serde_json::Value;
            match value {
                Value::String(text) => out.extend(text.split(['\n', ';']).map(str::trim)),
                Value::Array(list) if depth > 0 => {
                    list.iter().for_each(|v| collect(v, depth - 1, out));
                }
                Value::Object(map) if depth > 0 => match map.get("title").or(map.get("name")) {
                    Some(title) => collect(title, depth - 1, out),
                    // Such as one entry per language.
                    None => map.values().for_each(|v| collect(v, depth - 1, out)),
                },
                _ => {}
            }
        }
        let mut titles = Vec::new();
        collect(&self.alternative_titles, 3, &mut titles);
        titles.retain(|t| !t.is_empty());
        titles
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Chapter {
    pub number: f64,
    group_id: Option<i64>,
    group: Option<GroupRef>,
}

#[derive(Debug, Clone, Deserialize)]
struct GroupRef {
    id: i64,
}

impl Chapter {
    pub fn group_id(&self) -> Option<i64> {
        self.group_id.or(self.group.as_ref().map(|g| g.id))
    }
}

#[derive(Debug, Serialize)]
pub struct PresignFile<'a> {
    #[serde(rename = "contentType")]
    pub content_type: &'a str,
    pub size: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PresignRequest<'a> {
    pub manga_id: &'a str,
    pub group_id: i64,
    pub pipeline: &'a str,
    pub rules_version: &'a str,
    pub compress_images: bool,
    pub files: Vec<PresignFile<'a>>,
}

#[derive(Debug, Deserialize)]
pub struct Presigned {
    pub key: String,
    pub url: Secret,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FinalizeRequest<'a> {
    pub manga_id: &'a str,
    pub group_id: i64,
    pub number: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<&'a str>,
    pub staging_keys: &'a [String],
    pub compress_images: bool,
    pub pipeline: &'a str,
    pub rules_version: &'a str,
    /// Without this and `publish_at` the chapter is published at once.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub draft: bool,
    /// ISO 8601 with a zone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub publish_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub status: JobStatus,
    pub error: Option<String>,
    pub validation_errors: Option<Vec<ValidationError>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum JobStatus {
    Pending,
    Processing,
    Done,
    Failed,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ValidationError {
    pub index: usize,
    pub message: String,
}

#[derive(Deserialize)]
struct Envelope<T> {
    data: T,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ErrorBody {
    message: Option<String>,
    code: Option<String>,
    retry_after: Option<u64>,
    /// Any shape, so that an unexpected one does not hide the code beside it.
    #[serde(default)]
    min_version: serde_json::Value,
}

type Hook = Box<dyn Fn() + Send + Sync>;

pub struct Api {
    base: Url,
    http: reqwest::Client,
    storage: reqwest::Client,
    token: Arc<RwLock<Option<Secret>>>,
    timing: Timing,
    /// Set once the server refused this version; nothing is sent while it is.
    outdated: RwLock<Option<Outdated>>,
    on_outdated: Option<Hook>,
    on_forbidden: Option<Hook>,
    /// The time in its last answer, and when that came.
    clock: RwLock<Option<(i64, Instant)>>,
    /// How many pages in a row could not be had from another host.
    unreachable: Mutex<HashMap<String, u32>>,
}

pub(crate) fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(name)) => name == "localhost",
        Some(Host::Ipv4(ip)) => ip.octets() == [127, 0, 0, 1],
        _ => false,
    }
}

/// https anywhere, plain http only on this machine, never with credentials in it.
pub(crate) fn is_safe_url(url: &Url) -> bool {
    url.username().is_empty()
        && url.password().is_none()
        && (url.scheme() == "https" && url.host().is_some()
            || url.scheme() == "http" && is_loopback(url))
}

fn network(error: reqwest::Error) -> Error {
    // The URL may carry a signature.
    Error::Network(Box::new(error.without_url()))
}

impl Api {
    pub fn new(base: &str, token: Option<Secret>) -> Result<Self> {
        let base = Url::parse(base.trim_end_matches('/')).map_err(|_| Error::BadApiUrl)?;
        if !is_safe_url(&base) || base.query().is_some() || base.fragment().is_some() {
            return Err(Error::BadApiUrl);
        }
        let origin = base.origin();
        let same_origin = redirect::Policy::custom(move |attempt| {
            if attempt.url().origin() == origin && attempt.previous().len() < 5 {
                attempt.follow()
            } else {
                attempt.stop()
            }
        });
        let builder = || {
            let builder = reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(15))
                .user_agent(concat!("kdx/", env!("CARGO_PKG_VERSION")));
            if is_loopback(&base) {
                builder.no_proxy()
            } else {
                builder
            }
        };
        Ok(Self {
            http: builder().redirect(same_origin).build().map_err(network)?,
            storage: builder()
                .redirect(redirect::Policy::none())
                .timeout(Duration::from_secs(10 * 60))
                .build()
                .map_err(network)?,
            token: Arc::new(RwLock::new(token)),
            timing: Timing::default(),
            outdated: RwLock::default(),
            on_outdated: None,
            on_forbidden: None,
            clock: RwLock::default(),
            unreachable: Mutex::default(),
            base,
        })
    }

    pub fn with_timing(mut self, timing: Timing) -> Self {
        self.timing = timing;
        self
    }

    /// Called when the server first refuses this version, before the request
    /// that found out returns.
    pub fn with_outdated_hook(mut self, hook: impl Fn() + Send + Sync + 'static) -> Self {
        self.on_outdated = Some(Box::new(hook));
        self
    }

    /// Called when the server answers that the account may not do something.
    pub fn with_forbidden_hook(mut self, hook: impl Fn() + Send + Sync + 'static) -> Self {
        self.on_forbidden = Some(Box::new(hook));
        self
    }

    /// What the server said, if it refused this version.
    pub fn outdated(&self) -> Option<Outdated> {
        self.outdated
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// What time it is by the website's clock (Unix seconds), once it answered.
    pub fn server_now(&self) -> Option<i64> {
        let (then, at) = (*self.clock.read().unwrap_or_else(|e| e.into_inner()))?;
        Some(then + at.elapsed().as_secs() as i64)
    }

    /// Lets requests through again: the server's limit may have been lowered.
    pub fn forget_outdated(&self) {
        *self.outdated.write().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Fails without sending once the server has refused this version.
    fn check_version(&self) -> Result<()> {
        match self.outdated() {
            Some(Outdated { min_version }) => Err(Error::Outdated { min_version }),
            None => Ok(()),
        }
    }

    /// The error for an answer that was not a success.
    fn refusal(&self, status: u16, body: ErrorBody, header_wait: Option<u64>) -> Error {
        if status == StatusCode::UPGRADE_REQUIRED.as_u16()
            && body.code.as_deref() == Some("APP_OUTDATED")
        {
            let min_version = body.min_version.as_str().map(str::to_string);
            let first = self
                .outdated
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .replace(Outdated {
                    min_version: min_version.clone(),
                })
                .is_none();
            if first && let Some(hook) = &self.on_outdated {
                hook();
            }
            return Error::Outdated { min_version };
        }
        if status == StatusCode::FORBIDDEN.as_u16()
            && let Some(hook) = &self.on_forbidden
        {
            hook();
        }
        Error::Server {
            status,
            message: body
                .message
                .unwrap_or_else(|| format!("Situs menolak permintaan ({status}).")),
            code: body.code,
            retry_after: body.retry_after.or(header_wait),
        }
    }

    pub fn timing(&self) -> Timing {
        self.timing
    }

    pub fn base(&self) -> &Url {
        &self.base
    }

    pub fn set_token(&self, token: Option<Secret>) {
        *self.token.write().unwrap_or_else(|e| e.into_inner()) = token;
    }

    pub fn has_token(&self) -> bool {
        self.token().is_some()
    }

    fn token(&self) -> Option<Secret> {
        self.token.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Our plugin answers here, instead of the KomikDex website.
    pub fn is_wordpress(&self) -> bool {
        self.base.path().ends_with(WORDPRESS)
    }

    fn url(&self, segments: &[&str]) -> Url {
        let mut url = self.base.clone();
        if self.is_wordpress() {
            url.query_pairs_mut()
                .append_pair("action", "komikdex")
                .append_pair("route", &segments.join("/"));
            return url;
        }
        // Cannot fail: the base is http(s).
        if let Ok(mut path) = url.path_segments_mut() {
            path.pop_if_empty().extend(segments);
        }
        url
    }

    pub async fn login_start(&self, device_name: &str) -> Result<LoginStart> {
        let url = self.url(&["desktop", "login", "start"]);
        let body = json!({ "deviceName": device_name });
        self.retrying(Method::POST, url, Some(&body), false).await
    }

    /// Not retried: "approved" is answered only once, and the caller polls anyway.
    pub async fn login_poll(&self, device_code: &Secret) -> Result<LoginPoll> {
        let url = self.url(&["desktop", "login", "poll"]);
        let body = json!({ "deviceCode": device_code.expose() });
        self.once(Method::POST, url, Some(&body), false).await
    }

    pub async fn me(&self) -> Result<Me> {
        self.get(&["desktop", "me"]).await
    }

    pub async fn logout(&self) -> Result<()> {
        let url = self.url(&["desktop", "logout"]);
        self.retrying::<serde_json::Value>(Method::POST, url, None, true)
            .await
            .map(drop)
    }

    pub async fn rules(&self) -> Result<ImageRules> {
        self.get(&["uploads", "rules"]).await
    }

    pub async fn groups(&self) -> Result<Vec<Group>> {
        self.get(&["groups", "mine"]).await
    }

    pub async fn search_manga(&self, query: &str, limit: u32) -> Result<Vec<Manga>> {
        #[derive(Deserialize)]
        struct Page {
            data: Vec<Manga>,
        }
        // Signed in to KomikDex, drafts of the own groups are found too.
        if !self.is_wordpress()
            && self.has_token()
            && let Some(list) = self.own_titles(query, limit).await?
        {
            return Ok(list);
        }
        let mut url = self.url(&["manga"]);
        url.query_pairs_mut()
            .append_pair("search", query)
            .append_pair("limit", &limit.to_string());
        // Such a list also has what readers do not see yet, so it wants the token.
        let auth = self.is_wordpress();
        let page: Page = self.retrying(Method::GET, url, None, auth).await?;
        Ok(page.data)
    }

    pub async fn chapters(&self, manga_id: &str) -> Result<Vec<Chapter>> {
        let url = self.url(&["chapters", "by-manga", manga_id]);
        self.retrying(Method::GET, url, None, self.is_wordpress())
            .await
    }

    pub async fn presign(&self, request: &PresignRequest<'_>) -> Result<Vec<Presigned>> {
        let url = self.url(&["chapters", "presigned-urls"]);
        let body = json!(request);
        self.retrying(Method::POST, url, Some(&body), true).await
    }

    /// Never retried here: a repeat could create a second job.
    pub async fn finalize(&self, request: &FinalizeRequest<'_>) -> Result<String> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Created {
            job_id: String,
        }
        let url = self.url(&["chapters", "finalize"]);
        let body = json!(request);
        let created: Created = self.once(Method::POST, url, Some(&body), true).await?;
        Ok(created.job_id)
    }

    pub async fn job(&self, job_id: &str) -> Result<Job> {
        self.get(&["chapters", "finalize-jobs", job_id]).await
    }

    /// Streams one file to its presigned URL, without the API token.
    pub async fn put_page(
        &self,
        url: &Secret,
        file: &Path,
        content_type: &str,
        size: u64,
    ) -> Result<()> {
        let url = Url::parse(url.expose())
            .ok()
            .filter(is_safe_url)
            .ok_or_else(|| Error::BadResponse("unusable upload address".into()))?;
        // Some WordPress hosts refuse every PUT.
        let method = match self.is_wordpress() {
            true => Method::POST,
            false => Method::PUT,
        };
        let mut attempt = 0;
        loop {
            let body = tokio::fs::File::open(file).await?;
            let sent = self
                .storage
                .request(method.clone(), url.clone())
                .header(CONTENT_TYPE, content_type)
                .header(CONTENT_LENGTH, size)
                .body(body)
                .send()
                .await;
            let error = match sent {
                Ok(response) if response.status().is_success() => return Ok(()),
                Ok(response) => Error::Storage(response.status().as_u16()),
                Err(error) => network(error),
            };
            attempt += 1;
            if attempt >= ATTEMPTS || !is_transient(&error) {
                return Err(error);
            }
            self.back_off(attempt, None).await;
        }
    }

    async fn get<T: DeserializeOwned>(&self, segments: &[&str]) -> Result<T> {
        self.retrying(Method::GET, self.url(segments), None, true)
            .await
    }

    async fn retrying<T: DeserializeOwned>(
        &self,
        method: Method,
        url: Url,
        body: Option<&serde_json::Value>,
        auth: bool,
    ) -> Result<T> {
        let mut attempt = 0;
        loop {
            let error = match self.once(method.clone(), url.clone(), body, auth).await {
                Ok(value) => return Ok(value),
                Err(error) => error,
            };
            let retry_after = match &error {
                Error::Server { retry_after, .. } => *retry_after,
                _ => None,
            };
            attempt += 1;
            if attempt >= ATTEMPTS
                || !is_transient(&error)
                || retry_after.is_some_and(|s| s > MAX_RETRY_AFTER)
            {
                return Err(error);
            }
            self.back_off(attempt, retry_after).await;
        }
    }

    async fn back_off(&self, attempt: u32, retry_after: Option<u64>) {
        let base = self.timing.retry_base * (1 << (attempt - 1));
        let jitter = base.mul_f64(fastrand::f64() / 2.0);
        let asked = Duration::from_secs(retry_after.unwrap_or(0));
        tokio::time::sleep((base + jitter).max(asked)).await;
    }

    async fn once<T: DeserializeOwned>(
        &self,
        method: Method,
        url: Url,
        body: Option<&serde_json::Value>,
        auth: bool,
    ) -> Result<T> {
        self.check_version()?;
        let mut request = self.http.request(method, url).timeout(self.timing.request);
        if auth {
            let token = self.token().ok_or(Error::NotSignedIn)?;
            request = request.header(AUTHORIZATION, format!("Bearer {}", token.expose()));
            if self.is_wordpress() {
                request = request.header(TOKEN_HEADER, token.expose());
            }
        }
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await.map_err(network)?;
        let date = response.headers().get(DATE).and_then(|v| v.to_str().ok());
        if let Some(date) = date.and_then(http_date) {
            *self.clock.write().unwrap_or_else(|e| e.into_inner()) = Some((date, Instant::now()));
        }
        let status = response.status();
        if status.is_success() {
            let bytes = response.bytes().await.map_err(network)?;
            // serde_json errors quote the offending value, which could be a secret.
            return serde_json::from_slice::<Envelope<T>>(&bytes)
                .map(|e| e.data)
                .map_err(|e| {
                    Error::BadResponse(format!("bad JSON at column {}", e.column()).into())
                });
        }
        if status == StatusCode::UNAUTHORIZED && auth {
            return Err(Error::SignedOut);
        }
        let header_wait = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok());
        let body: ErrorBody = response.json().await.unwrap_or_default();
        Err(self.refusal(status.as_u16(), body, header_wait))
    }
}

impl std::fmt::Debug for Api {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Api")
            .field("base", &self.base.as_str())
            .finish_non_exhaustive()
    }
}

/// Worth trying again for a request that is safe to repeat.
pub(crate) fn is_transient(error: &Error) -> bool {
    match error {
        Error::Network(_) => true,
        Error::Server { status, .. } => *status == 429 || *status >= 500,
        Error::Storage(status) => *status == 429 || *status >= 500,
        _ => false,
    }
}

#[cfg(test)]
mod tests;
