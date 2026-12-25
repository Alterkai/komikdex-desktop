//! The app without a window, as the scheduled task of Windows starts it.

use std::process::ExitCode;

use komikdex_core::background::{self, Ran};

use crate::{startup, task};

/// Does the backup that is due, if any.
pub const RUN: &str = "--cadangkan-otomatis";
/// For the uninstaller, before the program is gone.
const REMOVE_TASK: &str = "--hapus-tugas";

/// Held while a backup without a window runs. Not the mutex of the app, for
/// which the installer waits without asking it to stop. See `installer/komikdex.iss`.
#[cfg(windows)]
const RUNNING: &str = "KomikDexDesktop.Background";
/// Held by the installer and the uninstaller.
#[cfg(windows)]
const SETUP: &str = "KomikDexDesktop.Setup";

/// What the arguments ask for instead of a window.
pub fn from_args() -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    let first = args.next()?;
    if first == RUN {
        Some(run())
    } else if first == REMOVE_TASK {
        Some(remove_task())
    } else {
        None
    }
}

fn run() -> ExitCode {
    // In this order: the installer takes its own first and then looks for ours.
    #[cfg(windows)]
    startup::hold_mutex(RUNNING);
    if setup_runs() {
        return ExitCode::SUCCESS;
    }
    let Ok(config) = crate::config() else {
        return ExitCode::FAILURE;
    };
    match background::run(config, setup_runs) {
        // Left over, such as after the settings were restored from elsewhere.
        Ok(Ran::Off) => remove_task(),
        // The window shows it too, from what the core keeps.
        Ok(Ran::Failed(error)) => failed(&error),
        Ok(_) => ExitCode::SUCCESS,
        Err(error) => failed(&error),
    }
}

fn failed(error: &dyn std::error::Error) -> ExitCode {
    startup::record_error(error);
    ExitCode::FAILURE
}

fn remove_task() -> ExitCode {
    match task::remove() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => failed(&error),
    }
}

fn setup_runs() -> bool {
    #[cfg(windows)]
    return startup::mutex_exists(SETUP);
    #[cfg(not(windows))]
    false
}
