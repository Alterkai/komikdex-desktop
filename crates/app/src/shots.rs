//! Renders a demo scene to a PNG without a display.
//!
//! `--shot <scene> <out.png> [--light] [--size 1080x720] [--scale 2]`

use std::sync::Arc;
use std::time::{Duration, Instant};

use komikdex_core::engine::{Engine, QueuedState};
use slint::platform::WindowEvent;
use slint::{ComponentHandle, Model};

use crate::headless::{self, settle};
use crate::task::Registered;
use crate::{Actions, Auto, Projects, State, Tour, Viewer, app, demo};

pub fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let (mut light, mut size, mut scale) = (false, (1080.0f32, 720.0f32), 2.0f32);
    let [name, out, options @ ..] = args else {
        return Err("usage: --shot <scene> <out.png> [--light] [--size WxH] [--scale N]".into());
    };
    let mut options = options.iter();
    while let Some(option) = options.next() {
        match option.as_str() {
            "--light" => light = true,
            "--scale" => scale = options.next().ok_or("--scale needs a value")?.parse()?,
            "--size" => {
                let value = options.next().ok_or("--size needs a value")?;
                let (w, h) = value.split_once('x').ok_or("size is WxH")?;
                size = (w.parse()?, h.parse()?);
            }
            other => return Err(format!("unknown option {other}").into()),
        }
    }

    let adapter = headless::install()?;

    let engine_name = match name.as_str() {
        "drop" | "problems" | "undo" => "drafts",
        "undo-queue" => "sites-queue",
        "slim-large" => "slim-analysis",
        "about" | "menu" | "signout" | "whats-new" | "whats-new-many" => "both",
        "project-edit" => "project-promo",
        "tour" | "tour-backup" | "tour-slim" | "tour-project" | "tour-end" => "empty",
        "tour-drafts" => "drafts",
        "sites-menu" => "sites",
        "sites-remove" => "sites-queue",
        "sites-search" => "sites",
        "schedule-menu" | "schedule-dialog" | "schedule-one" => "schedule",
        other => other,
    };
    let engine = Arc::new(demo::DemoEngine::new(engine_name, Arc::new(|_| {})));
    let controller = app::Controller::new(|_| match name.as_str() {
        "newer" => Err(app::Failure {
            message: komikdex_core::Error::NewerData.message(),
            needs_newer: true,
        }),
        _ => Ok(engine.clone() as Arc<dyn Engine>),
    })?;
    let window = controller.window();
    window.set_scheme(if light { 2 } else { 1 });
    let state = window.global::<State>();
    state.set_font("Inter".into());

    adapter.dispatch_event(WindowEvent::ScaleFactorChanged {
        scale_factor: scale,
    });
    window.window().set_size(slint::PhysicalSize::new(
        (size.0 * scale) as u32,
        (size.1 * scale) as u32,
    ));
    window.show()?;

    // A second look 20 seconds later, so there is an estimate to show.
    let mut snapshot = engine.snapshot();
    for chapter in &mut snapshot.queue {
        if let QueuedState::Uploading { done, .. } = &mut chapter.state {
            *done += 7;
        }
    }
    if name != "newer" {
        controller.apply(snapshot, Instant::now() + Duration::from_secs(20));
    }
    settle();

    if name.starts_with("backup") {
        window.global::<Actions>().invoke_open_page(1);
    } else if name.starts_with("slim") {
        window.global::<Actions>().invoke_open_page(2);
    } else if name.starts_with("project") {
        window.global::<Actions>().invoke_open_page(3);
    }
    settle();

    let actions = window.global::<Actions>();
    match name.as_str() {
        "viewer" | "viewer-page" | "viewer-problem" | "viewer-error" => {
            let rows = state.get_drafts();
            let row = rows.iter().find(|row| !row.header && !row.site);
            actions.invoke_preview_draft(row.ok_or("no chapter to preview")?.key);
            // The area is measured, then its parts are asked for.
            for _ in 0..3 {
                settle();
                controller.apply(engine.snapshot(), Instant::now());
            }
            let page = match name.as_str() {
                "viewer-page" => Some("1"),
                "viewer-problem" => Some("4"),
                _ => None,
            };
            if let Some(page) = page {
                window.global::<Viewer>().invoke_jump(page.into());
                settle();
                controller.apply(engine.snapshot(), Instant::now());
            }
        }
        "backup-chapters" => {
            let frieren = demo::manga("Frieren: Beyond Journey's End");
            actions.invoke_show_chapters(format!("0/{}", frieren.id).into());
        }
        "backup-settings" | "backup-sites-settings" => window.global::<Auto>().invoke_open(),
        "backup-mine" | "backup-sites-mine" => actions.invoke_set_backup_scope(0),
        "backup-network-ask" | "backup-network-sends" | "backup-network-request" => {
            controller.apply(engine.snapshot(), Instant::now())
        }
        "backup-settings-mine" => {
            let auto = window.global::<Auto>();
            auto.invoke_open();
            auto.set_every(1);
            auto.set_which(0);
            auto.invoke_edited();
        }
        "backup-auto-failed" => {
            controller.follow_task(|_| Registered::Failed);
            // It answers from another thread.
            std::thread::sleep(Duration::from_millis(50));
            controller.apply(engine.snapshot(), Instant::now());
        }
        "backup-done" | "backup-done-closed" => {
            // Started from this window, so the failed ones can be tried again.
            let done = engine.snapshot();
            actions.invoke_start_job(1);
            controller.apply(done, Instant::now());
            if name == "backup-done" {
                actions.invoke_toggle_failures(1);
            }
        }
        "slim-list" | "slim-recent" => {
            actions.invoke_tick_manga(
                2,
                format!("0/{}", demo::manga("Frieren: Beyond Journey's End").id).into(),
            );
        }
        "slim-analysing" | "slim-analysis" | "slim-large" | "slim-manual" => {
            actions.invoke_tick_manga(
                2,
                format!("0/{}", demo::manga("Frieren: Beyond Journey's End").id).into(),
            );
            actions.invoke_start_job(2);
            if name != "slim-analysing" {
                controller.apply(engine.snapshot(), Instant::now());
                controller.apply(engine.snapshot(), Instant::now());
            }
            state.set_preview_large(name == "slim-large");
            if name == "slim-manual" {
                actions.invoke_set_auto(false);
                state.set_opt_quality(70);
                actions.invoke_settings_edited();
            }
        }
        name if name.starts_with("add-title") => {
            let header = state
                .get_drafts()
                .iter()
                .find(|row| row.header && row.series == "Frieren")
                .ok_or("no series to add")?;
            actions.invoke_pick_manga(header.key.clone());
            settle();
            actions.invoke_open_new_title();
            controller.apply(engine.snapshot(), Instant::now());
            settle();
            if name == "add-title-existing" {
                actions.invoke_choose_title(1);
            } else if name == "add-title-manual" {
                actions.invoke_fill_title();
            } else if name != "add-title" {
                actions.invoke_choose_title(0);
            }
            settle();
            if name == "add-title-lost" {
                actions.invoke_add_title();
                controller.apply(engine.snapshot(), Instant::now());
            }
        }
        "search" => {
            let header = state
                .get_drafts()
                .iter()
                .find(|row| row.header && row.series == "Frieren")
                .ok_or("no series to search for")?;
            actions.invoke_pick_manga(header.key.clone());
            settle();
            for letter in "frie".chars() {
                window.window().dispatch_event(WindowEvent::KeyPressed {
                    text: letter.into(),
                });
            }
            let mut found = engine.snapshot();
            found.search.query = "frie".into();
            found.search.busy = false;
            found.search.results = vec![
                komikdex_core::engine::MangaRef {
                    id: "1".into(),
                    title: "Frieren: Beyond Journey's End".into(),
                },
                komikdex_core::engine::MangaRef {
                    id: "2".into(),
                    title: "Frieren Anthology".into(),
                },
                komikdex_core::engine::MangaRef {
                    id: "3".into(),
                    title: "Frieren: Prelude".into(),
                },
            ];
            found.unreviewed.insert("3".into());
            controller.apply(found, Instant::now());
        }
        "queue" => {
            if let Some(failed) = state.get_queue().iter().find(|row| row.has_pages) {
                actions.invoke_toggle_pages(failed.key);
            }
        }
        "schedule-menu" | "schedule-dialog" => {
            let header = state.get_drafts().row_data(0).ok_or("no series")?;
            actions.invoke_open_publish_menu(header.key, 400.0, 200.0);
            if name == "schedule-dialog" {
                window.invoke_close_popups();
                actions.invoke_menu_chosen(2);
            }
        }
        "schedule-one" => {
            let rows = state.get_drafts();
            let own = rows.iter().find(|row| row.own_time);
            let row = own.ok_or("no time of its own")?;
            actions.invoke_edit_time(row.key);
        }
        "sites-list" | "sites-add" => {
            actions.invoke_open_sites();
            settle();
            // Typed before the answer came.
            if name == "sites-add" {
                for letter in "bacamalam.com".chars() {
                    window.window().dispatch_event(WindowEvent::KeyPressed {
                        text: letter.into(),
                    });
                }
                controller.apply(demo::scene(name), Instant::now());
            }
        }
        "sites-menu" => actions.invoke_open_account_menu(820.0, 50.0),
        "sites-remove" => {
            actions.invoke_open_sites();
            settle();
            actions.invoke_remove_site("1".into());
        }
        "sites-search" => {
            let rows = state.get_drafts();
            let row = rows.iter().find(|row| row.site && row.key.ends_with('1'));
            actions.invoke_pick_manga(row.ok_or("no site to search")?.key);
        }
        "undo" | "undo-queue" => {
            let mut snapshot = engine.snapshot();
            let one = name == "undo-queue";
            snapshot.removed = Some(komikdex_core::engine::Removed {
                chapters: if one { 1 } else { 24 },
                name: "Frieren: Beyond Journey's End chapter 118".into(),
                site: one.then_some(1),
            });
            controller.apply(snapshot, Instant::now());
        }
        "problems" => actions.invoke_jump_to_problem(),
        "project" => window
            .global::<Projects>()
            .invoke_choose_title(demo::FRIEREN_FOLDER.into()),
        "project-menu" => {
            let projects = window.global::<Projects>();
            projects.invoke_choose_title(demo::FRIEREN_FOLDER.into());
            projects.invoke_step_clicked("144".into(), 1, 620.0, 330.0);
        }
        "project-search" => {
            window.global::<Projects>().invoke_show(1);
            window.set_project_search("himmel janji".into());
        }
        "project-promo" => window.global::<Projects>().invoke_show(2),
        "project-edit" => {
            let projects = window.global::<Projects>();
            projects.invoke_show(2);
            projects.invoke_edit_promo("3".into());
        }
        "drop" => state.set_drop_hover(true),
        "about" => window.invoke_open_about(),
        "whats-new-many" => {
            controller.fill_news(crate::whats_new::since(Some("1.2.0")));
            window.invoke_open_whats_new();
        }
        "whats-new" => {
            actions.invoke_open_account_menu(820.0, 50.0);
            actions.invoke_menu_chosen(2);
        }
        "menu" => actions.invoke_open_account_menu(820.0, 50.0),
        "signout" => {
            actions.invoke_open_account_menu(820.0, 50.0);
            actions.invoke_menu_chosen(5);
        }
        "tour" | "tour-drafts" | "tour-backup" | "tour-slim" | "tour-project" | "tour-end" => {
            window.invoke_open_tour();
            let step = match name.as_str() {
                "tour" => 0,
                "tour-drafts" => 1,
                "tour-backup" => 2,
                "tour-slim" => 3,
                "tour-project" => 4,
                _ => 5,
            };
            window.global::<Tour>().invoke_go(step);
        }
        _ => {}
    }
    settle();

    let shot = window.window().take_snapshot()?;
    image::save_buffer(
        out,
        shot.as_bytes(),
        shot.width(),
        shot.height(),
        image::ExtendedColorType::Rgba8,
    )?;
    Ok(())
}
