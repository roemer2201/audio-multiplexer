//! Graphical frontend. Linked for the windowed subsystem, so that starting it
//! from Explorer does not open a console window.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(windows))]
compile_error!("audio-multiplexer only supports Windows (WASAPI / Core Audio APIs).");

use std::process::ExitCode;

use anyhow::Result;
use audio_multiplexer::gui;
use audio_multiplexer::instance::{GuiInstance, RunningMarker};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            // There is no console to print to.
            gui::show_error(&format!("{err:#}"));
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let _running = RunningMarker::new()?;
    match GuiInstance::acquire()? {
        Some(instance) => gui::run_gui(instance),
        // The running instance shows its window instead.
        None => Ok(()),
    }
}
