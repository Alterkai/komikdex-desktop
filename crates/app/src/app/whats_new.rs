//! "Yang baru": opens once after an update, and from the account menu.

use slint::{ComponentHandle, ModelRc, TimerMode, VecModel};

use super::{Controller, TOUR_WAITS};
use crate::whats_new::{self, Entry};
use crate::{NewThing, Screen, State, Tour, WhatsNew};

const RELEASES: &str = "https://github.com/Alterkai/komikdex-desktop/releases/tag/v";

impl Controller {
    pub(super) fn telling_news(&self) -> bool {
        self.window.global::<WhatsNew>().get_showing()
    }

    /// `news` waits for the main page and for whatever is open there.
    pub(super) fn set_news(&self, news: Vec<Entry>) {
        self.local.borrow_mut().news_due = !news.is_empty();
        self.fill_news(news);
        self.offer_news();
    }

    pub fn fill_news(&self, news: Vec<Entry>) {
        let several = news.iter().filter(|e| e.version.is_some()).count() > 1;
        let things: Vec<NewThing> = news
            .into_iter()
            .map(|entry| NewThing {
                version: entry.version.filter(|_| several).unwrap_or_default().into(),
                title: entry.title.into(),
                text: entry.text.into(),
            })
            .collect();
        self.window
            .global::<WhatsNew>()
            .set_things(ModelRc::new(VecModel::from(things)));
    }

    pub(super) fn offer_news(&self) {
        let busy = {
            let local = self.local.borrow();
            !local.news_due || local.confirm.is_some() || local.looking_at_something()
        };
        if busy || self.news_timer.running() {
            return;
        }
        let window = self.window.as_weak();
        self.news_timer
            .start(TimerMode::SingleShot, TOUR_WAITS, move || {
                let Some(window) = window.upgrade() else {
                    return;
                };
                let state = window.global::<State>();
                let ready = state.get_screen() == Screen::Main && !state.get_blocked();
                let open = window.global::<WhatsNew>().get_showing()
                    || window.global::<Tour>().get_running();
                if ready && !open {
                    window.invoke_open_whats_new();
                }
            });
    }

    pub(super) fn open_news(&self) {
        self.fill_news(whats_new::since(None));
        self.window.invoke_open_whats_new();
    }

    pub(super) fn news_closed(&self) {
        self.news_timer.stop();
        if std::mem::take(&mut self.local.borrow_mut().news_due) {
            whats_new::remember();
        }
    }

    pub(super) fn open_notes(&self) {
        self.browse(format!("{RELEASES}{}", env!("CARGO_PKG_VERSION")));
    }
}
