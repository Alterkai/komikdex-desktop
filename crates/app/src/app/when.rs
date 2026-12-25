//! The choice of when chapters appear, for a series or for one chapter.

use komikdex_core::engine::{Draft, Problem};
use komikdex_core::schedule::{Plan, Publish};

use super::*;
use crate::when::{self, Form};

/// Where drafts and scheduled chapters are looked after on the website.
const UNPUBLISHED_PAGE: &str = "https://komikdex.net/unggahan?tab=belum-terbit";
const DOWNLOAD_PAGE: &str = "https://github.com/Alterkai/komikdex-desktop/releases/latest";

/// The open dialog is about this row: a header or a chapter.
pub(super) struct Planning {
    key: String,
    /// Of the chapters that take a place in the schedule, in order.
    numbers: Vec<String>,
}

/// In the menu, "Jadwalkan" comes after these.
const PLANS: [Plan; 2] = [Plan::Now, Plan::Draft];

impl Controller {
    pub(super) fn open_publish_menu(&self, key: &str, x: f32, y: f32) {
        let current = self.first_of(key).map(|d| d.plan);
        let scheduled = matches!(current, Some(Plan::Schedule(_)));
        let items = vec![
            "Sekarang, begitu selesai".into(),
            "Simpan sebagai draf".into(),
            if scheduled {
                "Ubah jadwal…".into()
            } else {
                "Jadwalkan…".into()
            },
        ];
        let at = PLANS.iter().position(|&plan| Some(plan) == current);
        let at = at.unwrap_or(PLANS.len()) as i32;
        self.open_menu(Menu::Publish(key.into()), items, at, x, y);
    }

    pub(super) fn publish_chosen(&self, key: &str, index: usize) {
        match PLANS.get(index) {
            Some(&plan) => self.send(Command::SetPlan(self.chapters(key), plan)),
            None => self.plan_series(key),
        }
    }

    fn first_of(&self, key: &str) -> Option<Draft> {
        let ids = self.chapters(key);
        let local = self.local.borrow();
        let mut drafts = local.snapshot.drafts.iter();
        drafts.find(|d| ids.contains(&d.id)).cloned()
    }

    fn plan_series(&self, key: &str) {
        let Some(first) = self.first_of(key) else {
            return;
        };
        let ids = self.chapters(key);
        let (numbers, clock) = {
            let local = self.local.borrow();
            // As the engine counts them.
            let placed = |d: &&Draft| {
                ids.contains(&d.id)
                    && !d.problems.iter().any(|problem| {
                        matches!(
                            problem,
                            Problem::NoNumber
                                | Problem::BadNumber
                                | Problem::NoPages
                                | Problem::Unreadable
                                | Problem::AlreadyExists
                        )
                    })
            };
            let mut placed: Vec<&Draft> = local.snapshot.drafts.iter().filter(placed).collect();
            placed.sort_by(|a, b| {
                view::number_value(&a.number).total_cmp(&view::number_value(&b.number))
            });
            let numbers = placed.iter().map(|d| d.number.trim().to_string()).collect();
            (numbers, local.memory.clock)
        };
        let form = match first.plan {
            Plan::Schedule(schedule) => Form::new(schedule),
            _ => Form::suggested(clock),
        };
        let subject = format!("{}, {} chapter", view::series_name(&first), ids.len());
        self.open_when(key, numbers, form, "Jadwalkan", &subject);
    }

    pub(super) fn edit_time(&self, key: &str) {
        let Some(draft) = self.first_of(key) else {
            return;
        };
        let clock = self.local.borrow().memory.clock;
        let form = match draft.publish {
            Some(Publish::At(at)) => Form::at(at, clock.zone),
            _ => Form {
                gap: 0,
                ..Form::suggested(clock)
            },
        };
        let subject = match draft.number.trim() {
            "" => view::series_name(&draft).to_string(),
            number => format!("{} chapter {number}", view::series_name(&draft)),
        };
        self.open_when(key, Vec::new(), form, "Ubah waktu terbit", &subject);
        let state = self.window.global::<State>();
        state.set_when_own(draft.own_time);
    }

    fn open_when(&self, key: &str, numbers: Vec<String>, form: Form, title: &str, subject: &str) {
        let state = self.window.global::<State>();
        state.set_when_title(title.into());
        state.set_when_subject(subject.into());
        state.set_when_single(parse_chapter_key(key).is_some());
        state.set_when_own(false);
        self.show_form(&form);
        self.local.borrow_mut().planning = Some(Planning {
            key: key.into(),
            numbers,
        });
        self.refresh_when();
        self.window.invoke_open_when();
    }

    fn form(&self) -> Form {
        let state = self.window.global::<State>();
        Form {
            date: state.get_when_date().into(),
            time: state.get_when_time().into(),
            gap: state.get_when_gap(),
            every: state.get_when_every().into(),
        }
    }

    fn show_form(&self, form: &Form) {
        let state = self.window.global::<State>();
        state.set_when_date(form.date.as_str().into());
        state.set_when_time(form.time.as_str().into());
        state.set_when_gap(form.gap);
        state.set_when_every(form.every.as_str().into());
        state.set_when_steps(state.get_when_steps() + 1);
    }

    pub(super) fn refresh_when(&self) {
        let mut local = self.local.borrow_mut();
        local.memory.clock.now = schedule::now();
        let Some(planning) = &local.planning else {
            return;
        };
        let numbers: Vec<&str> = planning.numbers.iter().map(String::as_str).collect();
        let reading = when::read(&self.form(), local.memory.clock, &numbers);
        let state = self.window.global::<State>();
        state.set_when_first(reading.first.into());
        state.set_when_zone(reading.zone.into());
        state.set_when_note(reading.note.into());
        state.set_when_warning(reading.warning);
        state.set_when_ready(reading.ready);
    }

    pub(super) fn when_step(&self, days: i32) {
        let mut form = self.form();
        form.step(days.into(), self.local.borrow().memory.clock);
        self.show_form(&form);
        self.refresh_when();
    }

    pub(super) fn save_when(&self) {
        // It may have been open for long.
        self.refresh_when();
        if !self.window.global::<State>().get_when_ready() {
            return;
        }
        let clock = self.local.borrow().memory.clock;
        let Ok(schedule) = self.form().schedule(clock) else {
            return;
        };
        self.leave_when(|key| match parse_chapter_key(key) {
            Some(id) => Command::SetTime(id, Some(schedule.at(0, clock.zone))),
            None => Command::SetPlan(self.chapters(key), Plan::Schedule(schedule)),
        });
    }

    pub(super) fn follow_plan(&self) {
        self.leave_when(|key| {
            Command::SetTime(parse_chapter_key(key).unwrap_or(ChapterId::MAX), None)
        });
    }

    fn leave_when(&self, command: impl FnOnce(&str) -> Command) {
        let planning = self.local.borrow_mut().planning.take();
        self.window.invoke_close_when();
        if let Some(planning) = planning {
            self.send(command(&planning.key));
        }
    }

    pub(super) fn open_uploads(&self) {
        self.browse(UNPUBLISHED_PAGE.into());
    }

    pub(super) fn open_download(&self) {
        self.browse(DOWNLOAD_PAGE.into());
    }
}
