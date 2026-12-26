//! Shared implementation behind the graphical (src/main.rs) and the command
//! line (src/bin/audio-multiplexer-cli.rs) executables.

// Platform-independent core: builds and is tested without Windows as well.
pub mod config;
pub mod icon;
pub mod mix;
pub mod outcome;
pub mod recovery;
pub mod resample;
pub mod ring;
pub mod session;
pub mod sync;

#[cfg(windows)]
pub mod capture;
#[cfg(windows)]
pub mod com;
#[cfg(windows)]
pub mod devices;
#[cfg(windows)]
pub mod engine;
#[cfg(windows)]
pub mod gui;
#[cfg(windows)]
pub mod hotplug;
#[cfg(windows)]
pub mod instance;
#[cfg(windows)]
pub mod render;
#[cfg(windows)]
pub mod tone;
#[cfg(windows)]
pub mod tray;
