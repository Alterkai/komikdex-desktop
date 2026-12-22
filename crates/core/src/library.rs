//! Local backups and smaller pages. The jobs here run beside the engine's actor
//! and tell it what happened through a [`Reporter`].

pub(crate) mod backup;
pub(crate) mod estimate;
pub(crate) mod index;
pub(crate) mod manifest;
mod names;
pub(crate) mod optimize;
pub(crate) mod preview;
pub(crate) mod restore;
pub(crate) mod store;
pub(crate) mod time;

use std::io::ErrorKind;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::api::Api;
use crate::engine::is_offline;
use crate::error::{Error, Result};

#[derive(Debug)]
pub(crate) enum Report {
    Totals { chapters: usize, pages: usize },
    Current(String),
    Page,
    Bytes(u64),
    ChapterDone,
    Failure { chapter: String, message: String },
    Waiting(String),
    Running,
    BackedUp { chapter: String, version: String },
}

pub(crate) type Reporter = Arc<dyn Fn(Report) + Send + Sync>;

/// What every job needs.
pub(crate) struct Job {
    pub api: Arc<Api>,
    pub cancel: CancellationToken,
    report: Reporter,
    /// The waits after a lost connection, as for the upload queue.
    delays: (Duration, Duration),
    delay: Mutex<Duration>,
}

impl Job {
    pub fn new(
        api: Arc<Api>,
        cancel: CancellationToken,
        report: Reporter,
        delays: (Duration, Duration),
    ) -> Self {
        Self {
            api,
            cancel,
            report,
            delays,
            delay: Mutex::new(delays.0),
        }
    }

    pub fn report(&self, report: Report) {
        (self.report)(report);
    }

    pub fn check(&self) -> Result<()> {
        match self.cancel.is_cancelled() {
            true => Err(Error::Cancelled),
            false => Ok(()),
        }
    }

    pub async fn guard<T>(&self, step: impl Future<Output = T>) -> Result<T> {
        self.check()?;
        self.cancel
            .run_until_cancelled(step)
            .await
            .ok_or(Error::Cancelled)
    }

    fn delay(&self) -> std::sync::MutexGuard<'_, Duration> {
        self.delay.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub async fn wait_for_connection(&self) -> Result<()> {
        self.report(Report::Waiting(
            "Menunggu koneksi internet. Dicoba lagi otomatis.".into(),
        ));
        let delay = {
            let mut next = self.delay();
            let delay = *next;
            *next = (delay * 2).min(self.delays.1);
            delay
        };
        self.guard(tokio::time::sleep(delay)).await?;
        self.report(Report::Running);
        Ok(())
    }

    /// Something got through, so the next wait is short again. A single answer is
    /// not enough: transfers may keep failing while small requests succeed.
    pub fn connected(&self) {
        *self.delay() = self.delays.0;
    }

    /// Repeats `step` for as long as the server cannot be reached.
    pub async fn online<T, F>(&self, mut step: impl FnMut() -> F) -> Result<T>
    where
        F: Future<Output = Result<T>>,
    {
        loop {
            match self.guard(step()).await? {
                Err(error) if is_offline(&error) => self.wait_for_connection().await?,
                result => return result,
            }
        }
    }
}

/// Why one chapter failed: just that chapter, or something that ends the job.
pub(crate) enum Failed {
    Chapter(String),
    Job(Error),
}

pub(crate) fn is_disk_full(error: &Error) -> bool {
    matches!(error, Error::Io(e)
        if matches!(e.kind(), ErrorKind::StorageFull | ErrorKind::QuotaExceeded))
}

impl From<Error> for Failed {
    fn from(error: Error) -> Self {
        let ends_job = is_disk_full(&error)
            || matches!(
                error,
                Error::Cancelled
                    | Error::SignedOut
                    | Error::NotSignedIn
                    | Error::Outdated { .. }
                    | Error::Database(_)
                    | Error::Server { status: 403, .. }
            );
        match ends_job {
            true => Self::Job(error),
            false => Self::Chapter(message(&error)),
        }
    }
}

impl From<std::io::Error> for Failed {
    fn from(error: std::io::Error) -> Self {
        Error::Io(error).into()
    }
}

/// [`Error::message`] speaks of uploads; these jobs need other words.
pub(crate) fn message(error: &Error) -> String {
    let text = match error {
        _ if is_disk_full(error) => "Disk penuh. Kosongkan ruang di drive itu, lalu jalankan lagi.",
        Error::Storage(_) => "Halaman tidak bisa diambil atau dikirim. Jalankan lagi nanti.",
        Error::Io(_) | Error::Folder(_) => {
            "File tidak bisa ditulis. Tutup program yang membuka foldernya, cek izinnya, lalu jalankan lagi."
        }
        Error::SignedOut => "Sesi kamu sudah berakhir. Masuk lagi, lalu jalankan lagi.",
        Error::Server { status: 404, .. } => "Chapter ini sudah tidak ada di situs.",
        _ => return error.message(),
    };
    text.to_string()
}

/// Such as "Judul Manga chapter 12".
pub(crate) fn label(manga: &str, number: f64) -> String {
    format!("{manga} chapter {number}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_disk_ends_the_job_and_says_what_to_do() {
        let full = || Error::Io(ErrorKind::StorageFull.into());
        assert!(matches!(Failed::from(full()), Failed::Job(_)));
        assert!(message(&full()).starts_with("Disk penuh"));
        let denied = Error::Io(ErrorKind::PermissionDenied.into());
        assert!(matches!(Failed::from(denied), Failed::Chapter(_)));
    }
}
