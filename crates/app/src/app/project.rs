//! The project page: folders of titles, their translations and the pages that
//! are added to chapters.

use std::path::Path;

use komikdex_core::project::{Placement, Promo, StageKind, Title};

use super::library_actions::show_folder;
use super::*;
use crate::project::{self as words, Outside};
use crate::{ProjectTitle, Projects, PromoRow, Sample};

pub(super) const PROJECT: i32 = 3;
const PROMOTION: i32 = 2;
/// The folder is read again when someone comes back to it after this long.
const STALE: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(super) struct Showing {
    /// The folder of the chosen title.
    title: Option<PathBuf>,
    typed: String,
    /// The translation whose text was copied last.
    copied: Option<PathBuf>,
    read_at: Option<Instant>,
    /// The picture whose dialog is open, and the titles ticked there.
    pub(super) editing: Option<(Promo, Vec<String>)>,
    /// What is offered in the menu of titles to search in.
    offered: Vec<String>,
    thumbs: HashMap<u64, slint::Image>,
}

/// A stage with several versions, for the menu that asks for one.
pub(super) struct Versions {
    title: PathBuf,
    chapter: String,
    kind: StageKind,
    paths: Vec<PathBuf>,
    folder: PathBuf,
}

impl Showing {
    fn chosen<'a>(&self, titles: &'a [Title]) -> Option<&'a Title> {
        let same = |title: &&Title| Some(&title.folder) == self.title.as_ref();
        titles.iter().find(same).or(titles.first())
    }
}

impl Controller {
    pub(super) fn bind_project(self: &Rc<Self>) {
        let global = self.window.global::<Projects>();
        macro_rules! on {
            ($register:ident, |$this:ident $(, $arg:ident)*| $body:expr) => {{
                let weak = Rc::downgrade(self);
                global.$register(move |$($arg),*| {
                    if let Some($this) = weak.upgrade() {
                        $body;
                    }
                });
            }};
        }
        on!(on_show, |this, view| this.show_view(view));
        on!(on_choose_folder, |this| this.choose_project_folder());
        on!(on_read_again, |this| this.send(Command::ReadProject));
        on!(on_filter_titles, |this, text| {
            this.local.borrow_mut().project.typed = text.into();
            this.refresh();
        });
        on!(on_choose_title, |this, key| {
            this.local.borrow_mut().project.title = Some(PathBuf::from(key.as_str()));
            this.refresh();
        });
        on!(on_open_title, |this| {
            let folder = this.with_title(|title| title.folder.clone());
            if let Some(folder) = folder {
                this.open_path(&folder);
            }
        });
        on!(on_step_clicked, |this, chapter, step, x, y| this
            .step_clicked(&chapter, step, x, y));
        on!(on_prepare, |this, chapter| this.prepare(Some(&chapter)));
        on!(on_prepare_all, |this| this.prepare(None));
        on!(on_search, |this, text| {
            let title = this.local.borrow().snapshot.project.search.title.clone();
            this.search_translations(text.into(), title);
        });
        on!(on_open_title_menu, |this, x, y| this.open_title_menu(x, y));
        on!(on_copy_text, |this, key| this.copy_translation(&key));
        on!(on_open_file, |this, key| this.open_translation(&key));
        on!(on_add_promos, |this| this.choose_promos());
        on!(on_toggle_promo, |this, key| {
            if let Some(promo) = this.promo(&key) {
                let on = !promo.on;
                this.send(Command::SetPromo(Promo { on, ..promo }));
            }
        });
        on!(on_edit_promo, |this, key| this.edit_promo(&key));
        on!(on_set_inside, |this, count| {
            this.place(|placement| placement.inside = count.clamp(0, 2) as u8)
        });
        on!(on_toggle_spot, |this, spot| this.place(|placement| {
            let spot = match spot {
                0 => &mut placement.before,
                1 => &mut placement.early,
                2 => &mut placement.late,
                _ => &mut placement.after,
            };
            *spot = !*spot;
        }));
        on!(on_shuffle, |this| this.place(
            |placement| placement.salt = placement.salt.wrapping_add(1)
        ));
        on!(on_edited, |this| this.refresh_promo_dialog());
        on!(on_tick_title, |this, key| {
            if let Some((_, titles)) = &mut this.local.borrow_mut().project.editing {
                match titles.iter().position(|title| *title == key.as_str()) {
                    Some(at) => drop(titles.remove(at)),
                    None => titles.push(key.into()),
                }
            }
            this.refresh_promo_dialog();
        });
        on!(on_save_promo, |this| this.save_promo());
        on!(on_remove_promo, |this| {
            let editing = this.local.borrow_mut().project.editing.take();
            this.window.invoke_close_promo();
            if let Some((promo, _)) = editing {
                this.send(Command::RemovePromo(promo.id));
            }
        });
        on!(on_promo_closed, |this| this
            .local
            .borrow_mut()
            .project
            .editing = None);
        global.set_titles(ModelRc::from(self.project_titles.clone()));
        global.set_chapters(ModelRc::from(self.project_chapters.clone()));
        global.set_hits(ModelRc::from(self.project_hits.clone()));
        global.set_promos(ModelRc::from(self.promo_rows.clone()));
        global.set_edit_titles(ModelRc::from(self.promo_titles.clone()));
    }

    pub(super) fn refresh_project(&self, local: &mut Local) {
        let state = self.window.global::<State>();
        let project = &local.snapshot.project;
        state.set_has_project(!project.hidden);
        if state.get_page() != PROJECT {
            return;
        }
        let global = self.window.global::<Projects>();
        let showing = &mut local.project;
        let clock = local.memory.clock;
        let folder = project.folder.as_ref();
        global.set_folder(
            folder
                .map_or(String::new(), |f| f.display().to_string())
                .into(),
        );
        global.set_busy(project.busy);
        global.set_error(project.error.clone().unwrap_or_default().into());

        let outside = Outside::new(&local.snapshot);
        let chosen = showing.chosen(&project.titles);
        let rows: Vec<ProjectTitle> = words::titles(
            project,
            &outside,
            &showing.typed,
            chosen.map(|title| &*title.folder),
        );
        global.set_no_titles(project.titles.is_empty());
        sync::sync(&*self.project_titles, rows, |row| &row.key);
        global.set_title_key(chosen.map(words::key).unwrap_or_default().into());
        let mut chapters = Vec::new();
        if let Some(title) = chosen {
            global.set_title_name(title.name.as_str().into());
            let mut note = format!("{} chapter di folder ini", title.chapters.len());
            if !title.notes.is_empty() {
                note += &format!(", {} catatan", title.notes.len());
            }
            global.set_title_note(note.into());
            global.set_ready_count(words::ready(title, &outside).len() as i32);
            chapters = words::chapters(title, &outside);
        }
        sync::sync(&*self.project_chapters, chapters, |row| &row.key);

        let search = &project.search;
        let within = search.title.as_deref().unwrap_or("Semua judul");
        global.set_search_title(within.into());
        global.set_search_caption(words::search_caption(project).into());
        let copied = showing.copied.as_deref();
        let hits = words::hits(&search.hits, &search.query, copied, clock.now);
        sync::sync(&*self.project_hits, hits, |row| &row.key);

        showing
            .thumbs
            .retain(|id, _| project.promos.iter().any(|item| item.promo.id == *id));
        let rows = project.promos.iter().map(|item| {
            let promo = &item.promo;
            if let (Some(thumb), None) = (&item.thumb, showing.thumbs.get(&promo.id)) {
                let image = crate::viewer::image(&thumb.pixels, thumb.width, thumb.height);
                showing.thumbs.insert(promo.id, image);
            }
            PromoRow {
                key: promo.id.to_string().into(),
                name: promo.name.as_str().into(),
                note: words::promo_note(promo, clock).into(),
                on: promo.on,
                ended: words::ended(promo, clock.now),
                thumb: showing.thumbs.get(&promo.id).cloned().unwrap_or_default(),
            }
        });
        sync::sync(&*self.promo_rows, rows.collect(), |row| &row.key);
        let placement = &project.placement;
        global.set_inside(placement.inside.into());
        global.set_before(placement.before);
        global.set_early(placement.early);
        global.set_late(placement.late);
        global.set_after(placement.after);
        let nowhere = !(placement.before || placement.early || placement.late || placement.after);
        global.set_placement_hint(match nowhere && placement.inside > 0 {
            true => "Centang minimal satu tempat supaya promosi ikut masuk.".into(),
            false => "".into(),
        });
        if global.get_view() == PROMOTION {
            let promos: Vec<&Promo> = project.promos.iter().map(|item| &item.promo).collect();
            let samples = words::examples(&local.snapshot, chosen);
            let samples = samples.iter().map(|example| {
                let pages = words::sample(example, &promos, placement, clock.now);
                Sample {
                    name: example.name.as_str().into(),
                    pages: ModelRc::new(VecModel::from(pages)),
                }
            });
            let samples: Vec<Sample> = samples.collect();
            global.set_samples(ModelRc::new(VecModel::from(samples)));
        }
    }

    fn with_title<T>(&self, then: impl FnOnce(&Title) -> T) -> Option<T> {
        let local = self.local.borrow();
        let titles = &local.snapshot.project.titles;
        local.project.chosen(titles).map(then)
    }

    /// Asked for on coming to the page, and on coming back to the window.
    pub(super) fn freshen_project(&self) {
        let state = self.window.global::<State>();
        if state.get_page() != PROJECT {
            return;
        }
        {
            let mut local = self.local.borrow_mut();
            let read_at = local.project.read_at;
            if local.snapshot.project.folder.is_none()
                || read_at.is_some_and(|at| at.elapsed() < STALE)
            {
                return;
            }
            local.project.read_at = Some(Instant::now());
        }
        self.send(Command::ReadProject);
    }

    fn show_view(&self, view: i32) {
        self.window.global::<Projects>().set_view(view);
        self.refresh();
    }

    pub(super) fn hide_project(&self, hide: bool) {
        self.send(Command::HideProject(hide));
        if hide && self.window.global::<State>().get_page() == PROJECT {
            self.open_page(0);
        }
    }

    fn choose_project_folder(self: &Rc<Self>) {
        self.pick_folder("Pilih folder proyek", |this, folder| {
            this.set_project_folder(folder);
        });
    }

    fn set_project_folder(&self, folder: PathBuf) {
        {
            let project = &mut self.local.borrow_mut().project;
            project.title = None;
            project.read_at = Some(Instant::now());
        }
        self.send(Command::SetProjectFolder(folder));
    }

    /// Whether what was dropped is for the page that is open.
    pub(super) fn dropped_on_project(&self, paths: &mut Vec<PathBuf>) -> bool {
        if self.window.global::<State>().get_page() != PROJECT {
            return false;
        }
        if self.window.global::<Projects>().get_view() == PROMOTION {
            self.send(Command::AddPromos(std::mem::take(paths)));
            return true;
        }
        let unset = self.local.borrow().snapshot.project.folder.is_none();
        match (unset, paths.pop()) {
            (true, Some(folder)) if folder.is_dir() => {
                self.set_project_folder(folder);
                true
            }
            (_, last) => {
                paths.extend(last);
                false
            }
        }
    }

    fn step_clicked(&self, key: &str, step: i32, x: f32, y: f32) {
        let Some(&kind) = usize::try_from(step)
            .ok()
            .and_then(|at| StageKind::ALL.get(at))
        else {
            return;
        };
        let stage = self.with_title(|title| {
            let chapter = title.chapters.iter().find(|c| c.key == key)?;
            Some((title.folder.clone(), chapter.clone()))
        });
        let Some((title, chapter)) = stage.flatten() else {
            return;
        };
        let stage = chapter.stage(kind);
        match &stage.versions[..] {
            [] => {}
            [only] => self.open_path(&only.path),
            several => {
                let now = self.local.borrow().memory.clock.now;
                let names: Vec<&str> = several.iter().map(|v| v.name.as_str()).collect();
                let mut items: Vec<SharedString> = words::told_apart(&names)
                    .iter()
                    .zip(several)
                    .map(|(name, v)| format!("{name} ({})", words::ago(v.modified, now)).into())
                    .collect();
                items.push("Buka foldernya".into());
                let current = stage.chosen.map_or(-1, |at| at as i32);
                let versions = Versions {
                    title,
                    chapter: chapter.key.clone(),
                    kind,
                    paths: several.iter().map(|v| v.path.clone()).collect(),
                    folder: chapter.folder.clone(),
                };
                self.open_menu(Menu::Versions(versions), items, current, x, y);
            }
        }
    }

    pub(super) fn version_chosen(&self, versions: Versions, index: usize) {
        match versions.paths.get(index) {
            Some(path) => self.send(Command::PickVersion {
                title: versions.title,
                chapter: versions.chapter,
                kind: versions.kind,
                path: path.clone(),
            }),
            None => self.open_path(&versions.folder),
        }
    }

    /// Adds one finished chapter to the drafts, or all that are ready.
    fn prepare(&self, key: Option<&str>) {
        let ready = {
            let local = self.local.borrow();
            let outside = Outside::new(&local.snapshot);
            let title = local.project.chosen(&local.snapshot.project.titles);
            title.map(|title| words::ready(title, &outside))
        };
        let mut chapters = ready.unwrap_or_default();
        chapters.retain(|(_, chapter)| key.is_none_or(|key| key == chapter));
        if !chapters.is_empty() {
            self.send(Command::PrepareChapters(chapters));
            self.window.global::<State>().set_tab(0);
            self.open_page(0);
        }
    }

    fn search_translations(&self, query: String, title: Option<String>) {
        self.local.borrow_mut().project.copied = None;
        self.send(Command::SearchTranslations { query, title });
    }

    fn open_title_menu(&self, x: f32, y: f32) {
        let (names, current) = {
            let local = self.local.borrow();
            let project = &local.snapshot.project;
            let names: Vec<String> = project.titles.iter().map(|t| t.name.clone()).collect();
            let within = project.search.title.as_ref();
            let current = names.iter().position(|name| Some(name) == within);
            (names, current.map_or(0, |at| at as i32 + 1))
        };
        let items = std::iter::once("Semua judul").chain(names.iter().map(String::as_str));
        let items = items.map(SharedString::from).collect();
        self.local.borrow_mut().project.offered = names;
        self.open_menu(Menu::SearchTitle, items, current, x, y);
    }

    pub(super) fn search_title_chosen(&self, index: usize) {
        let (query, title) = {
            let local = self.local.borrow();
            let title = index.checked_sub(1);
            let title = title.and_then(|at| local.project.offered.get(at).cloned());
            (local.snapshot.project.search.query.clone(), title)
        };
        self.search_translations(query, title);
    }

    fn copy_translation(&self, key: &str) {
        let text = {
            let local = &mut *self.local.borrow_mut();
            let hits = &local.snapshot.project.search.hits;
            let hit = hits.iter().find(|hit| hit.path == Path::new(key));
            let text = hit.and_then(|hit| hit.text.clone());
            if text.is_some() {
                local.project.copied = Some(key.into());
            }
            text
        };
        if let Some(text) = text {
            self.window.invoke_copy_text(SharedString::from(&*text));
            self.refresh();
        }
    }

    fn open_translation(&self, key: &str) {
        let known = {
            let local = self.local.borrow();
            let hits = &local.snapshot.project.search.hits;
            hits.iter().any(|hit| hit.path == Path::new(key))
        };
        if known {
            self.open_path(Path::new(key));
        }
    }

    /// With whatever the system uses for it.
    fn open_path(&self, path: &Path) {
        if cfg!(test) {
            #[cfg(test)]
            self.local
                .borrow_mut()
                .browsed
                .push(path.display().to_string());
        } else {
            show_folder(path);
        }
    }

    fn choose_promos(self: &Rc<Self>) {
        self.dialog(
            "Pilih gambar promosi atau kredit",
            |dialog| {
                dialog
                    .add_filter("Gambar", &["jpg", "jpeg", "png", "webp"])
                    .pick_files()
            },
            |this, files| {
                if let Some(files) = files {
                    let paths = files.iter().map(|f| f.path().to_path_buf()).collect();
                    this.send(Command::AddPromos(paths));
                }
            },
        );
    }

    fn promo(&self, key: &str) -> Option<Promo> {
        let id: u64 = key.parse().ok()?;
        let local = self.local.borrow();
        let mut promos = local.snapshot.project.promos.iter();
        promos
            .find(|item| item.promo.id == id)
            .map(|item| item.promo.clone())
    }

    fn place(&self, change: impl FnOnce(&mut Placement)) {
        let mut placement = self.local.borrow().snapshot.project.placement;
        change(&mut placement);
        self.send(Command::SetPlacement(placement));
    }

    fn edit_promo(&self, key: &str) {
        let Some(promo) = self.promo(key) else { return };
        let global = self.window.global::<Projects>();
        global.set_edit_name(promo.name.as_str().into());
        global.set_edit_kind(promo.credit.into());
        global.set_edit_for(promo.titles.is_some().into());
        global.set_edit_search(SharedString::default());
        {
            let mut local = self.local.borrow_mut();
            let until = words::until_text(promo.until, local.memory.clock.zone);
            global.set_edit_until(until.into());
            let picture = local.project.thumbs.get(&promo.id).cloned();
            global.set_edit_picture(picture.unwrap_or_default());
            let titles = promo.titles.clone().unwrap_or_default();
            local.project.editing = Some((promo, titles));
        }
        self.refresh_promo_dialog();
        self.window.invoke_open_promo();
    }

    fn refresh_promo_dialog(&self) {
        let global = self.window.global::<Projects>();
        let local = self.local.borrow();
        let Some((promo, ticked)) = &local.project.editing else {
            return;
        };
        let known = words::known_titles(&local.snapshot, promo.titles.as_deref().unwrap_or(&[]));
        let typed = global.get_edit_search().trim().to_lowercase();
        let rows = known
            .into_iter()
            .filter(|title| title.to_lowercase().contains(&typed))
            .map(|title| MangaRow {
                key: title.as_str().into(),
                ticked: ticked.contains(&title),
                title: title.into(),
                ..Default::default()
            })
            .collect();
        sync::sync(&*self.promo_titles, rows, |row| &row.key);
        let named = !global.get_edit_name().trim().is_empty();
        let chosen = global.get_edit_for() == 0 || !ticked.is_empty();
        let until = global.get_edit_until();
        // One that is over may keep its date while something else is changed.
        let kept = until == words::until_text(promo.until, local.memory.clock.zone).as_str();
        let until = words::read_until(&until, local.memory.clock).err();
        let until = until.filter(|_| !kept);
        global.set_edit_ready(named && chosen && until.is_none());
        global.set_edit_note(until.unwrap_or_default().into());
    }

    fn save_promo(&self) {
        self.refresh_promo_dialog();
        let global = self.window.global::<Projects>();
        if !global.get_edit_ready() {
            return;
        }
        let (editing, clock) = {
            let mut local = self.local.borrow_mut();
            (local.project.editing.take(), local.memory.clock)
        };
        self.window.invoke_close_promo();
        let Some((promo, titles)) = editing else {
            return;
        };
        let until = words::read_until(&global.get_edit_until(), clock);
        self.send(Command::SetPromo(Promo {
            name: global.get_edit_name().trim().into(),
            credit: global.get_edit_kind() == 1,
            titles: (global.get_edit_for() == 1).then_some(titles),
            until: until.unwrap_or(promo.until),
            ..promo
        }));
    }
}
