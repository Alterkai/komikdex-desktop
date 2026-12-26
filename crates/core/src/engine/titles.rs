//! Adding a title to KomikDex that is not there yet.

use crate::api::{CreatedTitle, Metadata, NewTitle, TitleAccess};
use crate::engine::actor::Actor;
use crate::engine::sites::SiteMsg;
use crate::engine::{
    AccessState, AddingTitle, ChapterId, GroupRef, KOMIKDEX, Lookup, MangaRef, SaveProblem,
    TitleInfo,
};
use crate::error::{Error, Result};

const UNSURE: &str = "Jawaban situs tidak sampai, jadi belum pasti judulnya sudah dibuat. \
                      Cari dulu judulnya sebelum menambahkan lagi.";

impl Actor {
    pub fn open_new_title(&mut self, round: u64, query: String) {
        self.adding_title = AddingTitle {
            round,
            // One that is still on its way is not forgotten.
            saving: self.adding_title.saving,
            ..AddingTitle::default()
        };
        self.ask_title_access();
        self.look_up_title(query);
    }

    pub fn ask_title_access(&mut self) {
        let session = self.komikdex().session;
        let api = self.komikdex().api.clone();
        self.ask(
            KOMIKDEX,
            async move { api.title_access().await },
            move |result| SiteMsg::TitleAccess(session, result),
        );
    }

    pub fn look_up_title(&mut self, query: String) {
        let query = query.trim().to_string();
        let now = &self.adding_title.lookup;
        if now.busy && now.query == query {
            return;
        }
        self.lookup_id += 1;
        let busy = !query.is_empty();
        self.adding_title.lookup = Lookup {
            query: query.clone(),
            busy,
            ..Lookup::default()
        };
        if busy {
            let (nth, api) = (self.lookup_id, self.komikdex().api.clone());
            self.ask(
                KOMIKDEX,
                async move { api.title_metadata(&query).await },
                move |result| SiteMsg::Metadata(nth, result),
            );
        }
    }

    pub fn add_title(&mut self, ids: Vec<ChapterId>, title: NewTitle) {
        if self.adding_title.saving || title.title.trim().is_empty() {
            return;
        }
        self.adding_title.saving = true;
        self.adding_title.problem = None;
        let api = self.komikdex().api.clone();
        self.ask(
            KOMIKDEX,
            async move { api.create_title(&title).await },
            move |result| SiteMsg::TitleAdded(ids, result),
        );
    }

    pub fn title_access(&mut self, result: Result<TitleAccess>) {
        self.adding_title.access = match result {
            Ok(access) if access.direct => AccessState::Direct,
            Ok(access) if access.groups.is_empty() => AccessState::No,
            Ok(access) => {
                let groups = access.groups.into_iter();
                AccessState::Groups(
                    groups
                        .map(|g| GroupRef {
                            id: g.id,
                            name: g.name,
                        })
                        .collect(),
                )
            }
            Err(error) => {
                let message = error.message();
                self.sign_out_if_refused(KOMIKDEX, &error);
                AccessState::Failed(message)
            }
        };
    }

    pub fn title_metadata(&mut self, nth: u64, result: Result<Vec<Metadata>>) {
        if nth != self.lookup_id {
            return;
        }
        let lookup = &mut self.adding_title.lookup;
        lookup.busy = false;
        match result {
            Ok(list) => lookup.results = list.into_iter().map(info).collect(),
            Err(error) => {
                lookup.error = Some(match &error {
                    // The website says when it is AniList that is down.
                    Error::Server {
                        status: 502..=504,
                        message,
                        ..
                    } => message.clone(),
                    _ => error.message(),
                });
                self.sign_out_if_refused(KOMIKDEX, &error);
            }
        }
    }

    pub fn title_added(&mut self, ids: &[ChapterId], result: Result<CreatedTitle>) {
        self.adding_title.saving = false;
        match result {
            Ok(created) => {
                self.adding_title.added = true;
                if created.is_draft {
                    self.unreviewed.insert(created.id.clone());
                }
                let manga = MangaRef {
                    id: created.id,
                    title: created.title,
                };
                self.set_manga(ids, KOMIKDEX, manga);
            }
            Err(error) => {
                // It may have been made although no usable answer came.
                let unsure = matches!(
                    error,
                    Error::Network(_) | Error::BadResponse(_) | Error::Server { status: 500.., .. }
                );
                self.adding_title.problem = Some(SaveProblem {
                    message: match unsure {
                        true => UNSURE.into(),
                        false => error.message(),
                    },
                    unsure,
                });
                self.sign_out_if_refused(KOMIKDEX, &error);
            }
        }
    }
}

fn info(found: Metadata) -> TitleInfo {
    TitleInfo {
        anilist_id: found.anilist_id,
        mal_id: found.mal_id,
        title: found.title,
        alternative_titles: found.alternative_titles.unwrap_or_default(),
        synopsis: found.synopsis.unwrap_or_default(),
        genres: found.genres.unwrap_or_default(),
        status: found.status,
        kind: found.kind.unwrap_or_default(),
        year: found.year,
        authors: found.authors.unwrap_or_default(),
        url: found.site_url.unwrap_or_default(),
        existing: found.existing.map(|e| MangaRef {
            id: e.id,
            title: e.title,
        }),
    }
}
