//! Finding our plugin on a WordPress site, from whatever address a person types.

use std::time::Duration;

use reqwest::header::LOCATION;
use reqwest::{StatusCode, redirect};
use serde::Deserialize;
use url::{Position, Url};

use crate::api::{Timing, WORDPRESS, is_loopback, is_safe_url};
use crate::error::{Error, Result, SiteProblem};

const REDIRECTS: usize = 5;
/// WordPress may live in a folder of the site; deeper ones are not tried.
const FOLDERS: usize = 3;
/// Enough for the answer, whatever a site sends instead.
const ANSWER_LIMIT: usize = 64 * 1024;

/// A site that can take chapters.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub api: Url,
    pub name: String,
}

#[derive(Deserialize)]
struct Info {
    /// Its version; nothing else on the web answers with this and the rest.
    #[serde(rename = "plugin")]
    _plugin: String,
    name: String,
    supported: bool,
    api: String,
}

/// The host and, when the site is in one, its folder: "situs.com/blog".
pub fn label(api: &Url) -> String {
    let path = api.path();
    let folder = path
        .strip_suffix(WORDPRESS)
        .and_then(|p| p.strip_suffix("/wp-admin/"))
        .unwrap_or("");
    let port = api.port().map(|p| format!(":{p}")).unwrap_or_default();
    format!("{}{port}{folder}", bare(api))
}

/// Tells the backups of one site from those of another, by the address they name.
/// Empty for KomikDex, whichever address it had.
pub(crate) fn home(api: &str) -> String {
    let url = Url::parse(api).ok();
    url.filter(|url| url.path().ends_with(WORDPRESS))
        .map_or_else(String::new, |url| label(&url))
}

/// The host without a leading "www.".
fn bare(url: &Url) -> &str {
    let host = url.host_str().unwrap_or_default();
    host.strip_prefix("www.").unwrap_or(host)
}

/// The same site, with or without "www.". Another port could be another program.
fn same_site(a: &Url, b: &Url) -> bool {
    bare(a) == bare(b) && (a.port() == b.port())
}

fn problem(url: &Url, problem: SiteProblem) -> Error {
    Error::Site {
        host: bare(url).to_string(),
        problem,
    }
}

/// Https, except on the computer itself; without anything after the path.
fn page(address: &str) -> Option<Url> {
    let address = address.trim();
    let url = match address.contains("://") {
        true => Url::parse(address),
        false => Url::parse(&format!("https://{address}")),
    };
    let mut url = url.ok()?;
    let loopback = is_loopback(&url);
    if url.scheme() == "http" && !loopback {
        url.set_scheme("https").ok()?;
    }
    let named = loopback || url.host_str()?.trim_end_matches('.').contains('.');
    url = Url::parse(&url[..Position::AfterPath]).ok()?;
    (named && is_safe_url(&url)).then_some(url)
}

/// Where the plugin may answer, the most likely place first.
fn places(page: &Url) -> Vec<Url> {
    let parts: Vec<&str> = page.path().split('/').filter(|p| !p.is_empty()).collect();
    let folders = parts
        .iter()
        .take_while(|part| !part.starts_with("wp-") && !part.ends_with(".php"))
        .take(FOLDERS)
        .count();
    let place = |depth: usize| {
        let mut url = page.clone();
        let mut path = parts[..depth].join("/");
        if depth > 0 {
            path.push('/');
        }
        url.set_path(&format!("/{path}wp-admin/{WORDPRESS}"));
        url
    };
    // Someone who names the admin pages has named the right folder.
    match folders < parts.len().min(FOLDERS) {
        true => (0..=folders).rev().map(place).collect(),
        false => (0..=folders).map(place).collect(),
    }
}

struct Finder {
    http: reqwest::Client,
    timeout: Duration,
}

/// What one address answered.
enum Answer {
    Plugin(Url, Info),
    /// WordPress, or something like it, without the plugin.
    Nothing(SiteProblem),
}

impl Finder {
    fn new(page: &Url, timing: Timing) -> Result<Self> {
        let builder = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .user_agent(concat!("kdx/", env!("CARGO_PKG_VERSION")))
            // Followed by hand, so that nothing leads to another site.
            .redirect(redirect::Policy::none());
        let builder = match is_loopback(page) {
            true => builder.no_proxy(),
            false => builder,
        };
        Ok(Self {
            http: builder.build().map_err(|e| Error::Network(Box::new(e)))?,
            timeout: timing.request,
        })
    }

    async fn ask(&self, place: &Url) -> Result<Answer> {
        let mut url = place.clone();
        url.query_pairs_mut()
            .append_pair("action", "komikdex")
            .append_pair("route", "info");
        let unreachable = |_| problem(place, SiteProblem::Unreachable);
        for _ in 0..=REDIRECTS {
            let request = self.http.get(url.clone()).timeout(self.timeout);
            let mut response = request.send().await.map_err(unreachable)?;
            let status = response.status();
            if status.is_redirection() {
                let next = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|to| to.to_str().ok())
                    .and_then(|to| url.join(to).ok());
                let Some(mut next) = next else {
                    return Ok(Answer::Nothing(SiteProblem::NoPlugin));
                };
                if next.scheme() == "http" && !is_loopback(&next) {
                    let _ = next.set_scheme("https");
                }
                if !same_site(&next, place) || !is_safe_url(&next) {
                    let elsewhere = next.host_str().unwrap_or_default().to_string();
                    return Err(problem(place, SiteProblem::Elsewhere(elsewhere)));
                }
                url = next;
                continue;
            }
            let mut body = Vec::new();
            while let Some(part) = response.chunk().await.map_err(unreachable)? {
                body.extend_from_slice(&part);
                if body.len() > ANSWER_LIMIT {
                    return Ok(Answer::Nothing(SiteProblem::NoPlugin));
                }
            }
            #[derive(Deserialize)]
            struct Envelope {
                data: Info,
            }
            if let Ok(Envelope { data }) = serde_json::from_slice(&body) {
                url.set_query(None);
                return Ok(Answer::Plugin(url, data));
            }
            return Ok(Answer::Nothing(match status {
                StatusCode::UNAUTHORIZED
                | StatusCode::FORBIDDEN
                | StatusCode::TOO_MANY_REQUESTS => SiteProblem::Refused,
                _ if status.is_server_error() => SiteProblem::Broken,
                // WordPress says "0" to what no plugin answers.
                _ => SiteProblem::NoPlugin,
            }));
        }
        Ok(Answer::Nothing(SiteProblem::NoPlugin))
    }

    /// The address the site names itself, when it answers there directly: its own
    /// links, such as the one for signing in, have that host.
    async fn settle(&self, answered: Url, info: &Info) -> Url {
        let Some(own) = page(&info.api) else {
            return answered;
        };
        if own == answered || !same_site(&own, &answered) || !own.path().ends_with(WORDPRESS) {
            return answered;
        }
        match self.ask(&own).await {
            Ok(Answer::Plugin(url, _)) if url == own => own,
            _ => answered,
        }
    }
}

/// Asks without any token; the token of a site only ever goes to the address
/// returned here.
pub async fn find(address: &str, timing: Timing) -> Result<Found> {
    let page = page(address).ok_or_else(|| Error::Site {
        host: address.trim().to_string(),
        problem: SiteProblem::BadAddress,
    })?;
    let finder = Finder::new(&page, timing)?;
    let mut worst = SiteProblem::NoPlugin;
    for place in places(&page) {
        match finder.ask(&place).await? {
            Answer::Plugin(url, info) => {
                if !info.supported {
                    return Err(problem(&url, SiteProblem::Theme));
                }
                let api = finder.settle(url, &info).await;
                let name = match info.name.trim() {
                    "" => label(&api),
                    name => name.to_string(),
                };
                return Ok(Found { api, name });
            }
            Answer::Nothing(SiteProblem::NoPlugin) => {}
            Answer::Nothing(why) => worst = why,
        }
    }
    Err(problem(&page, worst))
}

#[cfg(test)]
mod tests;
