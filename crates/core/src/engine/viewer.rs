//! The actor's side of looking at the pages of a chapter (see
//! [`crate::library::viewer`]).

use std::path::Path;
use std::sync::Arc;

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::engine::actor::{Actor, Msg};
use crate::engine::{ChapterId, SiteId, Thumb, ViewSource, ViewWant, Viewing, is_offline};
use crate::error::Error;
use crate::library::viewer::{self, Source, Update};

pub(super) fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

#[derive(Default)]
pub(super) struct ViewerState {
    pub viewing: Option<Viewing>,
    rounds: u64,
    /// Of the chapter being shown.
    active: Option<Active>,
}

struct Active {
    /// Of a chapter of a website.
    site: Option<SiteId>,
    want: watch::Sender<ViewWant>,
    cancel: CancellationToken,
}

impl Actor {
    /// Reads the first page of the next draft that has no small picture yet.
    pub fn next_thumb(&mut self) {
        if self.reading_thumb || self.stopping {
            return;
        }
        let Some(draft) = self.drafts.iter().find(|d| d.thumb.is_none()) else {
            return;
        };
        self.reading_thumb = true;
        let (id, folder, tx) = (draft.id, draft.folder.clone(), self.tx.clone());
        tokio::spawn(async move {
            let read = tokio::task::spawn_blocking(move || viewer::thumbnail(&folder)).await;
            let _ = tx.send(Msg::Thumb(id, read.ok().flatten()));
        });
    }

    pub fn thumb_read(&mut self, id: ChapterId, thumb: Option<Thumb>) {
        self.reading_thumb = false;
        if let Some(draft) = self.drafts.iter_mut().find(|d| d.id == id) {
            draft.thumb = Some(thumb);
        }
    }

    /// Downloads that closing the app cut short.
    pub fn clean_views(&self) {
        let entries = std::fs::read_dir(&self.data_dir).into_iter().flatten();
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with("view-") {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }

    pub fn open_viewer(&mut self, source: ViewSource) {
        self.close_viewer();
        self.viewer.rounds += 1;
        let round = self.viewer.rounds;
        let (site, title, source) = match source {
            ViewSource::Folder { folder, title } => {
                let inserts = self.inserts_of_folder(&folder);
                (None, title, Source::Folder(folder, inserts))
            }
            ViewSource::Chapter { site, id, title } => {
                let found = self.site(site).filter(|site| site.can_copy());
                let Some(api) = found.map(|site| site.api.clone()) else {
                    return;
                };
                let backup = self.library.backup_folder();
                (Some(site), title, Source::Chapter { api, id, backup })
            }
        };
        self.viewer.viewing = Some(Viewing {
            round,
            title,
            busy: true,
            ..Viewing::default()
        });
        let (want, wanted) = watch::channel(ViewWant::default());
        let cancel = CancellationToken::new();
        let tx = self.tx.clone();
        let send: viewer::Send = Arc::new(move |update| {
            let _ = tx.send(Msg::Viewer(round, update));
        });
        let work = self.data_dir.join(format!("view-{round}"));
        tokio::spawn(viewer::run(source, work, wanted, send, cancel.clone()));
        self.viewer.active = Some(Active { site, want, cancel });
    }

    pub fn view_pages(&mut self, want: ViewWant) {
        if let Some(active) = &self.viewer.active {
            active.want.send_if_modified(|now| {
                let changed = *now != want;
                *now = want;
                changed
            });
        }
    }

    pub fn close_viewer(&mut self) {
        if let Some(active) = self.viewer.active.take() {
            active.cancel.cancel();
        }
        self.viewer.viewing = None;
    }

    pub fn close_viewer_of(&mut self, site: SiteId) {
        if self
            .viewer
            .active
            .as_ref()
            .is_some_and(|a| a.site == Some(site))
        {
            self.close_viewer();
        }
    }

    pub fn viewer_message(&mut self, round: u64, update: Update) {
        let Some(viewing) = self.viewer.viewing.as_mut().filter(|v| v.round == round) else {
            return;
        };
        match update {
            Update::Opened(pages) => {
                viewing.busy = false;
                viewing.pages = Arc::new(pages);
            }
            Update::Page(index, page) => {
                if let Some(at) = Arc::make_mut(&mut viewing.pages).get_mut(index) {
                    *at = page;
                }
            }
            Update::Tiles(tiles) => viewing.tiles = Arc::new(tiles),
            Update::Failed(error) => {
                viewing.busy = false;
                viewing.error = Some(match error {
                    Error::Server { status: 404, .. } => {
                        "Chapter ini sudah tidak ada di situs.".into()
                    }
                    Error::NoPages => "Tidak ada gambar yang bisa dibaca di folder ini.".into(),
                    Error::Folder(_) => "Folder ini tidak bisa dibuka lagi.".into(),
                    ref error if is_offline(error) => "Tidak ada internet. Coba lagi nanti.".into(),
                    ref error => error.message(),
                });
                let site = self.viewer.active.as_ref().and_then(|a| a.site);
                if let (Some(site), Error::SignedOut | Error::NotSignedIn) = (site, &error) {
                    self.end_session(site, Some(error.message()));
                }
            }
        }
    }
}
