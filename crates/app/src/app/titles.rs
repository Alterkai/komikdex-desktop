//! The dialog that adds a title to KomikDex, opened from the manga search.

use komikdex_core::engine::{
    AccessState, ChapterId, Command, KOMIKDEX, NewTitle, Snapshot, TitleInfo,
};
use slint::{Model, ModelRc, SharedString, VecModel};

use super::*;
use crate::{TitleItem, TitleStep};

/// Which part of the dialog the person is at.
enum At {
    Search,
    /// Filling in; `None` is a title AniList was not asked about.
    Form(Option<Box<TitleInfo>>),
    Existing(Box<TitleInfo>),
}

pub(super) struct Adding {
    round: u64,
    ids: Vec<ChapterId>,
    series: String,
    at: At,
    /// What is in the form was sent, so a failure is about it.
    tried: bool,
    shown: Vec<TitleInfo>,
}

/// What the form holds.
struct Fields {
    name: String,
    author: String,
    state: i32,
    genres: String,
    others: String,
    synopsis: String,
}

impl Adding {
    /// The engine's part of this dialog, once it is about this one.
    fn known<'a>(&self, snapshot: &'a Snapshot) -> Option<&'a komikdex_core::engine::AddingTitle> {
        Some(&snapshot.adding_title).filter(|adding| adding.round == self.round)
    }
}

impl Controller {
    /// From the search that is open.
    pub(super) fn open_new_title(&self) {
        let (round, series, chapters) = {
            let mut local = self.local.borrow_mut();
            let local = &mut *local;
            let Some(picking) = local.picking.take_if(|p| p.site == KOMIKDEX) else {
                return;
            };
            local.round += 1;
            let chapters = picking.ids.len();
            local.adding = Some(Adding {
                round: local.round,
                ids: picking.ids,
                series: picking.series.clone(),
                at: At::Search,
                tried: false,
                shown: Vec::new(),
            });
            (local.round, picking.series, chapters)
        };
        self.window.invoke_close_search();
        let state = self.window.global::<State>();
        state.set_title_series(view::picking_subject(&series, chapters).into());
        state.set_title_query(series.as_str().into());
        state.set_title_results(ModelRc::default());
        self.send(Command::OpenNewTitle(round, series));
        self.refresh();
        self.window.invoke_open_new_title();
    }

    /// Asks again what the account may do.
    pub(super) fn retry_titles(&self) {
        let query = self.window.global::<State>().get_title_query();
        let round = self.local.borrow().adding.as_ref().map(|a| a.round);
        if let Some(round) = round {
            self.send(Command::OpenNewTitle(round, query.into()));
        }
    }

    pub(super) fn look_up_title(&self) {
        let query = self.window.global::<State>().get_title_query();
        if self.local.borrow().adding.is_some() {
            self.send(Command::LookUpTitle(query.trim().into()));
            self.refresh();
        }
    }

    pub(super) fn choose_title(&self, index: i32) {
        let chosen = self.local.borrow().adding.as_ref().and_then(|adding| {
            let at = usize::try_from(index).ok()?;
            adding.shown.get(at).cloned()
        });
        let Some(info) = chosen else { return };
        if let Some(existing) = &info.existing {
            let state = self.window.global::<State>();
            state.set_title_existing(existing.title.as_str().into());
            self.go(At::Existing(Box::new(info)));
        } else {
            self.fill(Fields {
                name: info.title.clone(),
                author: info.authors.first().cloned().unwrap_or_default(),
                state: view::status_index(info.status.as_deref()),
                genres: info.genres.join(", "),
                others: info.alternative_titles.join("; "),
                synopsis: info.synopsis.clone(),
            });
            self.go(At::Form(Some(Box::new(info))));
        }
    }

    pub(super) fn fill_title(&self) {
        let typed = self.window.global::<State>().get_title_query();
        let name = {
            let local = self.local.borrow();
            let Some(adding) = &local.adding else { return };
            view::manual_name(&typed, &adding.series)
        };
        self.fill(Fields {
            name,
            author: String::new(),
            state: 0,
            genres: String::new(),
            others: String::new(),
            synopsis: String::new(),
        });
        self.go(At::Form(None));
    }

    fn fill(&self, fields: Fields) {
        let state = self.window.global::<State>();
        state.set_title_name(fields.name.into());
        state.set_title_author(fields.author.into());
        state.set_title_state(fields.state);
        state.set_title_genres(fields.genres.into());
        state.set_title_others(fields.others.into());
        state.set_title_synopsis(fields.synopsis.into());
        // The group of the chapters, when it is one that may.
        let mut local = self.local.borrow_mut();
        let local = &mut *local;
        let Some(adding) = &mut local.adding else {
            return;
        };
        adding.tried = false;
        let groups = match adding.known(&local.snapshot).map(|a| &a.access) {
            Some(AccessState::Groups(groups)) => groups.as_slice(),
            _ => &[],
        };
        let drafts = local.snapshot.drafts.iter();
        let theirs = drafts
            .filter(|d| adding.ids.contains(&d.id))
            .find_map(|d| d.target(KOMIKDEX)?.group);
        let at = groups.iter().position(|g| Some(g.id) == theirs);
        state.set_title_group(at.unwrap_or(0) as i32);
    }

    fn go(&self, at: At) {
        if let Some(adding) = &mut self.local.borrow_mut().adding {
            adding.at = at;
        }
        self.refresh();
    }

    pub(super) fn back_to_titles(&self) {
        self.go(At::Search);
    }

    pub(super) fn open_anilist(&self) {
        let url = match self.local.borrow().adding.as_ref().map(|a| &a.at) {
            Some(At::Form(Some(info)) | At::Existing(info)) => info.url.clone(),
            _ => return,
        };
        if view::is_web(&url) {
            self.browse(url);
        }
    }

    pub(super) fn add_title(&self) {
        let state = self.window.global::<State>();
        if !state.get_title_ready() {
            return;
        }
        let command = {
            let mut local = self.local.borrow_mut();
            let local = &mut *local;
            let Some(adding) = &mut local.adding else {
                return;
            };
            let At::Form(info) = &adding.at else { return };
            let group = match adding.known(&local.snapshot).map(|a| &a.access) {
                Some(AccessState::Direct) => None,
                Some(AccessState::Groups(groups)) => {
                    let at = usize::try_from(state.get_title_group()).unwrap_or(0);
                    match groups.get(at).or(groups.first()) {
                        Some(group) => Some(group.id),
                        None => return,
                    }
                }
                _ => return,
            };
            let title = NewTitle {
                title: state.get_title_name().trim().into(),
                group_id: group,
                author_name: state.get_title_author().trim().into(),
                alternative_titles: view::split(&state.get_title_others(), ';'),
                description: state.get_title_synopsis().trim().into(),
                genres: view::split(&state.get_title_genres(), ','),
                status: view::status_name(state.get_title_state()),
                anilist_id: info.as_ref().and_then(|i| i.anilist_id),
                mal_id: info.as_ref().and_then(|i| i.mal_id),
            };
            adding.tried = true;
            Command::AddTitle(adding.ids.clone(), Box::new(title))
        };
        // At once, so that a second press does nothing.
        state.set_title_ready(false);
        self.send(command);
    }

    /// The title is on KomikDex: the chapters get it as if it was searched.
    pub(super) fn use_existing_title(&self) {
        let chosen = {
            let mut local = self.local.borrow_mut();
            match local.adding.take() {
                Some(Adding {
                    ids,
                    at: At::Existing(info),
                    ..
                }) => info.existing.map(|manga| (ids, manga)),
                other => {
                    local.adding = other;
                    None
                }
            }
        };
        if let Some((ids, manga)) = chosen {
            self.window.invoke_close_new_title();
            self.send(Command::SetManga(ids, KOMIKDEX, manga));
        }
    }

    /// Back to the search of KomikDex, to see whether the title is there.
    pub(super) fn find_title(&self) {
        let name = self.window.global::<State>().get_title_name();
        let ids = self.local.borrow_mut().adding.take().map(|a| a.ids);
        if let Some(ids) = ids {
            self.window.invoke_close_new_title();
            self.pick(ids, KOMIKDEX, Some(name.trim().to_string()));
        }
    }

    /// Draws the dialog, if it is open.
    pub(super) fn refresh_new_title(&self, local: &mut Local) {
        let Some(adding) = &mut local.adding else {
            return;
        };
        let state = self.window.global::<State>();
        let known = adding.known(&local.snapshot);
        if known.is_some_and(|a| a.added) {
            local.adding = None;
            self.window.invoke_close_new_title();
            return;
        }
        let access = known.map_or(&AccessState::Checking, |a| &a.access);
        let (step, message) = match (access, &adding.at) {
            (AccessState::Checking, _) => (TitleStep::Checking, "Memeriksa akunmu…"),
            (AccessState::No, _) => (
                TitleStep::Refused,
                "Hanya pemimpin grup atau staf yang bisa menambah judul. Minta pemimpin grupmu untuk menambahkannya.",
            ),
            (AccessState::Failed(message), _) => (TitleStep::Failed, message.as_str()),
            (_, At::Search) => (TitleStep::Search, ""),
            (_, At::Form(_)) => (TitleStep::Form, ""),
            (_, At::Existing(_)) => (TitleStep::Existing, ""),
        };
        state.set_title_message(message.into());

        let typed = state.get_title_query();
        let found = view::titles(known.map(|a| &a.lookup), &typed);
        state.set_title_fresh(found.fresh);
        state.set_title_status(found.status.into());
        state.set_title_failed(found.failed);
        if adding.shown != found.results || state.get_title_results().row_count() == 0 {
            let items: Vec<TitleItem> = found
                .results
                .iter()
                .map(|info| TitleItem {
                    title: info.title.as_str().into(),
                    note: view::title_note(info).into(),
                    existing: info.existing.is_some(),
                })
                .collect();
            state.set_title_results(ModelRc::new(VecModel::from(items)));
            adding.shown = found.results;
        }

        let direct = *access == AccessState::Direct;
        state.set_title_note(
            if direct {
                "Judul langsung tampil di website."
            } else {
                "Judul ini ditinjau staf dulu sebelum tampil di website. Chapternya sudah bisa kamu upload sekarang."
            }
            .into(),
        );
        let groups: Vec<SharedString> = match access {
            AccessState::Groups(groups) => groups.iter().map(|g| g.name.as_str().into()).collect(),
            _ => Vec::new(),
        };
        if state.get_title_groups().iter().ne(groups.iter().cloned()) {
            state.set_title_groups(ModelRc::new(VecModel::from(groups)));
        }
        state.set_title_has_page(match &adding.at {
            At::Form(Some(info)) | At::Existing(info) => view::is_web(&info.url),
            _ => false,
        });
        let saving = known.is_some_and(|a| a.saving);
        // One that may have made the title stays, whatever is in the form now.
        let problem = known
            .and_then(|a| a.problem.as_ref())
            .filter(|p| p.unsure || adding.tried);
        state.set_title_saving(saving);
        state.set_title_problem(problem.map_or("", |p| &p.message).into());
        let unsure = problem.is_some_and(|p| p.unsure);
        state.set_title_unsure(unsure);
        state.set_title_ready(!saving && !unsure && !state.get_title_name().trim().is_empty());
        // Last, so that what a step shows is there when it appears.
        state.set_title_step(step);
    }
}
