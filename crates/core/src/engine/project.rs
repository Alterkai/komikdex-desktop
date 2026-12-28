//! The actor's side of [`crate::project`].

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use crate::engine::actor::{Actor, Msg};
use crate::engine::model::{DraftItem, parse_number};
use crate::engine::scan::{self, folder_key};
use crate::engine::{Thumb, viewer};
use crate::error::Result;
use crate::library::store::LibraryStore;
use crate::library::viewer::small;
use crate::project::promo::{self, Inserts, Placement, Promo};
use crate::project::read::{self, StageKind, Title};
use crate::project::text::{self, Cache, Doc};
use crate::project::{Hit, Project, PromoItem, Settings, TranslationSearch};
use crate::schedule::{self, Publish};

const SETTINGS: &str = "project";
const LOST: &str = "Folder proyek tidak bisa dibuka. Cek apakah drive-nya tersambung.";

/// A picture that was copied in.
pub(in crate::engine) struct Added {
    name: String,
    file: String,
    thumb: Option<Thumb>,
}

pub(in crate::engine) enum ProjectMsg {
    /// Of which reading.
    Read(u64, std::io::Result<Vec<Title>>),
    Indexed(u64, Vec<Doc>),
    /// Of which search.
    Found(u64, usize, Vec<Hit>),
    /// With the names of files that are no pictures.
    Added(Vec<Added>, Vec<String>),
    Thumbs(Vec<(u64, Option<Thumb>)>),
}

#[derive(Default)]
pub(in crate::engine) struct ProjectState {
    settings: Settings,
    busy: bool,
    error: Option<String>,
    titles: Arc<Vec<Title>>,
    /// Goes up with every reading; only the newest counts.
    round: u64,
    docs: Option<Arc<Vec<Doc>>>,
    cache: Arc<Mutex<Cache>>,
    search: TranslationSearch,
    searches: u64,
    thumbs: HashMap<u64, Option<Thumb>>,
    /// Series and number of folders that were prepared here, as their own names do
    /// not tell.
    pub known: HashMap<PathBuf, (String, String)>,
}

impl ProjectState {
    pub fn open(store: &LibraryStore) -> Result<Self> {
        let text = store.setting(SETTINGS)?.unwrap_or_default();
        Ok(Self {
            settings: serde_json::from_str(&text).unwrap_or_default(),
            ..Self::default()
        })
    }

    pub fn view(&self) -> Project {
        let settings = &self.settings;
        Project {
            folder: settings.folder.clone(),
            hidden: settings.hidden,
            busy: self.busy,
            error: self.error.clone(),
            titles: self.titles.clone(),
            search: self.search.clone(),
            promos: settings
                .promos
                .iter()
                .map(|promo| PromoItem {
                    promo: promo.clone(),
                    thumb: self.thumbs.get(&promo.id).cloned().flatten(),
                })
                .collect(),
            placement: settings.placement,
        }
    }
}

/// Copies a picture that uploads can use; `None` when it is none.
fn take_in(path: &Path, dir: &Path) -> Option<Added> {
    let data = std::fs::read(path).ok()?;
    let extension = match image::guess_format(&data).ok()? {
        image::ImageFormat::Jpeg => "jpg",
        image::ImageFormat::Png => "png",
        image::ImageFormat::WebP => "webp",
        _ => return None,
    };
    let file = format!("{}.{extension}", &crate::hash_data(&data)[..24]);
    let to = dir.join(&file);
    std::fs::create_dir_all(dir).ok()?;
    std::fs::write(&to, &data).ok()?;
    let thumb = small(&to);
    if thumb.is_none() {
        // It was just written here.
        let _ = std::fs::remove_file(&to);
        return None;
    }
    let name = path.file_stem()?.to_string_lossy().replace('_', " ");
    Some(Added {
        name: name.trim().to_string(),
        file,
        thumb,
    })
}

fn is_credit(name: &str) -> bool {
    let name = name.to_lowercase();
    ["kredit", "credit", "staf"]
        .iter()
        .any(|word| name.contains(word))
}

impl Actor {
    pub fn promo_dir(&self) -> PathBuf {
        self.data_dir.join(promo::DIR)
    }

    fn tell_project(&self, make: impl FnOnce() -> Vec<ProjectMsg> + Send + 'static) {
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            for message in make() {
                let _ = tx.send(Msg::Project(message));
            }
        });
    }

    /// Pictures nothing uses any more go, the others are read for the list.
    pub fn start_project(&mut self) {
        let dir = self.promo_dir();
        let promos = &self.project.settings.promos;
        let queued = self.queue.iter().filter_map(|q| q.inserts.as_ref());
        let used: HashSet<PathBuf> = queued
            .flat_map(|i| i.promos.iter().chain(&i.credits))
            .map(|extra| extra.path.clone())
            .chain(promos.iter().map(|p| dir.join(&p.file)))
            .collect();
        let wanted: Vec<(u64, PathBuf)> =
            promos.iter().map(|p| (p.id, dir.join(&p.file))).collect();
        self.tell_project(move || {
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                if !used.contains(&entry.path()) {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
            let thumbs = wanted.iter().map(|(id, path)| (*id, small(path)));
            vec![ProjectMsg::Thumbs(thumbs.collect())]
        });
    }

    fn save_project(&mut self) {
        let text = serde_json::to_string(&self.project.settings).unwrap_or_default();
        if let Err(error) = self.library.store().set_setting(SETTINGS, &text) {
            self.notice = Some(error.message());
        }
    }

    pub fn set_project_folder(&mut self, folder: PathBuf) {
        self.project.settings.folder = Some(folder);
        self.project.titles = Arc::default();
        self.project.docs = None;
        self.project.search = TranslationSearch::default();
        self.save_project();
        // What is being read is of another folder.
        self.project.busy = false;
        self.read_project();
    }

    pub fn hide_project(&mut self, hidden: bool) {
        self.project.settings.hidden = hidden;
        self.save_project();
    }

    pub fn read_project(&mut self) {
        let Some(folder) = self.project.settings.folder.clone() else {
            return;
        };
        if self.project.busy {
            return;
        }
        self.project.busy = true;
        self.project.round += 1;
        let round = self.project.round;
        self.tell_project(move || vec![ProjectMsg::Read(round, read::read(&folder))]);
    }

    /// Reads the texts of what is listed now.
    fn index_project(&mut self) {
        let round = self.project.round;
        let (titles, cache) = (self.project.titles.clone(), self.project.cache.clone());
        self.tell_project(move || {
            let mut cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
            vec![ProjectMsg::Indexed(round, text::index(&titles, &mut cache))]
        });
    }

    pub fn search_translations(&mut self, query: String, title: Option<String>) {
        self.project.search = TranslationSearch {
            query,
            title,
            busy: true,
            total: self.project.search.total,
            hits: self.project.search.hits.clone(),
        };
        self.search_docs();
    }

    fn search_docs(&mut self) {
        self.project.searches += 1;
        let id = self.project.searches;
        // Otherwise once the texts were read.
        let Some(docs) = self.project.docs.clone() else {
            self.project.search.busy = self.project.settings.folder.is_some();
            return;
        };
        let search = &self.project.search;
        let (query, title) = (search.query.clone(), search.title.clone());
        self.tell_project(move || {
            let (total, hits) = text::search(&docs, &query, title.as_deref());
            vec![ProjectMsg::Found(id, total, hits)]
        });
    }

    pub fn pick_version(&mut self, title: &Path, chapter: &str, kind: StageKind, path: PathBuf) {
        let key = read::pick_key(title, chapter, kind);
        self.project.settings.picks.insert(key, path);
        read::mark(
            Arc::<Vec<Title>>::make_mut(&mut self.project.titles),
            &self.project.settings.picks,
        );
        self.save_project();
        self.index_project();
    }

    /// Lists the results of these chapters as drafts, named as the project has them.
    pub fn prepare_chapters(&mut self, chapters: &[(PathBuf, String)]) {
        let mut folders = Vec::new();
        for title in self.project.titles.iter() {
            for chapter in &title.chapters {
                let wanted = |(folder, key): &(PathBuf, String)| {
                    *folder == title.folder && *key == chapter.key
                };
                if let Some(done) = chapter.done.current()
                    && chapters.iter().any(wanted)
                {
                    let names = (title.name.clone(), chapter.number.clone());
                    self.project.known.insert(folder_key(&done.path), names);
                    folders.push(done.path.clone());
                }
            }
        }
        // In reading order, unlike the list.
        folders.reverse();
        if folders.is_empty() {
            return;
        }
        self.scanning += 1;
        self.notice = None;
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            let _ = tx.send(Msg::Scanned(scan::scan_only(&folders)));
        });
    }

    pub fn add_promos(&mut self, paths: Vec<PathBuf>) {
        let dir = self.promo_dir();
        self.tell_project(move || {
            let (mut added, mut refused) = (Vec::new(), Vec::new());
            for path in paths {
                match take_in(&path, &dir) {
                    Some(one) => added.push(one),
                    None => refused.push(viewer::file_name(&path)),
                }
            }
            vec![ProjectMsg::Added(added, refused)]
        });
    }

    pub fn set_promo(&mut self, promo: Promo) {
        let promos = &mut self.project.settings.promos;
        if let Some(known) = promos.iter_mut().find(|p| p.id == promo.id) {
            // Its picture is not up to the window.
            *known = Promo {
                file: known.file.clone(),
                ..promo
            };
            self.save_project();
        }
    }

    /// The picture stays until the next start, as waiting uploads may need it.
    pub fn remove_promo(&mut self, id: u64) {
        self.project.settings.promos.retain(|p| p.id != id);
        self.save_project();
    }

    pub fn set_placement(&mut self, placement: Placement) {
        self.project.settings.placement = placement;
        self.save_project();
    }

    /// The extra pages a draft would be uploaded with.
    pub fn inserts(&self, draft: &DraftItem, publish: Option<Publish>) -> Option<Inserts> {
        let settings = &self.project.settings;
        if settings.promos.is_empty() || draft.backup {
            return None;
        }
        let mut titles = vec![draft.series.as_str()];
        titles.extend(
            draft
                .targets
                .iter()
                .filter_map(|to| Some(to.manga.as_ref()?.title.as_str())),
        );
        let number = parse_number(&draft.number);
        let number = number.map_or_else(|| draft.number.clone(), |n| n.to_string());
        let at = match publish {
            Some(Publish::At(at)) => at,
            _ => schedule::now(),
        };
        let dir = self.promo_dir();
        Inserts::choose(
            &settings.promos,
            settings.placement,
            &dir,
            &titles,
            &number,
            at,
        )
    }

    /// Those of the draft or the queued chapter in this folder.
    pub fn inserts_of_folder(&self, folder: &Path) -> Option<Inserts> {
        if let Some(at) = self.drafts.iter().position(|d| d.folder == folder) {
            let publish = self.publish_times().get(at).copied().flatten();
            return self.inserts(&self.drafts[at], publish);
        }
        let queued = self.queue.iter().find(|q| q.folder == folder)?;
        queued.inserts.clone()
    }

    pub fn project_message(&mut self, message: ProjectMsg) {
        match message {
            ProjectMsg::Read(round, _) | ProjectMsg::Indexed(round, _)
                if round != self.project.round => {}
            ProjectMsg::Read(_, result) => {
                self.project.busy = false;
                match result {
                    Ok(mut titles) => {
                        self.project.error = None;
                        read::mark(&mut titles, &self.project.settings.picks);
                        self.project.titles = Arc::new(titles);
                        self.index_project();
                    }
                    Err(_) => self.project.error = Some(LOST.into()),
                }
            }
            ProjectMsg::Indexed(_, docs) => {
                self.project.docs = Some(Arc::new(docs));
                self.search_docs();
            }
            ProjectMsg::Found(id, total, hits) if id == self.project.searches => {
                let search = &mut self.project.search;
                search.busy = false;
                search.total = total;
                search.hits = Arc::new(hits);
            }
            ProjectMsg::Found(..) => {}
            ProjectMsg::Added(added, refused) => {
                for one in added {
                    let promos = &mut self.project.settings.promos;
                    let id = promos.iter().map(|p| p.id + 1).max().unwrap_or(1);
                    let id = id.max(
                        self.project
                            .thumbs
                            .keys()
                            .map(|id| id + 1)
                            .max()
                            .unwrap_or(1),
                    );
                    promos.push(Promo {
                        id,
                        credit: is_credit(&one.name),
                        name: one.name,
                        file: one.file,
                        on: true,
                        titles: None,
                        until: None,
                    });
                    self.project.thumbs.insert(id, one.thumb);
                }
                if !refused.is_empty() {
                    self.notice = Some(format!(
                        "Tidak bisa dipakai sebagai gambar promosi: {}. Pakai JPG, PNG, atau WebP.",
                        refused.join(", ")
                    ));
                }
                self.save_project();
            }
            ProjectMsg::Thumbs(thumbs) => {
                for (id, thumb) in thumbs {
                    self.project.thumbs.entry(id).or_insert(thumb);
                }
            }
        }
    }
}
