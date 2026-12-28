#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

slint::include_modules!();

mod app;
mod auto;
mod background;
#[cfg(feature = "demo")]
mod demo;
mod eta;
mod geometry;
#[cfg(any(test, feature = "demo"))]
mod headless;
mod library;
mod news;
mod project;
#[cfg(feature = "demo")]
mod shots;
mod startup;
mod sync;
mod task;
mod tour;
mod view;
mod viewer;
mod whats_new;
mod when;

use std::process::ExitCode;
use std::sync::Arc;

use komikdex_core::Error;
use komikdex_core::api::DEFAULT_API;
use komikdex_core::engine::{Config, Engine, OnChange, RealEngine};
use slint::ComponentHandle;

fn failure(error: Error) -> app::Failure {
    startup::record_error(&error);
    app::Failure {
        message: error.message(),
        needs_newer: matches!(error, Error::NewerData),
    }
}

fn config() -> Result<Config, app::Failure> {
    let api = std::env::var("KDX_API").unwrap_or_else(|_| DEFAULT_API.to_string());
    let data_dir = startup::data_dir().ok_or("Folder data aplikasi tidak ditemukan.")?;
    Config::new(&api, data_dir).map_err(failure)
}

/// THE place where the real engine is created. The error is shown to the person.
fn create_engine(on_change: OnChange) -> Result<Arc<dyn Engine>, app::Failure> {
    let engine = RealEngine::start(config()?, on_change).map_err(failure)?;
    Ok(Arc::new(engine))
}

fn main() -> ExitCode {
    startup::record_panics();
    if let Some(code) = background::from_args() {
        return code;
    }
    startup::hold_app_mutex();
    // A panic on another thread is only logged; one that reaches here ends the app.
    match std::panic::catch_unwind(run) {
        Ok(Ok(())) => return ExitCode::SUCCESS,
        Ok(Err(error)) => {
            eprintln!("{error}");
            startup::record_error(error.as_ref());
        }
        Err(_) => {}
    }
    // The demo build is for development and runs scripted, so nothing may block.
    if !cfg!(feature = "demo") {
        startup::tell_failure();
    }
    ExitCode::FAILURE
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(feature = "demo")]
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(feature = "demo")]
    if args.first().is_some_and(|a| a == "--shot") {
        return shots::run(&args[1..]);
    }

    // The software renderer needs no graphics driver and keeps the app small.
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .select()?;

    let real = || {
        let controller = app::Controller::new(create_engine)?;
        controller.follow_task(task::follow);
        Ok::<_, slint::PlatformError>(controller)
    };
    #[cfg(feature = "demo")]
    let controller = match args.as_slice() {
        [flag, scene] if flag == "--demo" => {
            app::Controller::new(|on_change| Ok(demo::live(scene, on_change)))?
        }
        _ => real()?,
    };
    #[cfg(not(feature = "demo"))]
    let controller = real()?;

    controller.attach_desktop();
    controller.window().run()?;
    // Dropping the engine waits for the running chapter to stop, so hide first.
    controller.window().hide()?;
    drop(controller);
    Ok(())
}
