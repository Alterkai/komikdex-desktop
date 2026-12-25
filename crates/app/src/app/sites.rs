//! The list of sites: signing in and out of each, adding one and removing it.

use komikdex_core::engine::{KOMIKDEX, SiteId};

use super::*;

/// The site behind a row of the list.
fn site_id(key: &str) -> Option<SiteId> {
    key.parse().ok()
}

impl Controller {
    /// Which screen it is, and the rows of the list.
    pub(super) fn refresh_sites(&self, local: &Local) {
        let state = self.window.global::<State>();
        let snapshot = &local.snapshot;
        let sites = &snapshot.sites;
        let komikdex = snapshot.komikdex();
        let alone = sites.len() == 1;

        // The first screen is about KomikDex; the list has the others.
        match &komikdex.account {
            _ if signed_in(snapshot) => state.set_screen(Screen::Main),
            _ if sites.iter().any(|s| s.account == Account::Loading) => {
                state.set_screen(Screen::Loading);
            }
            Account::SigningIn { code, url } => {
                state.set_screen(Screen::SigningIn);
                state.set_code(code.into());
                state.set_url(url.into());
            }
            account => {
                state.set_screen(Screen::SignedOut);
                let reason = match account {
                    Account::SignedOut { reason } => reason.clone(),
                    _ => None,
                };
                state.set_reason(reason.unwrap_or_default().into());
            }
        }
        state.set_account_name(match &komikdex.account {
            Account::SignedIn { name } if alone => name.into(),
            _ => format!("{} situs", sites.len()).into(),
        });
        state.set_one_site(alone);
        state.set_has_library(komikdex.signed_in());

        let outdated = sites.iter().find_map(|site| site.outdated.as_ref());
        state.set_outdated(outdated.is_some());
        let detail = outdated.map(view::outdated_detail);
        state.set_outdated_detail(detail.unwrap_or_default().into());
        let mut open = sites.iter().filter(|site| site.signed_in());
        let blocked = outdated.is_some() && open.all(|site| site.outdated.is_some());
        state.set_blocked(blocked);

        let rows = sites.iter().map(view::site_item).collect();
        sync::sync(&*self.sites, rows, |row| &row.key);
        state.set_adding(snapshot.adding.busy);
        let error = snapshot.adding.error.clone();
        state.set_add_error(error.unwrap_or_default().into());
        state.set_added(snapshot.adding.added.is_some());
    }

    pub(super) fn open_sites(&self) {
        self.send(Command::CloseAddSite);
        self.window.invoke_open_sites();
    }

    pub(super) fn add_site(&self, address: &str) {
        let address = address.trim();
        if !address.is_empty() && !self.local.borrow().snapshot.adding.busy {
            self.send(Command::AddSite(address.into()));
        }
    }

    pub(super) fn sign_in(&self, key: &str) {
        if let Some(id) = site_id(key) {
            self.send(Command::SignIn(id));
        }
    }

    pub(super) fn cancel_sign_in(&self, key: &str) {
        if let Some(id) = site_id(key) {
            self.send(Command::CancelSignIn(id));
        }
    }

    pub(super) fn open_browser(&self, key: &str) {
        let account = site_id(key).and_then(|id| {
            let local = self.local.borrow();
            Some(local.snapshot.site(id)?.account.clone())
        });
        if let Some(Account::SigningIn { url, .. }) = account
            && (url.starts_with("https://") || url.starts_with("http://"))
        {
            self.browse(url);
        }
    }

    pub(super) fn sign_out(&self, key: &str, listed: bool) {
        let Some(id) = site_id(key) else { return };
        let (left, job, name) = {
            let local = self.local.borrow();
            let snapshot = &local.snapshot;
            let job = library::at_work(&snapshot.library).filter(|_| id == KOMIKDEX);
            let name = snapshot.site(id).filter(|_| snapshot.sites.len() > 1);
            let name = name.map(|site| site.name.clone());
            (view::uploads_left(snapshot, id), job, name)
        };
        let to = match &name {
            Some(name) => format!(" ke {name}"),
            None => String::new(),
        };
        let mut body = match (left, job) {
            (0, None) => {
                self.send(Command::SignOut(id));
                return;
            }
            (0, Some(job)) => {
                format!("Masih ada {job}. Kalau kamu keluar, pekerjaan itu berhenti.")
            }
            (left, None) => format!(
                "Masih ada {left} chapter di daftar unggahan{to} yang belum selesai. \
                 Kalau kamu keluar, unggahannya berhenti dulu."
            ),
            (left, Some(job)) => format!(
                "Masih ada {left} chapter di daftar unggahan{to} yang belum selesai, dan {job}. \
                 Kalau kamu keluar, semuanya berhenti."
            ),
        };
        if name.is_some() {
            body.push_str(" Situs lain tetap jalan.");
        }
        let title = match name {
            Some(name) => format!("Keluar dari {name}?"),
            None => "Keluar dari akun?".into(),
        };
        self.ask(
            Confirm::SignOut(id, listed),
            &title,
            &body,
            "Keluar",
            "Batal",
        );
    }

    pub(super) fn back_to_sites(&self, listed: bool) {
        if listed {
            self.window.invoke_open_sites();
        }
    }

    pub(super) fn remove_site(&self, key: &str) {
        let Some(id) = site_id(key) else { return };
        let Some((name, left)) = ({
            let local = self.local.borrow();
            let site = local.snapshot.site(id);
            site.map(|site| (site.name.clone(), view::uploads_left(&local.snapshot, id)))
        }) else {
            return;
        };
        let queue = match left {
            0 => String::new(),
            left => format!(
                " {left} chapter yang belum selesai diunggah ke sana ikut dibuang dari daftar unggahan."
            ),
        };
        let body = format!(
            "Kamu keluar dari situs itu dan aplikasi melupakannya.{queue} \
             Chapter yang sudah ada di situsnya tidak dihapus, dan unggahan ke situs lain tetap jalan."
        );
        let title = format!("Hapus {name} dari daftar?");
        self.ask(Confirm::RemoveSite(id), &title, &body, "Hapus", "Batal");
    }

    /// The box in front of a site, below the header of a series.
    pub(super) fn toggle_site(&self, key: &str) {
        let (id, ids) = (view::site_of_key(key), self.chapters(key));
        let on = {
            let local = self.local.borrow();
            let mut drafts = local.snapshot.drafts.iter();
            let first = drafts.find(|d| ids.contains(&d.id));
            first.is_some_and(|d| d.target(id).is_none())
        };
        self.send(Command::SetSite(ids, id, on));
    }
}

/// On any site, so there is something to do.
pub(super) fn signed_in(snapshot: &Snapshot) -> bool {
    snapshot.sites.iter().any(|site| site.signed_in())
}
