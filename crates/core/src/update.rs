//! New versions of the desktop app, published as GitHub releases.
//!
//! GitHub gets its own client: nothing about KomikDex, token included, is sent to it.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::{StatusCode, redirect};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::api::is_safe_url;

const REPO: &str = "Alterkai/komikdex-desktop";
/// What the installer is started with: no windows, and the app is opened again.
const INSTALL_ARGS: [&str; 4] = [
    "/VERYSILENT",
    "/SUPPRESSMSGBOXES",
    "/NORESTART",
    "/RELAUNCH=1",
];

/// Where releases are looked for. Only tests use other addresses than the default.
#[derive(Debug, Clone)]
pub struct UpdateConfig {
    pub api_base: String,
    /// Downloads must come from here.
    pub download_base: String,
    /// The running version.
    pub current: String,
    /// The installer put this copy here, so a newer installer can replace it.
    pub installed: bool,
    pub max_bytes: u64,
    pub first_check: Duration,
    pub every: Duration,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            api_base: "https://api.github.com".into(),
            download_base: "https://github.com".into(),
            current: env!("CARGO_PKG_VERSION").into(),
            installed: installed_by_setup(),
            max_bytes: 200 * 1024 * 1024,
            first_check: Duration::from_secs(5),
            every: Duration::from_secs(12 * 60 * 60),
        }
    }
}

/// Inno Setup leaves its uninstaller beside the program.
pub fn installed_by_setup() -> bool {
    cfg!(windows)
        && std::env::current_exe()
            .ok()
            .and_then(|exe| Some(exe.parent()?.join("unins000.exe")))
            .is_some_and(|uninstaller| uninstaller.is_file())
}

#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    /// Such as "1.2.0".
    pub version: String,
    /// Its page on GitHub, for the browser.
    pub page: String,
    /// `None` when GitHub gives no checksum; such a file is never run.
    pub asset: Option<Asset>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
    /// Lower case hex.
    pub sha256: String,
}

/// A downloaded installer.
#[derive(Debug, Clone, PartialEq)]
pub struct Package {
    pub path: PathBuf,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateError {
    Network,
    /// The file is not the one the release describes.
    Mismatch,
    Disk,
    Launch,
    Cancelled,
}

impl UpdateError {
    /// Indonesian text for the person using the app.
    pub fn message(self) -> &'static str {
        match self {
            Self::Network => "Gagal mengunduh. Cek internet kamu, lalu coba lagi.",
            Self::Mismatch => "Berkas yang diunduh tidak cocok, jadi tidak dipakai. Coba lagi.",
            Self::Disk => "Pembaruan tidak bisa disimpan. Cek ruang disk kamu, lalu coba lagi.",
            Self::Launch => "Pemasang tidak bisa dibuka. Coba lagi.",
            Self::Cancelled => "Dibatalkan.",
        }
    }
}

#[derive(Deserialize)]
struct RawRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<RawAsset>,
}

#[derive(Deserialize)]
struct RawAsset {
    name: String,
    browser_download_url: String,
    size: u64,
    digest: Option<String>,
}

/// Three plain numbers, nothing before or after them.
fn parse_version(text: &str) -> Option<[u64; 3]> {
    let mut parts = text.split('.');
    let mut number = || {
        let part = parts.next()?;
        let digits = !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        digits.then(|| part.parse().ok()).flatten()
    };
    let version = [number()?, number()?, number()?];
    parts.next().is_none().then_some(version)
}

/// The release to offer, if it is newer than what runs and has our installer.
fn judge(config: &UpdateConfig, raw: RawRelease) -> Option<Release> {
    if raw.draft || raw.prerelease {
        return None;
    }
    let version = raw.tag_name.strip_prefix('v')?;
    if parse_version(version)? <= parse_version(&config.current)? {
        return None;
    }
    let name = format!("KomikDex-Setup-{version}.exe");
    let found = raw.assets.into_iter().find(|asset| asset.name == name)?;
    if !from_our_releases(config, &found.browser_download_url, &raw.tag_name, &name) {
        return None;
    }
    let sha256 = found
        .digest
        .as_deref()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .filter(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase);
    Some(Release {
        version: version.to_string(),
        page: format!("https://github.com/{REPO}/releases/tag/v{version}"),
        asset: sha256.map(|sha256| Asset {
            name,
            url: found.browser_download_url,
            size: found.size,
            sha256,
        }),
    })
}

fn from_our_releases(config: &UpdateConfig, url: &str, tag: &str, name: &str) -> bool {
    let wanted = format!(
        "{}/{REPO}/releases/download/{tag}/{name}",
        config.download_base
    );
    // Parsed first, so that dot segments cannot lead elsewhere.
    Url::parse(url).is_ok_and(|url| url.as_str().eq_ignore_ascii_case(&wanted))
}

fn client(config: &UpdateConfig) -> Option<reqwest::Client> {
    // Tests serve plain http on this machine; the real addresses are https only.
    let local = config.api_base.starts_with("http://");
    let redirects = redirect::Policy::custom(move |attempt| {
        let url = attempt.url();
        let allowed = url.scheme() == "https" || local && is_safe_url(url);
        if allowed && attempt.previous().len() < 5 {
            attempt.follow()
        } else {
            attempt.stop()
        }
    });
    let builder = reqwest::Client::builder()
        .user_agent(format!("komikdex-desktop/{}", config.current))
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(60))
        .redirect(redirects);
    let builder = if local { builder.no_proxy() } else { builder };
    builder.build().ok()
}

/// `Ok(None)` when there is nothing newer; `Err` when that could not be learnt.
/// Neither is worth telling the person about.
pub async fn check(config: &UpdateConfig) -> Result<Option<Release>, UpdateError> {
    let url = format!("{}/repos/{REPO}/releases/latest", config.api_base);
    let response = client(config)
        .ok_or(UpdateError::Network)?
        .get(url)
        .header("accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|_| UpdateError::Network)?;
    match response.status() {
        StatusCode::OK => {}
        // No release was published yet.
        StatusCode::NOT_FOUND => return Ok(None),
        _ => return Err(UpdateError::Network),
    }
    let raw = response.json().await.map_err(|_| UpdateError::Network)?;
    Ok(judge(config, raw))
}

/// Removes what earlier downloads left. An installer that still runs stays.
pub fn clean(data_dir: &Path) {
    let _ = std::fs::remove_dir_all(data_dir.join("updates"));
}

/// Fetches `asset` into the data folder and checks it; `progress` gets percentages.
pub async fn download(
    config: &UpdateConfig,
    asset: &Asset,
    data_dir: &Path,
    cancel: &CancellationToken,
    progress: impl Fn(u8),
) -> Result<Package, UpdateError> {
    if asset.size == 0 || asset.size > config.max_bytes {
        return Err(UpdateError::Mismatch);
    }
    let folder = data_dir.join("updates");
    std::fs::create_dir_all(&folder).map_err(|_| UpdateError::Disk)?;
    // Its own name, as a cancelled attempt may still be removing the last one.
    let partial = folder.join(format!("{}.{:x}.part", asset.name, fastrand::u64(..)));
    let result = tokio::select! {
        () = cancel.cancelled() => Err(UpdateError::Cancelled),
        result = fetch(config, asset, &partial, progress) => result,
    };
    let path = folder.join(&asset.name);
    let result = result.and_then(|()| {
        std::fs::rename(&partial, &path).map_err(|_| UpdateError::Disk)?;
        Ok(Package {
            path,
            size: asset.size,
            sha256: asset.sha256.clone(),
        })
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    result
}

async fn fetch(
    config: &UpdateConfig,
    asset: &Asset,
    partial: &Path,
    progress: impl Fn(u8),
) -> Result<(), UpdateError> {
    let mut response = client(config)
        .ok_or(UpdateError::Network)?
        .get(&asset.url)
        .send()
        .await
        .map_err(|_| UpdateError::Network)?;
    if response.status() != StatusCode::OK {
        return Err(UpdateError::Network);
    }
    let mut file = tokio::fs::File::create(partial)
        .await
        .map_err(|_| UpdateError::Disk)?;
    let mut hasher = Sha256::new();
    let (mut received, mut shown) = (0u64, 0u8);
    while let Some(chunk) = response.chunk().await.map_err(|_| UpdateError::Network)? {
        received += chunk.len() as u64;
        if received > asset.size {
            return Err(UpdateError::Mismatch);
        }
        hasher.update(&chunk);
        file.write_all(&chunk)
            .await
            .map_err(|_| UpdateError::Disk)?;
        let percent = (received * 100 / asset.size) as u8;
        if percent != shown {
            shown = percent;
            progress(percent);
        }
    }
    file.flush().await.map_err(|_| UpdateError::Disk)?;
    if received != asset.size || hex::encode(hasher.finalize()) != asset.sha256 {
        return Err(UpdateError::Mismatch);
    }
    Ok(())
}

impl Package {
    /// Opens the file for reading and checks it again. On Windows nobody can
    /// change, rename or delete it while the returned handle is open.
    fn verify(&self) -> Result<File, UpdateError> {
        let mut options = File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_SHARE_READ: u32 = 1;
            options.share_mode(FILE_SHARE_READ);
        }
        let mut file = options
            .open(&self.path)
            .map_err(|_| UpdateError::Mismatch)?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0; 64 * 1024];
        let mut size = 0u64;
        loop {
            let read = file.read(&mut buffer).map_err(|_| UpdateError::Disk)?;
            if read == 0 {
                break;
            }
            size += read as u64;
            hasher.update(&buffer[..read]);
        }
        if size != self.size || hex::encode(hasher.finalize()) != self.sha256 {
            return Err(UpdateError::Mismatch);
        }
        Ok(file)
    }

    /// Starts the installer on its own; the app should then close.
    pub fn launch(&self) -> Result<(), UpdateError> {
        // Held until the installer runs, so what was checked is what starts.
        let _held = self.verify()?;
        let mut command = std::process::Command::new(&self.path);
        command.args(INSTALL_ARGS);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            use windows_sys::Win32::System::Threading::{
                CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS,
            };
            command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        }
        command.spawn().map_err(|_| UpdateError::Launch)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
