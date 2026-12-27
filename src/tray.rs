//! Icon and menu in the notification area.
//!
//! The callbacks run on the GUI thread inside the window procedure. They only
//! queue a command and wake the event loop, which also works while the window
//! is hidden. The tray-icon crate adds the icon again after an Explorer
//! restart and when Explorer starts later than this application.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

use anyhow::{Context, Result};
use eframe::egui;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::icon;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCommand {
    ShowWindow,
    ToggleEngine,
    Quit,
}

pub struct Tray {
    icon: TrayIcon,
    toggle: MenuItem,
    commands: Receiver<TrayCommand>,
    /// Last state sent to the shell, to avoid redundant calls.
    shown: Option<(bool, String)>,
}

impl Tray {
    /// Must be called on the thread that runs the event loop.
    pub fn new(ctx: &egui::Context) -> Result<Self> {
        let show = MenuItem::new("Show window", true, None);
        let toggle = MenuItem::new("Start", true, None);
        let quit = MenuItem::new("Quit", true, None);
        let menu = Menu::new();
        menu.append_items(&[&show, &toggle, &PredefinedMenuItem::separator(), &quit])
            .context("building the tray menu")?;

        let (tx, commands) = channel();
        let menu_ids = [
            (show.id().clone(), TrayCommand::ShowWindow),
            (toggle.id().clone(), TrayCommand::ToggleEngine),
            (quit.id().clone(), TrayCommand::Quit),
        ];
        let menu_tx = tx.clone();
        let menu_ctx = ctx.clone();
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            if let Some((_, command)) = menu_ids.iter().find(|(id, _)| *id == event.id) {
                let _ = menu_tx.send(*command);
                menu_ctx.request_repaint();
            }
        })));
        let click_ctx = ctx.clone();
        TrayIconEvent::set_event_handler(Some(move |event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let _ = tx.send(TrayCommand::ShowWindow);
                click_ctx.request_repaint();
            }
        }));

        let icon = TrayIconBuilder::new()
            .with_icon(Icon::from_rgba(icon::rgba(), icon::SIZE, icon::SIZE)?)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()
            .context("creating the tray icon")?;
        Ok(Self {
            icon,
            toggle,
            commands,
            shown: None,
        })
    }

    /// Next queued command, if any.
    pub fn next_command(&self) -> Option<TrayCommand> {
        self.commands.try_recv().ok()
    }

    /// Verify shell registration before hiding the only window. On Windows,
    /// tray-icon 0.29 can return a handle even if NIM_ADD failed (for example
    /// before Explorer is ready). A tooltip update checks NIM_MODIFY.
    pub fn set_state(&mut self, requested: bool, status: &str, before_hide: bool) -> bool {
        let state = (requested, status.to_string());
        if self.shown.as_ref() != Some(&state) {
            self.toggle
                .set_text(if requested { "Stop" } else { "Start" });
            self.shown = Some(state);
        } else if !before_hide {
            return true;
        }
        self.icon
            .set_tooltip(Some(format!("Audio Multiplexer - {status}")))
            .is_ok()
    }
}
