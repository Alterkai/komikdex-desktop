//! Backups that start by themselves: their panel, their dialog and the task of
//! the system.

use super::*;
use crate::Auto;
use crate::auto::{self, Form};
use crate::task::{self, Follower, Registered, Wanted};

/// A list longer than this gets a search field.
const SEARCHABLE: usize = 8;

#[derive(Default)]
pub(super) struct Settings {
    follower: Option<Follower>,
    registered: Arc<Mutex<Registered>>,
    /// Of the open dialog, as far as the window does not hold it.
    form: Form,
}

impl Controller {
    /// Keeps the task of the system like the plan from now on.
    pub fn follow_task(&self, follow: impl Fn(Wanted) -> Registered + Send + 'static) {
        {
            let settings = &mut self.local.borrow_mut().auto;
            let registered = settings.registered.clone();
            let window = self.window.as_weak();
            settings.follower = Some(Follower::new(follow, move |now| {
                *registered.lock().unwrap_or_else(PoisonError::into_inner) = now;
                let _ = window.upgrade_in_event_loop(|w| w.global::<Auto>().invoke_registered());
            }));
        }
        self.refresh();
    }

    pub(super) fn bind_auto(self: &Rc<Self>) {
        let global = self.window.global::<Auto>();
        let bound = |run: fn(&Self)| {
            let weak = Rc::downgrade(self);
            move || {
                if let Some(this) = weak.upgrade() {
                    run(&this);
                }
            }
        };
        global.on_open(bound(Self::open_auto));
        global.on_edited(bound(Self::refresh_auto_dialog));
        global.on_save(bound(Self::save_auto));
        global.on_registered(bound(Self::refresh));
        let weak = Rc::downgrade(self);
        global.on_tick(move |key| {
            if let Some(this) = weak.upgrade() {
                if let Some(key) = library::manga_key(&key) {
                    let chosen = &mut this.local.borrow_mut().auto.form.chosen;
                    if !chosen.remove(&key) {
                        chosen.insert(key);
                    }
                }
                this.refresh_auto_dialog();
            }
        });
        global.set_mangas(ModelRc::from(self.auto_rows.clone()));
    }

    pub(super) fn refresh_auto(&self, local: &mut Local) {
        let auto = &local.snapshot.library.auto;
        // Before that the engine has not told the plan yet.
        if !matches!(local.snapshot.komikdex().account, Account::Loading)
            && let Some(follower) = &mut local.auto.follower
        {
            follower.want(task::wanted(&auto.plan));
        }
        let registered = &local.auto.registered;
        let registered = *registered.lock().unwrap_or_else(PoisonError::into_inner);
        let panel = auto::panel(auto, registered, local.memory.clock);
        let global = self.window.global::<Auto>();
        global.set_title(panel.title.into());
        global.set_status(panel.status.into());
        global.set_trouble(panel.trouble.into());
        global.set_closed_note(panel.closed_note.into());
        global.set_closed_warning(panel.closed_warning);
    }

    fn open_auto(&self) {
        let form = Form::new(&self.local.borrow().snapshot.library.auto.plan);
        let global = self.window.global::<Auto>();
        global.set_every(form.every);
        global.set_time(form.time.as_str().into());
        global.set_weekday(form.weekday);
        global.set_which(form.which);
        global.set_search(SharedString::default());
        global.set_keep(form.keep);
        global.set_days(form.days.as_str().into());
        self.local.borrow_mut().auto.form = form;
        self.refresh_auto_dialog();
        self.window.invoke_open_auto();
    }

    fn auto_form(&self) -> Form {
        let global = self.window.global::<Auto>();
        Form {
            every: global.get_every(),
            time: global.get_time().into(),
            weekday: global.get_weekday(),
            which: global.get_which(),
            chosen: self.local.borrow().auto.form.chosen.clone(),
            keep: global.get_keep(),
            days: global.get_days().into(),
        }
    }

    fn refresh_auto_dialog(&self) {
        let form = self.auto_form();
        let global = self.window.global::<Auto>();
        let local = self.local.borrow();
        let lib = &local.snapshot.library;
        let typed = global.get_search().trim().to_lowercase();
        let sites = &local.snapshot.sites;
        let title = |manga| match library::site_of(manga, sites) {
            Some(site) => format!("{} ({site})", manga.title),
            None => manga.title.clone(),
        };
        let rows = lib
            .mangas
            .iter()
            .map(|manga| MangaRow {
                key: library::row_key(manga).into(),
                title: title(manga).into(),
                ticked: form.chosen.contains(&manga.key()),
                ..Default::default()
            })
            .filter(|row| row.title.to_lowercase().contains(&typed))
            .collect();
        sync::sync(&*self.auto_rows, rows, |row| &row.key);
        global.set_searchable(lib.mangas.len() > SEARCHABLE);
        let note = match form.which {
            0 if sites.iter().any(|site| site.wordpress) => library::NO_GROUPS_THERE,
            0 => "Chapter grupmu, termasuk judul dan chapter yang baru nanti.",
            _ => "Semua yang bisa kamu akses, termasuk yang baru nanti.",
        };
        global.set_scope_note(note.into());
        let plan = form.plan(&lib.auto.plan);
        global.set_ready(plan.is_ok());
        global.set_warning(plan.is_err());
        let note = match plan {
            Ok(plan) => auto::note(&plan, local.memory.clock),
            Err(what) => what,
        };
        global.set_note(note.into());
    }

    fn save_auto(&self) {
        let plan = {
            let form = self.auto_form();
            form.plan(&self.local.borrow().snapshot.library.auto.plan)
        };
        if let Ok(plan) = plan {
            self.window.invoke_close_auto();
            self.send(Command::SetBackupPlan(plan));
        }
    }
}
