//! Backups that start by themselves: from the engine's state to words, and from
//! the dialog to a plan. Pure, like [`crate::view`].

use std::collections::BTreeSet;

use komikdex_core::engine::{AutoBackup, BackupPlan, DEFAULT_KEEP_DAYS, Every, MAX_KEEP_DAYS};
use komikdex_core::schedule::WallTime;

use crate::task::Registered;
use crate::when::{self, Clock, DAYS};

const OFF: i32 = 0;
const DAILY: i32 = 1;
const WEEKLY: i32 = 2;
const CHOSEN: i32 = 1;
const FOR_GOOD: i32 = 1;

/// What the page says.
#[derive(Debug, Default, PartialEq)]
pub struct Panel {
    pub title: String,
    pub status: String,
    pub trouble: String,
    pub closed_note: &'static str,
    pub closed_warning: bool,
}

fn time_text(hour: u8, minute: u8) -> String {
    when::time_text(WallTime {
        year: 2000,
        month: 1,
        day: 1,
        hour,
        minute,
    })
}

pub fn panel(auto: &AutoBackup, registered: Registered, clock: Clock) -> Panel {
    let plan = &auto.plan;
    let time = time_text(plan.hour, plan.minute);
    let on = plan.every != Every::Never;
    let mut title = match plan.every {
        Every::Never => "Cadangan otomatis mati".to_string(),
        Every::Day => format!("Cadangan otomatis tiap hari jam {time}"),
        Every::Week(day) => {
            let day = DAYS[usize::from(day) % DAYS.len()];
            format!("Cadangan otomatis tiap {day} jam {time}")
        }
    };
    if on && let Some(mangas) = &plan.mangas {
        title += &format!(", {} manga", mangas.len());
    }
    let mut status = vec![match auto.last_ok {
        Some(at) => format!("Terakhir berhasil {}.", when::words(at, clock.zone)),
        None => "Belum pernah berhasil.".into(),
    }];
    if let Some(next) = auto.next {
        status.push(format!("Berikutnya {}.", when::words(next, clock.zone)));
    }
    status.push(match plan.keep_days {
        Some(days) => format!("Versi lama disimpan {days} hari."),
        None => "Versi lama disimpan selamanya.".into(),
    });
    if !on && auto.last_ok.is_none() {
        status.remove(0);
    }
    let (closed_note, closed_warning) = match registered {
        Registered::Failed if on => (
            "Jadwalnya ditolak Windows. Biarkan KomikDex terbuka pada jamnya, atau tutup lalu \
             buka lagi untuk mencoba ulang.",
            true,
        ),
        Registered::OnlyWhileOpen if on => ("Hanya jalan selama KomikDex terbuka.", false),
        _ => ("", false),
    };
    Panel {
        title,
        status: status.join(" "),
        trouble: auto.trouble.as_ref().map_or_else(String::new, |t| {
            format!("Gagal {}. {}", when::words(t.at, clock.zone), t.message)
        }),
        closed_note,
        closed_warning,
    }
}

/// What the dialog holds, as typed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Form {
    /// Position in "mati, harian, mingguan".
    pub every: i32,
    pub time: String,
    /// 0 is Monday.
    pub weekday: i32,
    /// Position in "semua, pilih sendiri".
    pub which: i32,
    pub chosen: BTreeSet<String>,
    /// Position in "sementara, selamanya".
    pub keep: i32,
    pub days: String,
}

impl Form {
    pub fn new(plan: &BackupPlan) -> Self {
        let (every, day) = match plan.every {
            Every::Never => (OFF, 1),
            Every::Day => (DAILY, 1),
            Every::Week(day) => (WEEKLY, day),
        };
        Self {
            every,
            time: time_text(plan.hour, plan.minute),
            weekday: (i32::from(day) + 6) % 7,
            which: i32::from(plan.mangas.is_some()),
            chosen: plan.mangas.iter().flatten().cloned().collect(),
            keep: i32::from(plan.keep_days.is_none()),
            days: plan.keep_days.unwrap_or(DEFAULT_KEEP_DAYS).to_string(),
        }
    }

    /// `old` gives what is hidden while there is no schedule.
    pub fn plan(&self, old: &BackupPlan) -> Result<BackupPlan, String> {
        let keep_days = if self.keep == FOR_GOOD {
            None
        } else {
            let days = self.days.trim().parse().ok();
            let days = days.filter(|days| (1..=MAX_KEEP_DAYS).contains(days));
            Some(days.ok_or_else(|| {
                format!("Isi lama simpan dengan angka 1 sampai {MAX_KEEP_DAYS} hari.")
            })?)
        };
        if self.every == OFF {
            return Ok(BackupPlan {
                every: Every::Never,
                keep_days,
                ..old.clone()
            });
        }
        let (hour, minute) =
            when::parse_time(&self.time).ok_or("Jamnya belum benar. Contoh: 20.00.")?;
        if self.which == CHOSEN && self.chosen.is_empty() {
            return Err("Pilih sedikitnya satu manga.".into());
        }
        Ok(BackupPlan {
            every: match self.every {
                WEEKLY => Every::Week(((self.weekday + 1) % 7) as u8),
                _ => Every::Day,
            },
            hour,
            minute,
            mangas: (self.which == CHOSEN).then(|| self.chosen.iter().cloned().collect()),
            keep_days,
        })
    }
}

/// What the dialog says of a plan that can be kept.
pub fn note(plan: &BackupPlan, clock: Clock) -> String {
    match plan.next(clock.now, clock.zone) {
        Some(next) => format!("Berikutnya {}.", when::words(next, clock.zone)),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use komikdex_core::engine::BackupTrouble;
    use komikdex_core::schedule::Zone;

    use super::*;

    /// Friday 25 December 2026, 12.00 UTC.
    const CLOCK: Clock = Clock {
        now: 1_798_200_000,
        zone: Zone(|_| 0),
    };

    fn weekly() -> BackupPlan {
        BackupPlan {
            every: Every::Week(0),
            hour: 7,
            minute: 5,
            mangas: Some(vec!["a".into(), "b".into()]),
            keep_days: None,
        }
    }

    #[test]
    fn a_plan_survives_the_dialog() {
        let daily = BackupPlan {
            every: Every::Day,
            ..BackupPlan::default()
        };
        for day in 0..7 {
            let plan = BackupPlan {
                every: Every::Week(day),
                ..weekly()
            };
            assert_eq!(Form::new(&plan).plan(&daily), Ok(plan));
        }
        assert_eq!(Form::new(&weekly()).weekday, 6, "Sunday comes last");
        for plan in [BackupPlan::default(), daily] {
            assert_eq!(Form::new(&plan).plan(&plan), Ok(plan));
        }
    }

    #[test]
    fn switching_it_off_keeps_the_rest_for_later() {
        let mut form = Form::new(&weekly());
        form.every = OFF;
        form.time = "salah".into();
        let off = form.plan(&weekly()).unwrap();
        assert_eq!(off.every, Every::Never);
        assert_eq!((off.hour, off.mangas), (7, weekly().mangas));
    }

    #[test]
    fn what_cannot_be_kept_is_explained() {
        let old = BackupPlan::default();
        let form = Form::new(&weekly());
        let error = |change: fn(&mut Form)| {
            let mut form = form.clone();
            change(&mut form);
            form.plan(&old).unwrap_err()
        };
        assert!(error(|f| f.time = "25.00".into()).contains("20.00"));
        assert!(error(|f| f.chosen.clear()).contains("satu manga"));
        for days in ["", "0", "-1", "3651", "1,5"] {
            let mut form = form.clone();
            (form.keep, form.days) = (0, days.into());
            assert!(form.plan(&old).unwrap_err().contains("3650"), "{days}");
        }
    }

    #[test]
    fn the_page_says_what_happens_and_what_went_wrong() {
        let mut auto = AutoBackup::default();
        let off = panel(&auto, Registered::Unknown, CLOCK);
        assert_eq!(off.title, "Cadangan otomatis mati");
        assert_eq!(off.status, "Versi lama disimpan 30 hari.");

        auto.plan = weekly();
        auto.last_ok = Some(CLOCK.now);
        auto.next = auto.plan.next(CLOCK.now, CLOCK.zone);
        auto.trouble = Some(BackupTrouble {
            at: CLOCK.now,
            message: "Disk penuh.".into(),
        });
        let on = panel(&auto, Registered::Yes, CLOCK);
        assert_eq!(on.title, "Cadangan otomatis tiap Minggu jam 07.05, 2 manga");
        assert_eq!(
            on.status,
            "Terakhir berhasil Jumat 25 Des 12.00. Berikutnya Minggu 27 Des 07.05. \
             Versi lama disimpan selamanya."
        );
        assert_eq!(on.trouble, "Gagal Jumat 25 Des 12.00. Disk penuh.");
        assert_eq!(on.closed_note, "");
        assert!(panel(&auto, Registered::Failed, CLOCK).closed_warning);
        assert!(!panel(&auto, Registered::OnlyWhileOpen, CLOCK).closed_warning);
        assert_eq!(note(&auto.plan, CLOCK), "Berikutnya Minggu 27 Des 07.05.");
    }
}
