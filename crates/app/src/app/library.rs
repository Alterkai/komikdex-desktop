//! What the window does on the backup page and the optimising page.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use komikdex_core::engine::{
    BackupScope, Command, KOMIKDEX, LibraryJobKind, MangaKey, OptimizeFormat, OptimizeSettings,
    Request, Sample, SampleSide, Snapshot,
};
use slint::{
    ComponentHandle, Image, ModelRc, Rgb8Pixel, SharedPixelBuffer, SharedString, VecModel,
};

use super::project_actions::PROJECT;
use super::{Confirm, Controller, Local};
use crate::library::{self, BACKUP, SLIM};
use crate::{JobView, State, sync, view};

/// About what fits beside the buttons in the narrowest window.
const PATH_LENGTH: usize = 70;

fn percent(part: f32) -> String {
    format!("{}%", (part * 100.0) as u32)
}

fn picture(side: &SampleSide) -> Image {
    Image::from_rgb8(SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
        &side.crop,
        side.crop_width,
        side.crop_height,
    ))
}

fn words(list: impl Iterator<Item = String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from_iter(list.map(SharedString::from)))
}

fn place<T: PartialEq>(list: &[T], value: &T) -> i32 {
    list.iter().position(|v| v == value).unwrap_or(0) as i32
}

/// Only KomikDex has smaller images, so its site is not said.
fn ids(mangas: Vec<MangaKey>) -> Vec<String> {
    mangas.into_iter().map(|manga| manga.id).collect()
}

fn job_running(snapshot: &Snapshot) -> bool {
    snapshot.library.job.as_ref().is_some_and(library::running)
}

impl Controller {
    /// Writes everything about the library into the window.
    pub(super) fn refresh_library(&self, local: &mut Local) {
        let state = self.window.global::<State>();
        let snapshot = &local.snapshot;
        let lib = &snapshot.library;
        let choices = &local.choices;

        if state.get_page() == SLIM && !lib.can_optimize {
            state.set_page(0);
        }
        state.set_can_optimize(lib.can_optimize);
        state.set_library_state(library::page_state(lib));
        state.set_library_error(lib.error.clone().unwrap_or_default().into());

        let busy = job_running(snapshot);
        let outdated = snapshot.komikdex().outdated.is_some();
        state.set_job_running(busy);
        state.set_all_threads(lib.all_threads);
        let usual = state.get_upload_quality_usual();
        state.set_upload_quality(snapshot.upload_quality.map_or(usual, i32::from));
        let job = lib.job.as_ref();
        let left = job.map_or(0, |job| library::work(job).1);
        let remaining = local.job_estimator.remaining(left);
        // The backup page also shows the check and the repair of files.
        let page_of = |kind| match kind {
            LibraryJobKind::Optimize => SLIM,
            _ => BACKUP,
        };
        let of = |kind| job.filter(move |job| page_of(job.kind) == page_of(kind));
        let blocked = state.get_blocked();
        let panel = |kind, page: i32| {
            let at = library::index(page);
            of(kind).map_or_else(JobView::default, |job| {
                let stopped = if page == SLIM { outdated } else { blocked };
                let again = matches!(job.kind, LibraryJobKind::Backup | LibraryJobKind::Optimize);
                let can_retry = again && !stopped && !choices.last[at].is_empty();
                library::job_view(job, choices.failures_open[at], can_retry, remaining)
            })
        };
        let badge = |kind| {
            of(kind)
                .filter(|job| library::running(job))
                .map_or_else(String::new, |job| percent(library::progress(job)))
        };
        state.set_backup_job(panel(LibraryJobKind::Backup, BACKUP));
        state.set_slim_job(panel(LibraryJobKind::Optimize, SLIM));
        state.set_backup_badge(badge(LibraryJobKind::Backup).into());
        let mut slim_badge = badge(LibraryJobKind::Optimize);
        if slim_badge.is_empty() && lib.optimized.iter().any(|c| c.restoring) {
            slim_badge = "•".into();
        }
        state.set_slim_badge(slim_badge.into());
        let finished = snapshot.queue.iter();
        let finished = finished.filter(|c| c.state == komikdex_core::engine::QueuedState::Done);
        let (done, left) = view::work(view::moving(snapshot).chain(finished));
        state.set_upload_badge(if view::running(snapshot) {
            percent(done as f32 / (done + left).max(1) as f32).into()
        } else {
            Default::default()
        });

        let folder = lib
            .backup_folder
            .as_deref()
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        state.set_backup_folder(library::middle(&folder, PATH_LENGTH).into());
        state.set_backup_folder_full(folder.into());

        let backup = library::backup(lib, choices, &snapshot.sites);
        state.set_backup_summary(backup.summary.into());
        state.set_backup_searchable(backup.searchable);
        state.set_backup_search(choices.search[library::index(BACKUP)].as_str().into());
        state.set_backup_all(backup.all);
        state.set_backup_empty(backup.empty.into());
        state.set_backup_button(backup.button.into());
        let scope = library::SCOPES.iter().position(|s| *s == choices.scope);
        state.set_backup_scope(scope.unwrap_or_default() as i32);
        let network = library::network(lib, local.memory.clock);
        state.set_network_shown(network.is_some());
        if let Some(network) = network {
            state.set_network_joined(network.joined);
            state.set_network_title(network.title.into());
            state.set_network_status(network.status.into());
            state.set_network_missing(network.missing.into());
            state.set_network_sends(network.sends);
            state.set_network_request(network.request.into());
            state.set_network_can_save(!busy && !blocked && !network.save.is_empty());
        }
        let checkable = library::checkable(lib, choices);
        state.set_repair_shown(lib.repair.is_some());
        if let Some(repair) = lib.repair {
            state.set_repair_result(library::repair_words(repair).into());
            state.set_repair_missing(repair.images > 0);
            state.set_repair_check_ready(!busy && !blocked && !checkable.is_empty());
            state.set_repair_ready(!busy && !blocked && repair.usable > 0);
        }
        state.set_backup_ready(!busy && !blocked && !backup.start.is_empty());
        state.set_backup_hint(match of(LibraryJobKind::Optimize) {
            Some(_) if busy => "Tunggu sampai optimasi selesai.".into(),
            _ => backup.hint.into(),
        });
        sync::sync(&*self.backup_rows, backup.rows, |row| &row.key);

        let slim = library::slim(lib, choices);
        state.set_slim_searchable(slim.searchable);
        state.set_slim_search(choices.search[library::index(SLIM)].as_str().into());
        state.set_slim_all(slim.all);
        state.set_slim_empty(slim.empty.into());
        state.set_slim_light(slim.light.into());
        state.set_slim_stronger(slim.stronger && !busy);
        state.set_slim_button(slim.button.into());
        state.set_slim_ready(!busy && !outdated && !slim.start.is_empty());
        state.set_slim_hint(match of(LibraryJobKind::Backup) {
            Some(job) if busy && job.kind != LibraryJobKind::Backup => {
                "Tunggu sampai gambar yang hilang selesai diurus.".into()
            }
            Some(_) if busy => "Tunggu sampai cadangan selesai disimpan.".into(),
            _ => slim.hint.into(),
        });
        sync::sync(&*self.slim_rows, slim.rows, |row| &row.key);

        let analysis = library::analysis(lib, &local.preview_from);
        let settings = dialog_settings(&state);
        let preset = library::preset_of(&settings);
        state.set_opt_preset(preset.map_or(-1, |i| i as i32));
        sync::sync(&*self.presets, library::preset_rows(&analysis), |row| {
            &row.name
        });
        state.set_analysis_subject(library::subject(lib, &local.preview_from).into());
        state.set_analysis_note(library::advice(&analysis).into());
        state.set_preview_asked(local.previewed);
        state.set_preview_busy(lib.preview.busy);
        let old = local.old_sample.as_ref().map(Arc::as_ptr);
        let sample = lib.preview.sample.as_ref();
        let sample = sample.filter(|s| local.previewed && Some(Arc::as_ptr(s)) != old);
        if local.shown_sample.as_ref().map(Arc::as_ptr) != sample.map(Arc::as_ptr) {
            if let Some(sample) = sample {
                show_sample(&state, sample);
            } else {
                state.set_preview_page(SharedString::default());
            }
            state.set_preview_shown(sample.is_some());
            local.shown_sample = sample.cloned();
        }
        let current = sample.is_some_and(|s| s.settings == settings);
        state.set_preview_current(current);
        let error = lib.preview.error.as_ref().filter(|_| local.previewed);
        state.set_preview_note(match (sample, error) {
            _ if lib.preview.busy && local.previewed => "Menyiapkan contoh…".into(),
            (_, Some(error)) => error.into(),
            (Some(_), _) if !current => {
                "Pengaturannya sudah diubah. Lihat dulu contoh hasilnya.".into()
            }
            (Some(sample), _) if !sample.replaces => {
                "Halaman ini tidak akan diganti karena hematnya kurang.".into()
            }
            (Some(sample), _) if sample.slices > 1 => format!(
                "Halaman panjang ini dipotong menjadi {} gambar.",
                sample.slices
            )
            .into(),
            (Some(_), _) => SharedString::default(),
            (None, None) => "Contohnya muncul setelah analisis selesai.".into(),
        });
        // Not before there was something to choose by.
        let looked = if state.get_opt_auto() {
            !analysis.busy
        } else {
            !lib.preview.busy && (current || error.is_some())
        };
        state.set_optimize_ready(looked && !busy && !outdated && !local.preview_from.is_empty());
        state.set_optimize_button(match preset {
            Some(preset) => format!("Optimalkan dengan {}", library::PRESETS[preset].0).into(),
            None => "Optimalkan dengan pengaturan ini".into(),
        });

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let mut recent = library::recent(&lib.optimized, now);
        for row in &mut recent {
            row.can_restore &= !outdated;
        }
        state.set_recent_count(recent.len() as i32);
        sync::sync(&*self.recent, recent, |row| &row.key);
    }

    pub(super) fn load_library(&self) {
        if !self.local.borrow().snapshot.library.busy {
            self.send(Command::LoadLibrary);
        }
    }

    pub(super) fn open_page(&self, page: i32) {
        let state = self.window.global::<State>();
        let allowed = {
            let snapshot = &self.local.borrow().snapshot;
            let library = super::site_actions::signed_in(snapshot);
            match page {
                0 => true,
                SLIM => library && snapshot.library.can_optimize,
                PROJECT => library && !snapshot.project.hidden,
                _ => library,
            }
        };
        if !allowed || state.get_page() == page {
            return;
        }
        state.set_page(page);
        match page {
            0 => {}
            PROJECT => {
                self.refresh();
                self.freshen_project();
            }
            _ => self.load_library(),
        }
        self.maybe_ask_network();
        self.maybe_ask_requests();
    }

    /// Ctrl+1 to 4.
    pub(super) fn shortcut(&self, page: i32) {
        if self.window.global::<State>().get_screen() == crate::Screen::Main {
            self.open_page(page);
        }
    }

    pub(super) fn search_mangas(&self, page: i32, text: &str) {
        self.local.borrow_mut().choices.search[library::index(page)] = text.to_string();
        self.refresh();
    }

    pub(super) fn tick_manga(&self, page: i32, key: &str) {
        self.local.borrow_mut().choices.toggle(page, key);
        self.refresh();
    }

    pub(super) fn tick_all(&self, page: i32) {
        {
            let local = &mut *self.local.borrow_mut();
            let lib = &local.snapshot.library;
            let shown = if page == BACKUP {
                library::backup(lib, &local.choices, &local.snapshot.sites)
            } else {
                library::slim(lib, &local.choices)
            };
            local.choices.toggle_all(page, &shown.rows);
        }
        self.refresh();
    }

    pub(super) fn set_backup_scope(&self, at: i32) {
        let scope = usize::try_from(at)
            .ok()
            .and_then(|at| library::SCOPES.get(at));
        if let Some(&scope) = scope {
            self.local.borrow_mut().choices.scope = scope;
            self.refresh();
        }
    }

    /// Asks once whether to take part in the backup network: on the backup page,
    /// once something was saved and nothing else is going on.
    pub(super) fn maybe_ask_network(&self) {
        let ask = {
            let local = self.local.borrow();
            let lib = &local.snapshot.library;
            let unanswered = lib.network.as_ref();
            let unanswered = unanswered.is_some_and(|n| n.joined.is_none() && !n.asked);
            unanswered
                && !local.asked_network
                && self.window.global::<State>().get_page() == BACKUP
                && lib
                    .chapters
                    .iter()
                    .any(|c| c.site == KOMIKDEX && c.backed_up)
                && !job_running(&local.snapshot)
                && local.confirm.is_none()
                && !self.telling_news()
                && !local.looking_at_something()
        };
        if ask {
            self.local.borrow_mut().asked_network = true;
            self.send(Command::NetworkAsked);
            self.ask_network();
        }
    }

    pub(super) fn ask_network(&self) {
        if self.local.borrow().confirm.is_some() {
            return;
        }
        self.ask(
            Confirm::Network,
            "Ikut jaringan cadangan?",
            "KomikDex mencatat siapa menyimpan chapter apa, supaya yang hilang bisa dicari. \
             Yang dikirim: akunmu, nama PC ini, chapter yang tersimpan beserta versinya, ukurannya, \
             pilihan cadanganmu, dan waktunya. Lokasi folder dan isi lain di komputer tidak dikirim. \
             Admin melihat semuanya, pemimpin grup melihat milik grupnya. \
             Bisa diubah kapan saja di halaman Cadangan.",
            "Ikut",
            "Tidak",
        );
    }

    /// Asks a member once what to do when an admin asks for images, on the
    /// backup page; and about new requests wherever the person is.
    pub(super) fn maybe_ask_requests(&self) {
        let (sends, requests) = {
            let local = self.local.borrow();
            let network = local.snapshot.library.network.as_ref();
            let Some(network) = network.filter(|n| n.joined == Some(true)) else {
                return;
            };
            if local.confirm.is_some() || self.telling_news() || local.looking_at_something() {
                return;
            }
            let on_page = self.window.global::<State>().get_page() == BACKUP;
            let new = |r: &Request| !local.asked_requests.contains(&r.chapter);
            (
                network.sends.is_none() && on_page && !job_running(&local.snapshot),
                network.requests.iter().any(new),
            )
        };
        if sends {
            self.ask(
                Confirm::Sends,
                "Kirim gambar kalau admin meminta?",
                "Kalau ada gambar chapter yang hilang di situs, admin bisa memintanya dari cadangan \
                 di PC ini. Hanya gambar yang hilang yang dikirim, selama aplikasi terbuka. \
                 Bisa diubah kapan saja di halaman Cadangan.",
                "Kirim otomatis",
                "Tanya dulu tiap kali",
            );
        } else if requests {
            self.ask_request();
        }
    }

    pub(super) fn ask_request(&self) {
        let requests = {
            let mut local = self.local.borrow_mut();
            let network = local.snapshot.library.network.as_ref();
            let requests = network.map(|n| n.requests.clone()).unwrap_or_default();
            if requests.is_empty() || local.confirm.is_some() {
                return;
            }
            let ids = requests.iter().map(|r| r.chapter.clone());
            local.asked_requests.extend(ids);
            requests
        };
        let body = format!(
            "{} Gambarnya hilang di situs dan ada di cadangan PC ini. Kirim sekarang?",
            library::request_words(&requests)
        );
        let ids = requests.into_iter().map(|r| r.chapter).collect();
        self.ask(
            Confirm::Requests(ids),
            "Admin meminta gambar",
            &body,
            "Kirim",
            "Tolak",
        );
    }

    pub(super) fn check_missing(&self) {
        let mangas = {
            let local = self.local.borrow();
            if job_running(&local.snapshot) {
                return;
            }
            library::checkable(&local.snapshot.library, &local.choices)
        };
        if !mangas.is_empty() {
            self.send(Command::CheckMissing(mangas));
        }
    }

    pub(super) fn save_uncopied(&self) {
        let save = {
            let local = self.local.borrow();
            if job_running(&local.snapshot) {
                return;
            }
            library::network(&local.snapshot.library, local.memory.clock).map(|n| n.save)
        };
        if let Some(save) = save.filter(|save| !save.is_empty()) {
            self.start(BACKUP, save, BackupScope::Chosen);
        }
    }

    fn start(&self, page: i32, mangas: Vec<MangaKey>, scope: BackupScope) {
        {
            let choices = &mut self.local.borrow_mut().choices;
            choices.last[library::index(page)].clone_from(&mangas);
            if page == BACKUP {
                choices.last_scope = scope;
            }
            choices.failures_open = [false; 2];
        }
        self.send(if page == BACKUP {
            match scope {
                BackupScope::Chosen => Command::StartBackup(mangas),
                scope => Command::StartBackupOf(scope),
            }
        } else {
            Command::StartOptimize(ids(mangas))
        });
    }

    /// The main button of a library page. Images are analysed first.
    pub(super) fn start_job(&self, page: i32) {
        let start = {
            let local = self.local.borrow();
            if job_running(&local.snapshot) {
                return;
            }
            let lib = &local.snapshot.library;
            if page == BACKUP {
                library::backup(lib, &local.choices, &local.snapshot.sites).start
            } else {
                library::slim(lib, &local.choices).start
            }
        };
        if start.is_empty() {
            return;
        }
        if page == SLIM {
            self.analyse(ids(start));
        } else {
            let scope = self.local.borrow().choices.scope;
            self.start(page, start, scope);
        }
    }

    fn analyse(&self, mangas: Vec<String>) {
        let state = self.window.global::<State>();
        {
            let local = &mut *self.local.borrow_mut();
            local.preview_from.clone_from(&mangas);
            local.preview_nth = 0;
            local.previewed = false;
            local.awaiting_analysis = true;
            local.method_chosen = false;
            local
                .old_sample
                .clone_from(&local.snapshot.library.preview.sample);
            state.set_opt_widths(words(
                library::WIDTHS.iter().map(|w| library::width_words(*w)),
            ));
            state.set_opt_grays(words(
                library::GRAYS.iter().map(|g| library::grays_words(*g)),
            ));
            state.set_opt_savings(words(library::SAVINGS.iter().map(|s| format!("{s}%"))));
            state.set_opt_quality_min(OptimizeSettings::MIN_QUALITY.into());
            fill_dialog(&state, &OptimizeSettings::default());
            state.set_opt_auto(true);
        }
        let tries = library::PRESETS.iter().map(|(_, preset)| *preset);
        self.send(Command::EstimateOptimize {
            mangas,
            tries: tries.collect(),
        });
        self.refresh();
        self.window.invoke_open_analysis();
        // The same images may have been analysed already.
        self.follow_analysis();
    }

    /// Once the analysis is there: shows a page under the method it recommends,
    /// unless another one was chosen meanwhile.
    pub(super) fn follow_analysis(&self) {
        let best = {
            let local = &mut *self.local.borrow_mut();
            if !local.awaiting_analysis {
                return;
            }
            let analysis = library::analysis(&local.snapshot.library, &local.preview_from);
            if analysis.busy {
                return;
            }
            local.awaiting_analysis = false;
            library::recommended(&analysis).filter(|_| !local.method_chosen)
        };
        if let Some(best) = best {
            fill_dialog(&self.window.global::<State>(), &library::PRESETS[best].1);
        }
        self.preview_settings(false);
        self.refresh();
    }

    pub(super) fn close_analysis(&self) {
        self.local.borrow_mut().awaiting_analysis = false;
        self.window.global::<State>().set_preview_large(false);
    }

    pub(super) fn set_auto(&self, auto: bool) {
        let state = self.window.global::<State>();
        state.set_opt_auto(auto);
        let settings = dialog_settings(&state);
        let (saved, best) = {
            let local = self.local.borrow();
            let lib = &local.snapshot.library;
            let analysis = library::analysis(lib, &local.preview_from);
            (lib.settings, library::recommended(&analysis))
        };
        if !auto && library::preset_of(&saved).is_none() {
            // What was set by hand the last time.
            fill_dialog(&state, &saved);
        } else if auto && library::preset_of(&settings).is_none() {
            let best = best.map_or_else(OptimizeSettings::default, |i| library::PRESETS[i].1);
            fill_dialog(&state, &best);
        }
        self.look_again();
    }

    pub(super) fn choose_preset(&self, index: i32) {
        let preset = usize::try_from(index).ok();
        if let Some((_, preset)) = preset.and_then(|i| library::PRESETS.get(i)) {
            fill_dialog(&self.window.global::<State>(), preset);
        }
        self.look_again();
    }

    /// Shows the page under the settings chosen now, if it does not already.
    fn look_again(&self) {
        let settings = dialog_settings(&self.window.global::<State>());
        let needed = {
            let mut local = self.local.borrow_mut();
            local.method_chosen = true;
            let preview = &local.snapshot.library.preview;
            let shown = preview.sample.as_ref().map(|s| s.settings);
            // The first page comes with the analysis.
            !local.awaiting_analysis && (preview.busy || shown != Some(settings))
        };
        if needed {
            self.preview_settings(false);
        }
        self.refresh();
    }

    /// Starts with what the analysis dialog shows.
    pub(super) fn optimize(&self) {
        let state = self.window.global::<State>();
        let mangas = self.local.borrow().preview_from.clone();
        if !state.get_optimize_ready() || mangas.is_empty() {
            return;
        }
        self.close_analysis();
        self.send(Command::SetOptimizeSettings(dialog_settings(&state)));
        let key = |id| MangaKey { site: KOMIKDEX, id };
        self.start(
            SLIM,
            mangas.into_iter().map(key).collect(),
            BackupScope::Chosen,
        );
    }

    /// Lists the pages that the last method left alone once more.
    pub(super) fn try_stronger(&self) {
        self.send(Command::SetOptimizeSettings(library::PRESETS[0].1));
    }

    pub(super) fn preview_settings(&self, another: bool) {
        let settings = dialog_settings(&self.window.global::<State>());
        let (mangas, nth) = {
            let mut local = self.local.borrow_mut();
            local.preview_nth += usize::from(another);
            local.previewed = true;
            (local.preview_from.clone(), local.preview_nth)
        };
        self.send(Command::PreviewOptimize {
            mangas,
            settings,
            nth,
        });
    }

    pub(super) fn retry_job(&self, page: i32) {
        let scope = self.local.borrow().choices.last_scope;
        let mangas = {
            let local = self.local.borrow();
            if job_running(&local.snapshot) {
                return;
            }
            local.choices.last[library::index(page)].clone()
        };
        if !mangas.is_empty() {
            self.start(page, mangas, scope);
        }
    }

    pub(super) fn toggle_failures(&self, page: i32) {
        {
            let open = &mut self.local.borrow_mut().choices.failures_open[library::index(page)];
            *open = !*open;
        }
        self.refresh();
    }

    pub(super) fn restore_images(&self, id: &str) {
        let body = self
            .local
            .borrow()
            .snapshot
            .library
            .optimized
            .iter()
            .find(|chapter| chapter.id == id)
            .map(|chapter| {
                format!(
                    "{} chapter {} akan memakai gambar lama lagi di situs.",
                    chapter.manga, chapter.number
                )
            });
        if let Some(body) = body {
            self.ask(
                Confirm::RestoreImages(id.to_string()),
                "Kembalikan gambar lama?",
                &body,
                "Kembalikan",
                "Batal",
            );
        }
    }

    pub(super) fn choose_backup_folder(self: &Rc<Self>) {
        self.pick_folder("Pilih folder cadangan", |this, folder| {
            this.send(Command::SetBackupFolder(folder));
        });
    }

    fn restore_from(&self, folder: PathBuf) {
        self.send(Command::RestoreBackup(folder));
        self.window.global::<State>().set_tab(0);
        self.open_page(0);
    }

    /// From the backup folder, or from one chosen now.
    pub(super) fn restore_backup(self: &Rc<Self>, choose: bool) {
        let known = self.local.borrow().snapshot.library.backup_folder.clone();
        match known {
            Some(folder) if !choose => self.restore_from(folder),
            _ => self.pick_folder(
                "Pilih folder cadangan yang mau dipulihkan",
                |this, folder| this.restore_from(folder),
            ),
        }
    }

    pub(super) fn open_backup_folder(&self) {
        if let Some(folder) = &self.local.borrow().snapshot.library.backup_folder {
            show_folder(folder);
        }
    }
}

fn fill_dialog(state: &State<'_>, settings: &OptimizeSettings) {
    state.set_opt_format(i32::from(settings.format == OptimizeFormat::WebpLossless));
    state.set_opt_quality(settings.quality.into());
    state.set_opt_gray(place(&library::GRAYS, &settings.grays));
    state.set_opt_width(place(&library::WIDTHS, &settings.max_width));
    state.set_opt_saving(place(&library::SAVINGS, &settings.min_saving));
}

fn dialog_settings(state: &State<'_>) -> OptimizeSettings {
    let standard = OptimizeSettings::default();
    let at = |index: i32| usize::try_from(index).unwrap_or_default();
    OptimizeSettings {
        format: match state.get_opt_format() {
            0 => OptimizeFormat::Webp,
            _ => OptimizeFormat::WebpLossless,
        },
        quality: u8::try_from(state.get_opt_quality()).unwrap_or(standard.quality),
        grays: *library::GRAYS.get(at(state.get_opt_gray())).unwrap_or(&0),
        max_width: *library::WIDTHS.get(at(state.get_opt_width())).unwrap_or(&0),
        min_saving: *library::SAVINGS
            .get(at(state.get_opt_saving()))
            .unwrap_or(&standard.min_saving),
    }
}

fn show_sample(state: &State<'_>, sample: &Sample) {
    // Another try of the same page is compared at the same place.
    if state.get_preview_page() != sample.page.as_str() {
        state.set_preview_x(sample.middle.0 as f32);
        state.set_preview_y(sample.middle.1 as f32);
    }
    state.set_preview_page(sample.page.as_str().into());
    state.set_preview_before(picture(&sample.before));
    state.set_preview_before_size(library::side_words(&sample.before, None).into());
    state.set_preview_after(picture(&sample.after));
    state.set_preview_after_name(match library::preset_of(&sample.settings) {
        Some(preset) => format!("Sesudah, {}", library::PRESETS[preset].0).into(),
        None => "Sesudah".into(),
    });
    state.set_preview_after_size(
        library::side_words(&sample.after, Some(sample.before.bytes)).into(),
    );
}

/// Opens `folder` in the file manager.
pub(super) fn show_folder(folder: &Path) {
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let child = std::process::Command::new(program).arg(folder).spawn();
    if let Ok(mut child) = child {
        // Waited for elsewhere, so it does not linger as a zombie.
        std::thread::spawn(move || child.wait());
    }
}
