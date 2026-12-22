#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

slint::include_modules!();

mod app;
#[cfg(feature = "demo")]
mod demo;
mod eta;
mod geometry;
#[cfg(any(test, feature = "demo"))]
mod headless;
#[cfg(feature = "demo")]
mod shots;
mod sync;
mod view;

use std::process::ExitCode;
use std::sync::Arc;

use komikdex_core::engine::{Engine, OnChange};
use slint::ComponentHandle;

/// THE place where the real engine is created. Until it exists the app shows
/// a screen saying it cannot be used.
fn create_engine(_on_change: OnChange) -> Option<Arc<dyn Engine>> {
    None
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
            app::Controller::new(|on_change| Some(demo::live(scene, on_change)))?
        }
        _ => app::Controller::new(create_engine)?,
    };
    #[cfg(not(feature = "demo"))]
    let controller = app::Controller::new(create_engine)?;

    controller.attach_desktop();
    controller.window().run()?;
    Ok(())
}
