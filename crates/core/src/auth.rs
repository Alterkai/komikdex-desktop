//! Browser-approved device login and where the resulting token is kept.

use std::path::PathBuf;

use tokio::time::{Instant, sleep};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::api::{Api, LoginPoll, User, is_safe_url, is_transient};
use crate::error::{Error, Result};
use crate::secret::Secret;

pub trait TokenStore: Send + Sync {
    fn load(&self) -> Result<Option<Secret>>;
    fn save(&self, token: &Secret) -> Result<()>;
    fn delete(&self) -> Result<()>;
}

/// The OS credential store on Windows; a private file elsewhere (development only).
/// Tokens are kept per API address, so a test server never replaces the real one.
pub fn default_token_store(data_dir: &std::path::Path, api_base: &Url) -> Box<dyn TokenStore> {
    #[cfg(windows)]
    {
        let _ = data_dir;
        Box::new(KeyringStore {
            account: api_base.to_string(),
        })
    }
    #[cfg(not(windows))]
    {
        let name = format!("token-{}", &crate::hash_hex(&[api_base.as_str()])[..16]);
        Box::new(FileTokenStore::new(data_dir.join(name)))
    }
}

pub struct FileTokenStore {
    path: PathBuf,
}

impl FileTokenStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

fn store_error(error: std::io::Error) -> Error {
    Error::TokenStore(Box::new(error))
}

impl TokenStore for FileTokenStore {
    fn load(&self) -> Result<Option<Secret>> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => Ok(Some(Secret::new(text.trim()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(store_error(e)),
        }
    }

    fn save(&self, token: &Secret) -> Result<()> {
        use std::io::Write;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(store_error)?;
        }
        // Removed first so an older, more permissive file cannot keep its mode.
        self.delete()?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options
            .open(&self.path)
            .and_then(|mut file| file.write_all(token.expose().as_bytes()))
            .map_err(store_error)
    }

    fn delete(&self) -> Result<()> {
        match std::fs::remove_file(&self.path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(store_error(e)),
            _ => Ok(()),
        }
    }
}

#[cfg(windows)]
pub struct KeyringStore {
    account: String,
}

#[cfg(windows)]
impl KeyringStore {
    fn entry(&self) -> Result<keyring::Entry> {
        keyring::Entry::new("KomikDex Desktop", &self.account)
            .map_err(|e| Error::TokenStore(Box::new(e)))
    }
}

#[cfg(windows)]
impl TokenStore for KeyringStore {
    fn load(&self) -> Result<Option<Secret>> {
        match self.entry()?.get_password() {
            Ok(value) => Ok(Some(Secret::new(value))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(Error::TokenStore(Box::new(e))),
        }
    }

    fn save(&self, token: &Secret) -> Result<()> {
        self.entry()?
            .set_password(token.expose())
            .map_err(|e| Error::TokenStore(Box::new(e)))
    }

    fn delete(&self) -> Result<()> {
        match self.entry()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(Error::TokenStore(Box::new(e))),
        }
    }
}

/// What to show while the person approves in the browser.
pub struct LoginPrompt {
    pub user_code: String,
    pub verify_url: String,
}

/// Only an https (or local) page on the API's own host is ever handed to the OS.
pub fn check_verify_url(api_base: &Url, verify_url: &str) -> Result<Url> {
    Url::parse(verify_url)
        .ok()
        .filter(|url| is_safe_url(url) && url.host_str() == api_base.host_str())
        .ok_or(Error::UnsafeVerifyUrl)
}

pub fn open_browser(url: &Url) {
    // The address is also shown to the user, so a failure needs no handling.
    let _ = webbrowser::open(url.as_str());
}

/// Signs in: asks for a code, opens the browser, waits for the decision.
pub async fn login(
    api: &Api,
    device_name: &str,
    store: &dyn TokenStore,
    open: &(dyn Fn(&Url) + Sync),
    prompt: &(dyn Fn(&LoginPrompt) + Sync),
    cancel: &CancellationToken,
) -> Result<User> {
    let name: String = device_name.trim().chars().take(60).collect();
    let name = if name.is_empty() { "PC" } else { &name };
    let start = cancel
        .run_until_cancelled(api.login_start(name))
        .await
        .ok_or(Error::Cancelled)??;
    let url = check_verify_url(api.base(), &start.verify_url)?;
    prompt(&LoginPrompt {
        user_code: start.user_code,
        verify_url: url.to_string(),
    });
    open(&url);

    let second = api.timing().second;
    let interval = second * start.interval.clamp(1, 60) as u32;
    let deadline = Instant::now() + second * start.expires_in.min(3600) as u32;
    // A compressed test clock must still leave room for real round trips.
    let deadline = deadline.max(Instant::now() + api.timing().request);
    loop {
        cancel
            .run_until_cancelled(sleep(interval))
            .await
            .ok_or(Error::Cancelled)?;
        let answer = cancel
            .run_until_cancelled(api.login_poll(&start.device_code))
            .await
            .ok_or(Error::Cancelled)?;
        match answer {
            Ok(LoginPoll::Pending) => {}
            Ok(LoginPoll::Denied) => return Err(Error::LoginDenied),
            Ok(LoginPoll::Expired) => return Err(Error::LoginExpired),
            Ok(LoginPoll::Approved { token, user }) => {
                api.set_token(Some(token.clone()));
                store.save(&token)?;
                return Ok(user);
            }
            Err(error) if is_transient(&error) && Instant::now() < deadline => {}
            Err(error) => return Err(error),
        }
        if Instant::now() >= deadline {
            return Err(Error::LoginExpired);
        }
    }
}

#[cfg(test)]
mod tests;
