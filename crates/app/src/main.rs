#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

slint::include_modules!();

mod app;
#[cfg(feature = "demo")]
mod demo;
mod eta;
mod geometry;
#[cfg(any(test, feature = "demo"))]
mod headless;
mod library;
#[cfg(feature = "demo")]
mod shots;
mod sync;
mod view;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use komikdex_core::api::DEFAULT_API;
use komikdex_core::engine::{Config, Engine, OnChange, RealEngine};
use slint::ComponentHandle;

/// THE place where the real engine is created. The error is shown to the person.
fn create_engine(on_change: OnChange) -> Result<Arc<dyn Engine>, String> {
    let api = std::env::var("KDX_API").unwrap_or_else(|_| DEFAULT_API.to_string());
    // The same folder as kdx uses, so both see the same sign-in and uploads.
    let data_dir = std::env::var_os("KDX_DATA_DIR")
        .map(PathBuf::from)
        .or_else(|| dirs::data_local_dir().map(|dir| dir.join("KomikDex")))
        .ok_or("Folder data aplikasi tidak ditemukan.")?;
    let engine = Config::new(&api, data_dir)
        .and_then(|config| RealEngine::start(config, on_change))
        .map_err(|error| error.message())?;
    Ok(Arc::new(engine))
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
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

    #[cfg(feature = "demo")]
    let controller = match args.as_slice() {
        [flag, scene] if flag == "--demo" => {
            app::Controller::new(|on_change| Ok(demo::live(scene, on_change)))?
        }
        _ => app::Controller::new(create_engine)?,
    };
    #[cfg(not(feature = "demo"))]
    let controller = app::Controller::new(create_engine)?;

    controller.attach_desktop();
    controller.window().run()?;
    // Dropping the engine waits for the running chapter to stop, so hide first.
    controller.window().hide()?;
    drop(controller);
    Ok(())
}
