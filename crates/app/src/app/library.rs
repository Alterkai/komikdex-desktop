//! What the window does on the backup page and the optimising page.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use komikdex_core::engine::{
    Command, LibraryJobKind, OptimizeFormat, OptimizeSettings, Sample, SampleSide, Snapshot,
};
use slint::{
    ComponentHandle, Image, ModelRc, Rgb8Pixel, SharedPixelBuffer, SharedString, VecModel,
};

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
        state.set_job_running(busy);
        let job = lib.job.as_ref();
        let of = |kind| job.filter(move |job| job.kind == kind);
        let panel = |kind, page: i32| {
            let at = library::index(page);
            of(kind).map_or_else(JobView::default, |job| {
                let can_retry = !choices.last[at].is_empty();
                library::job_view(job, choices.failures_open[at], can_retry)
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
        let (done, left) = view::work(&snapshot.queue);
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

        let backup = library::backup(lib, choices);
        state.set_backup_summary(backup.summary.into());
        state.set_backup_searchable(backup.searchable);
        state.set_backup_search(choices.search[library::index(BACKUP)].as_str().into());
        state.set_backup_all(backup.all);
        state.set_backup_empty(backup.empty.into());
        state.set_backup_button(backup.button.into());
        state.set_backup_ready(!busy && !backup.start.is_empty());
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
        state.set_slim_button(slim.button.into());
        state.set_slim_ready(!busy && !slim.start.is_empty());
        state.set_slim_hint(match of(LibraryJobKind::Backup) {
            Some(_) if busy => "Tunggu sampai cadangan selesai disimpan.".into(),
            _ => slim.hint.into(),
        });
        sync::sync(&*self.slim_rows, slim.rows, |row| &row.key);

        state.set_settings_summary(library::settings_words(&lib.settings).into());
        let preset = library::preset_of(&dialog_settings(&state));
        state.set_opt_preset(preset.map_or(-1, |i| i as i32));
        sync::sync(&*self.presets, library::preset_rows(&lib.estimate), |row| {
            &row.name
        });
        state.set_estimate_note(library::estimate_words(lib).into());
        state.set_preview_busy(lib.preview.busy);
        state.set_preview_ready(!local.preview_from.is_empty());
        let sample = lib.preview.sample.as_ref().filter(|_| local.previewed);
        if local.shown_sample.as_ref().map(std::sync::Arc::as_ptr)
            != sample.map(std::sync::Arc::as_ptr)
        {
            if let Some(sample) = sample {
                show_sample(&state, sample);
            } else {
                state.set_preview_page(SharedString::default());
            }
            state.set_preview_shown(sample.is_some());
            local.shown_sample = sample.cloned();
        }
        let changed = sample.is_some_and(|s| s.settings != dialog_settings(&state));
        let error = lib.preview.error.as_ref().filter(|_| local.previewed);
        state.set_preview_note(match (sample, error) {
            _ if lib.preview.busy => SharedString::default(),
            (_, Some(error)) => error.into(),
            (Some(_), _) if changed => {
                "Pengaturannya sudah diubah. Tekan Coba lagi untuk melihat hasilnya.".into()
            }
            (Some(sample), _) if !sample.replaces => {
                "Dengan pengaturan ini, halaman ini tidak diganti karena hematnya kurang.".into()
            }
            (Some(sample), _) if sample.slices > 1 => format!(
                "Halaman panjang ini dipotong menjadi {} gambar.",
                sample.slices
            )
            .into(),
            (Some(_), _) => SharedString::default(),
            (None, None) => {
                "Lihat dulu hasilnya di satu halaman. Gambar di situs tidak berubah.".into()
            }
        });

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let recent = library::recent(&lib.optimized, now);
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
        let allowed = page != SLIM || self.local.borrow().snapshot.library.can_optimize;
        if !allowed || state.get_page() == page {
            return;
        }
        state.set_page(page);
        if page != 0 {
            self.load_library();
        }
    }

    /// Ctrl+1, 2 and 3.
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
                library::backup(lib, &local.choices)
            } else {
                library::slim(lib, &local.choices)
            };
            local.choices.toggle_all(page, &shown.rows);
        }
        self.refresh();
    }

    fn start(&self, page: i32, ids: Vec<String>) {
        {
            let choices = &mut self.local.borrow_mut().choices;
            choices.last[library::index(page)].clone_from(&ids);
            choices.failures_open = [false; 2];
        }
        self.send(if page == BACKUP {
            Command::StartBackup(ids)
        } else {
            Command::StartOptimize(ids)
        });
    }

    /// The main button of a library page.
    pub(super) fn start_job(&self, page: i32) {
        let (shown, confirmed) = {
            let local = self.local.borrow();
            if job_running(&local.snapshot) {
                return;
            }
            let lib = &local.snapshot.library;
            let shown = if page == BACKUP {
                library::backup(lib, &local.choices)
            } else {
                library::slim(lib, &local.choices)
            };
            (shown, local.choices.confirmed)
        };
        if shown.start.is_empty() {
            return;
        }
        if page == SLIM && !confirmed {
            self.ask(
                Confirm::Optimize(shown.start),
                &format!("Optimalkan {} gambar?", shown.images),
                "Gambar di situs diganti dengan yang lebih kecil. Gambar lamanya \
                 disimpan 30 hari, jadi masih bisa dikembalikan.",
                "Optimalkan",
                "Batal",
            );
        } else {
            self.start(page, shown.start);
        }
    }

    pub(super) fn optimize_confirmed(&self, ids: Vec<String>) {
        self.local.borrow_mut().choices.confirmed = true;
        self.start(SLIM, ids);
    }

    pub(super) fn open_settings(&self) {
        let state = self.window.global::<State>();
        {
            let local = &mut *self.local.borrow_mut();
            let lib = &local.snapshot.library;
            if job_running(&local.snapshot)
                && lib
                    .job
                    .as_ref()
                    .is_some_and(|j| j.kind == LibraryJobKind::Optimize)
            {
                return;
            }
            // The ticked ones, else the one with most to do.
            let mut from = library::slim(lib, &local.choices).start;
            if from.is_empty() {
                let most = lib.mangas.iter().filter(|m| m.heavy_pages > 0);
                from.extend(most.max_by_key(|m| m.heavy_pages).map(|m| m.id.clone()));
            }
            local.preview_from = from;
            local.preview_nth = 0;
            local.previewed = false;
            state.set_opt_widths(words(
                library::WIDTHS.iter().map(|w| library::width_words(*w)),
            ));
            state.set_opt_grays(words(
                library::GRAYS.iter().map(|g| library::grays_words(*g)),
            ));
            state.set_opt_savings(words(library::SAVINGS.iter().map(|s| format!("{s}%"))));
            state.set_opt_quality_min(OptimizeSettings::MIN_QUALITY.into());
            fill_dialog(&state, &lib.settings);
            state.set_opt_auto(library::preset_of(&lib.settings).is_some());
        }
        self.estimate();
        self.refresh();
        self.window.invoke_open_settings();
    }

    /// Only while the ready-made choices are shown: it downloads a few pages.
    fn estimate(&self) {
        if !self.window.global::<State>().get_opt_auto() {
            return;
        }
        let mangas = self.local.borrow().preview_from.clone();
        if !mangas.is_empty() {
            let tries = library::PRESETS.iter().map(|(_, preset)| *preset);
            self.send(Command::EstimateOptimize {
                mangas,
                tries: tries.collect(),
            });
        }
    }

    pub(super) fn set_auto(&self, auto: bool) {
        let state = self.window.global::<State>();
        state.set_opt_auto(auto);
        if auto && library::preset_of(&dialog_settings(&state)).is_none() {
            fill_dialog(&state, &OptimizeSettings::default());
        }
        self.estimate();
        self.refresh();
    }

    pub(super) fn choose_preset(&self, index: i32) {
        let preset = usize::try_from(index).ok();
        if let Some((_, preset)) = preset.and_then(|i| library::PRESETS.get(i)) {
            fill_dialog(&self.window.global::<State>(), preset);
        }
        self.refresh();
    }

    pub(super) fn reset_settings(&self) {
        fill_dialog(&self.window.global::<State>(), &OptimizeSettings::default());
        self.set_auto(true);
    }

    pub(super) fn save_settings(&self) {
        let settings = dialog_settings(&self.window.global::<State>());
        self.send(Command::SetOptimizeSettings(settings));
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
        let ids = {
            let local = self.local.borrow();
            if job_running(&local.snapshot) {
                return;
            }
            local.choices.last[library::index(page)].clone()
        };
        if !ids.is_empty() {
            self.start(page, ids);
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
    state.set_preview_page(sample.page.as_str().into());
    state.set_preview_before(picture(&sample.before));
    state.set_preview_before_size(library::side_words(&sample.before, None).into());
    state.set_preview_after(picture(&sample.after));
    state.set_preview_after_size(
        library::side_words(&sample.after, Some(sample.before.bytes)).into(),
    );
}

/// Opens `folder` in the file manager.
fn show_folder(folder: &Path) {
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
