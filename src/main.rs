//! Graphical frontend. Linked for the windowed subsystem, so that starting it
//! from Explorer does not open a console window.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(windows))]
compile_error!("audio-multiplexer only supports Windows (WASAPI / Core Audio APIs).");

use std::process::ExitCode;

use audio_multiplexer::gui;

fn main() -> ExitCode {
    match gui::run_gui() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            // There is no console to print to.
            gui::show_error(&format!("{err:#}"));
            ExitCode::FAILURE
        }
    }
}
