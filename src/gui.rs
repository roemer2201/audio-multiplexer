//! egui/eframe desktop UI.
//!
//! The GUI drives the engine exclusively through the `engine` module's
//! handle/volume interface; no audio calls happen on the UI thread. Config
//! changes are saved to %APPDATA% with a short debounce.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use eframe::egui;
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
use windows::core::{HSTRING, w};

use crate::com::ComGuard;
use crate::config::{self, Config, TargetConfig};
use crate::devices::{self, DeviceInfo};
use crate::engine::{self, EngineHandle, EngineState, Target, Volume};
use crate::hotplug::HotplugWatcher;
use crate::icon;
use crate::instance::GuiInstance;
use crate::recovery::{Retry, due_outputs};
use crate::session::{DeviceChange, RunIntent};
use crate::tray::{Tray, TrayCommand};

const SAVE_DEBOUNCE: Duration = Duration::from_secs(1);
/// Interval of the device and engine checks, which also refresh the status.
const POLL_INTERVAL: Duration = Duration::from_millis(250);

pub fn run_gui(instance: GuiInstance) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_icon(egui::IconData {
                rgba: icon::rgba(),
                width: icon::SIZE,
                height: icon::SIZE,
            })
            .with_inner_size([560.0, 560.0])
            .with_min_inner_size([420.0, 320.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Audio Multiplexer",
        options,
        Box::new(move |cc| Ok(Box::new(App::new(instance, &cc.egui_ctx)) as Box<dyn eframe::App>)),
    )
    .map_err(|e| anyhow!("GUI failed: {e}"))
}

/// Reports a fatal startup error; the windowed executable has no stderr.
pub fn show_error(message: &str) {
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(message),
            w!("Audio Multiplexer"),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// Restores the window and brings it to the front.
fn show_window(ctx: &egui::Context) {
    for command in [
        egui::ViewportCommand::Visible(true),
        egui::ViewportCommand::Minimized(false),
        egui::ViewportCommand::Focus,
    ] {
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, command);
    }
}

/// Removes the window from the desktop and the taskbar. It stays minimized
/// while it is hidden, because eframe does not paint minimized windows.
fn hide_window(ctx: &egui::Context) {
    for command in [
        egui::ViewportCommand::Minimized(true),
        egui::ViewportCommand::Visible(false),
    ] {
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, command);
    }
}

/// Suffix for an error message while a restart is scheduled.
fn next_attempt(retry: &Retry) -> String {
    retry
        .remaining(Instant::now())
        .map(|wait| format!(" (next attempt in {} s)", wait.as_millis().div_ceil(1000)))
        .unwrap_or_default()
}

struct RunningEngine {
    handle: EngineHandle,
    source_id: String,
    /// Index-aligned with `handle.stats()`.
    target_ids: Vec<String>,
    volumes: Vec<Arc<Volume>>,
}

impl RunningEngine {
    fn volume_for(&self, device_id: &str) -> Option<&Arc<Volume>> {
        self.target_ids
            .iter()
            .position(|id| id == device_id)
            .map(|index| &self.volumes[index])
    }

    fn stats_for(&self, device_id: &str) -> Option<&Arc<engine::DeviceStats>> {
        self.target_ids
            .iter()
            .position(|id| id == device_id)
            .map(|index| &self.handle.stats()[index])
    }

    /// Updates the lookup tables after output workers were added or removed.
    fn sync_targets(&mut self, targets: &[Target]) {
        // An active output can be missing in `targets` while its device is
        // gone, so keep the volumes known so far.
        let mut known: HashMap<String, Arc<Volume>> = self
            .target_ids
            .drain(..)
            .zip(self.volumes.drain(..))
            .collect();
        known.extend(
            targets
                .iter()
                .map(|t| (t.id.clone(), Arc::clone(&t.volume))),
        );
        self.target_ids = self.handle.target_ids();
        self.volumes = self
            .target_ids
            .iter()
            .map(|id| Arc::clone(&known[id]))
            .collect();
    }
}

struct App {
    /// Released after `drop` has stopped the engine.
    _instance: GuiInstance,
    /// Keeps COM alive on the UI thread for enumeration and the watcher.
    _com: Option<ComGuard>,
    devices: Vec<DeviceInfo>,
    config: Config,
    dirty_since: Option<Instant>,
    engine: Option<RunningEngine>,
    run_intent: RunIntent,
    /// Restart schedule while the engine should run but does not.
    source_retry: Retry,
    /// Restart schedules of configured outputs, including missing workers.
    target_retries: HashMap<String, Retry>,
    retired_engines: Vec<EngineHandle>,
    watcher: Option<HotplugWatcher>,
    /// None if the icon could not be created; the window is never hidden then.
    tray: Option<Tray>,
    /// Hide the window in the first pass. eframe shows it unconditionally
    /// after the first frame, so it cannot be created hidden.
    hide_at_start: bool,
    show_requested: Arc<AtomicBool>,
    was_minimized: bool,
    /// Keep a failed enumeration pending, but never retry at frame rate.
    enumeration_retry: Retry,
    device_change_pending: bool,
    last_error: Option<String>,
    /// Why the engine is currently not running although it should.
    engine_notice: Option<String>,
}

impl App {
    fn new(mut instance: GuiInstance, ctx: &egui::Context) -> Self {
        let show_requested = Arc::new(AtomicBool::new(false));
        let show = Arc::clone(&show_requested);
        let wake = ctx.clone();
        instance.on_show_request(move || {
            show.store(true, Ordering::Relaxed);
            wake.request_repaint();
        });
        let mut last_error = None;
        let com = match ComGuard::new() {
            Ok(guard) => Some(guard),
            Err(err) => {
                last_error = Some(format!("COM initialization failed: {err}"));
                None
            }
        };
        let config = config::load().unwrap_or_else(|err| {
            last_error = Some(format!(
                "config not loaded; the next change keeps it as {}: {err:#}",
                config::INVALID_NAME
            ));
            Config::default()
        });
        let watcher = match HotplugWatcher::new() {
            Ok(watcher) => Some(watcher),
            Err(err) => {
                last_error = Some(format!("device notifications unavailable: {err}"));
                None
            }
        };
        let tray = match Tray::new(ctx) {
            Ok(tray) => Some(tray),
            Err(err) => {
                last_error = Some(format!("tray icon unavailable: {err:#}"));
                None
            }
        };
        let hide_at_start = config.start_in_tray && tray.is_some();
        let mut app = Self {
            _instance: instance,
            _com: com,
            devices: Vec::new(),
            config,
            dirty_since: None,
            engine: None,
            run_intent: RunIntent::default(),
            source_retry: Retry::default(),
            target_retries: HashMap::new(),
            retired_engines: Vec::new(),
            watcher,
            tray,
            hide_at_start,
            show_requested,
            was_minimized: false,
            enumeration_retry: Retry::default(),
            device_change_pending: false,
            last_error,
            engine_notice: None,
        };
        app.device_change_pending = !app.refresh_devices();
        app
    }

    /// Returns false if enumeration failed and the device list is stale.
    fn refresh_devices(&mut self) -> bool {
        match devices::list_render_devices() {
            Ok(devices) => {
                self.devices = devices;
                true
            }
            Err(err) => {
                self.last_error = Some(format!("device enumeration failed: {err}"));
                false
            }
        }
    }

    fn mark_dirty(&mut self) {
        self.dirty_since = Some(Instant::now());
    }

    fn save_if_due(&mut self, force: bool) {
        let due = match self.dirty_since {
            Some(since) => force || since.elapsed() >= SAVE_DEBOUNCE,
            None => false,
        };
        if !due {
            return;
        }
        match config::save(&self.config) {
            Ok(()) => self.dirty_since = None,
            Err(err) => {
                self.last_error = Some(format!("saving config failed: {err:#}"));
                // Avoid retrying every frame.
                self.dirty_since = None;
            }
        }
    }

    /// The endpoint the engine would capture: the configured source, or the
    /// current default render device.
    fn effective_source(&self) -> Option<&DeviceInfo> {
        match &self.config.source {
            Some(id) => self.devices.iter().find(|d| &d.id == id),
            None => self.devices.iter().find(|d| d.is_default),
        }
    }

    /// Target IDs the engine should run with right now: configured targets
    /// that are currently present and not the loopback source.
    fn desired_target_ids(&self) -> Vec<String> {
        let source_id = self.effective_source().map(|d| d.id.clone());
        self.config
            .targets
            .iter()
            .filter(|t| self.devices.iter().any(|d| d.id == t.id))
            .filter(|t| Some(&t.id) != source_id.as_ref())
            .map(|t| t.id.clone())
            .collect()
    }

    fn start_engine(&mut self) {
        if self.device_change_pending {
            self.engine_notice = Some("waiting for the device list".into());
            return;
        }
        self.engine_notice = None;
        let source = match self.effective_source() {
            Some(device) => device.clone(),
            None => {
                self.engine_notice =
                    Some("waiting for the source device (not connected)".to_string());
                return;
            }
        };
        let desired = self.desired_target_ids();
        if desired.is_empty() {
            self.engine_notice = Some("waiting for configured target devices".to_string());
            return;
        }
        let targets = self.configured_targets();
        match engine::start(
            engine::Source::Loopback {
                device_id: source.id.clone(),
                sample_rate: source.mix_format.sample_rate,
            },
            &targets,
        ) {
            Ok(handle) => {
                self.last_error = None;
                self.engine = Some(RunningEngine {
                    handle,
                    source_id: source.id,
                    target_ids: targets.iter().map(|t| t.id.clone()).collect(),
                    volumes: targets.iter().map(|t| Arc::clone(&t.volume)).collect(),
                });
            }
            Err(err) => self.last_error = Some(format!("engine start failed: {err:#}")),
        }
    }

    fn configured_targets(&self) -> Vec<Target> {
        let mut targets = Vec::new();
        for id in self.desired_target_ids() {
            let name = self
                .devices
                .iter()
                .find(|d| d.id == id)
                .map(|d| d.name.clone())
                .unwrap_or_default();
            let percent = self.config.target(&id).map(|t| t.volume).unwrap_or(100);
            let volume = self
                .engine
                .as_ref()
                .and_then(|running| running.volume_for(&id))
                .cloned()
                .unwrap_or_else(|| Volume::new(percent));
            targets.push(Target { id, name, volume });
        }
        targets
    }

    fn stop_engine(&mut self) {
        if let Some(running) = self.engine.take() {
            running.handle.request_stop();
            self.retired_engines.push(running.handle);
        }
    }

    fn request_start(&mut self) {
        self.run_intent.start();
        self.source_retry = Retry::default();
        self.start_engine();
    }

    fn request_stop(&mut self) {
        self.run_intent.stop();
        self.target_retries.clear();
        self.engine_notice = None;
        self.stop_engine();
    }

    fn restart_engine_if_running(&mut self) {
        if self.run_intent.requested() {
            self.stop_engine();
            self.start_engine();
        }
    }

    fn reconcile_targets(&mut self) {
        if !self.run_intent.requested() {
            return;
        }
        let targets = self.configured_targets();
        let Some(running) = &mut self.engine else {
            if !targets.is_empty() {
                self.start_engine();
            }
            return;
        };
        if let Err(err) = running.handle.reconcile_targets(&targets) {
            self.last_error = Some(format!("target change failed: {err:#}"));
        }
        running.sync_targets(&targets);
        self.engine_notice = if running.target_ids.is_empty() {
            Some("waiting for configured target devices".to_string())
        } else {
            None
        };
    }

    /// No running audio worker is joined from a GUI event. Retired handles
    /// are collected after completion; closing the app waits for shutdown.
    fn reap_stopped_engines(&mut self) {
        if let Some(running) = &mut self.engine {
            running.handle.reap_finished();
        }
        let mut index = 0;
        while index < self.retired_engines.len() {
            if self.retired_engines[index].is_finished() {
                // The outcome was reported when the engine failed. A late
                // report could contradict an engine that recovered already.
                let _ = self.retired_engines.swap_remove(index).stop();
            } else {
                index += 1;
            }
        }
    }

    /// Called after device arrivals/removals: re-enumerate and adapt a
    /// running engine (rejoin replugged targets, drop removed ones, follow a
    /// changed default device when it is the implicit source).
    fn reconcile_after_device_change(&mut self) {
        // Reconciling against a stale list would miss the change entirely.
        self.device_change_pending = !self.refresh_devices();
        if self.device_change_pending {
            return;
        }
        match self.run_intent.device_change(
            self.engine.as_ref().map(|r| r.source_id.as_str()),
            self.effective_source().map(|d| d.id.as_str()),
            self.desired_target_ids().len(),
        ) {
            DeviceChange::Wait => {}
            DeviceChange::Start => self.start_engine(),
            DeviceChange::Restart => self.restart_engine_if_running(),
            DeviceChange::ReconcileTargets => self.reconcile_targets(),
        }
    }

    /// Detects an engine that stopped on its own (source failure/removal).
    /// The run intent stays, so `retry_failed` starts it again.
    fn poll_engine_health(&mut self) {
        let Some(running) = &self.engine else {
            return;
        };
        if running.handle.is_running() {
            return;
        }
        let error = running
            .handle
            .failure()
            .unwrap_or_else(|| "the source stopped".into());
        self.stop_engine();
        self.engine_notice = Some(format!("source failed: {error}"));
    }

    /// Restarts a dead engine and failed outputs with growing delays until
    /// they work again or the user presses Stop. Device notifications trigger
    /// an immediate attempt through `reconcile_after_device_change`.
    fn retry_failed(&mut self, now: Instant) {
        let down = self.run_intent.requested() && self.engine.is_none();
        if self.device_change_pending {
            // The pending enumeration owns the next attempt. Do not start
            // against a stale default endpoint or sample rate.
            return;
        }
        if self.source_retry.poll(down, now) && self.refresh_devices() {
            self.start_engine();
        }

        let Some(running) = &self.engine else {
            self.target_retries.clear();
            return;
        };
        let due = due_outputs(
            &mut self.target_retries,
            &self.config,
            &running.source_id,
            |id| {
                running
                    .stats_for(id)
                    .is_some_and(|s| s.state() != EngineState::Failed)
            },
            now,
        );
        if due.is_empty() {
            return;
        }
        if due.iter().any(|id| {
            running.stats_for(id).is_none() || !self.devices.iter().any(|device| &device.id == id)
        }) {
            // A replug notification can arrive before activation succeeds.
            // Re-discover absent outputs even if no more events arrive.
            let capturing = running.source_id.clone();
            if !self.refresh_devices() {
                return;
            }
            if self.effective_source().map(|d| &d.id) != Some(&capturing) {
                self.restart_engine_if_running();
                return;
            }
        }
        self.restart_targets(&due);
    }

    fn restart_targets(&mut self, ids: &[String]) {
        let targets = self.configured_targets();
        let Some(running) = &mut self.engine else {
            return;
        };
        for target in targets.iter().filter(|t| ids.contains(&t.id)) {
            if let Err(err) = running.handle.restart_target(target) {
                self.last_error = Some(format!("target restart failed: {err:#}"));
            }
        }
        running.sync_targets(&targets);
        if !running.target_ids.is_empty() {
            self.engine_notice = None;
        }
    }

    /// Short state for the header.
    fn status(&self) -> &'static str {
        if !self.run_intent.requested() {
            return "stopped";
        }
        match &self.engine {
            Some(running) if running.target_ids.is_empty() => "waiting for targets",
            Some(running)
                if running
                    .handle
                    .stats()
                    .iter()
                    .all(|s| s.state() == EngineState::Failed) =>
            {
                "reconnecting"
            }
            Some(_) => "running",
            None if self.effective_source().is_none() => "waiting for source",
            None if self.desired_target_ids().is_empty() => "waiting for targets",
            None => "reconnecting",
        }
    }

    fn set_target_enabled(&mut self, device: &DeviceInfo, enabled: bool) {
        if enabled {
            if self.config.target(&device.id).is_none() {
                self.config.targets.push(TargetConfig {
                    id: device.id.clone(),
                    name: device.name.clone(),
                    volume: 100,
                    delay_ms: 0,
                });
            }
        } else {
            self.config.targets.retain(|t| t.id != device.id);
        }
        self.mark_dirty();
        self.reconcile_targets();
    }

    fn set_target_volume(&mut self, device_id: &str, percent: u8) {
        if let Some(target) = self.config.target_mut(device_id) {
            target.volume = percent;
            self.mark_dirty();
        }
        if let Some(running) = &self.engine
            && let Some(volume) = running.volume_for(device_id)
        {
            volume.set_percent(percent);
        }
    }

    /// Runs the commands of the tray menu and hides a minimized window.
    fn update_tray(&mut self, ctx: &egui::Context) {
        let mut show = self.show_requested.swap(false, Ordering::Relaxed);
        while let Some(command) = self.tray.as_ref().and_then(Tray::next_command) {
            match command {
                TrayCommand::ShowWindow => show = true,
                TrayCommand::ToggleEngine if self.run_intent.requested() => self.request_stop(),
                TrayCommand::ToggleEngine => self.request_start(),
                TrayCommand::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            }
        }
        // A second launch or tray click wins even on the first frame or
        // when a minimize event arrives in the same pass.
        if show {
            show_window(ctx);
        }
        let requested = self.run_intent.requested();
        let status = self.status();
        let Some(tray) = &mut self.tray else {
            return;
        };
        // React only to the transition: a window that is about to be shown
        // still counts as minimized in this pass.
        let minimized = ctx.input(|i| i.viewport().minimized) == Some(true);
        let just_minimized = minimized && !self.was_minimized;
        self.was_minimized = minimized;
        let hide = (std::mem::take(&mut self.hide_at_start)
            || (just_minimized && self.config.minimize_to_tray))
            && !show;
        let registered = tray.set_state(requested, status, hide);
        if hide && registered {
            hide_window(ctx);
        } else if hide {
            self.last_error = Some("Tray icon unavailable; keeping the window accessible.".into());
        }
    }

    fn settings_section(&mut self, ui: &mut egui::Ui) {
        ui.add_enabled_ui(self.tray.is_some(), |ui| {
            ui.horizontal(|ui| {
                let minimize = ui.checkbox(&mut self.config.minimize_to_tray, "Minimize to tray");
                let start = ui.checkbox(&mut self.config.start_in_tray, "Start minimized in tray");
                if minimize.changed() || start.changed() {
                    self.mark_dirty();
                }
            });
        });
    }

    fn source_section(&mut self, ui: &mut egui::Ui) {
        let devices = self.devices.clone();
        let selected_label = match &self.config.source {
            None => "Default render device".to_string(),
            Some(id) => devices
                .iter()
                .find(|d| &d.id == id)
                .map(|d| d.name.clone())
                .unwrap_or_else(|| format!("{id} (not connected)")),
        };
        let mut new_source: Option<Option<String>> = None;
        egui::ComboBox::from_label("Source (loopback capture)")
            .selected_text(selected_label)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(self.config.source.is_none(), "Default render device")
                    .clicked()
                {
                    new_source = Some(None);
                }
                for device in &devices {
                    let checked = self.config.source.as_deref() == Some(device.id.as_str());
                    let label = if device.is_default {
                        format!("{} (default)", device.name)
                    } else {
                        device.name.clone()
                    };
                    if ui.selectable_label(checked, label).clicked() {
                        new_source = Some(Some(device.id.clone()));
                    }
                }
            });
        if let Some(source) = new_source
            && source != self.config.source
        {
            self.config.source = source;
            self.mark_dirty();
            self.restart_engine_if_running();
        }
        if let Some(source) = self.effective_source() {
            ui.label(format!(
                "capturing: {} ({})",
                source.name, source.mix_format
            ));
        }
    }

    fn targets_section(&mut self, ui: &mut egui::Ui) {
        ui.heading("Target devices");
        let source_id = self.effective_source().map(|d| d.id.clone());
        let devices = self.devices.clone();
        for device in &devices {
            if Some(&device.id) == source_id.as_ref() {
                continue;
            }
            ui.push_id(&device.id, |ui| {
                self.target_row(ui, device);
            });
        }
        // Configured but currently unplugged targets stay listed (the config
        // entry is kept, see config.rs) so the user can still remove them.
        let missing: Vec<TargetConfig> = self
            .config
            .targets
            .iter()
            .filter(|t| !devices.iter().any(|d| d.id == t.id))
            .cloned()
            .collect();
        for target in missing {
            ui.push_id(&target.id, |ui| {
                ui.horizontal(|ui| {
                    let mut enabled = true;
                    let name = if target.name.is_empty() {
                        target.id.clone()
                    } else {
                        target.name.clone()
                    };
                    if ui
                        .checkbox(&mut enabled, format!("{name} (not connected)"))
                        .changed()
                        && !enabled
                    {
                        self.config.targets.retain(|t| t.id != target.id);
                        self.mark_dirty();
                        self.reconcile_targets();
                    }
                });
            });
        }
    }

    fn target_row(&mut self, ui: &mut egui::Ui, device: &DeviceInfo) {
        ui.horizontal(|ui| {
            let mut enabled = self.config.target(&device.id).is_some();
            if ui.checkbox(&mut enabled, &device.name).changed() {
                self.set_target_enabled(device, enabled);
            }
            if enabled {
                let mut percent = self
                    .config
                    .target(&device.id)
                    .map(|t| t.volume)
                    .unwrap_or(100);
                if ui
                    .add(egui::Slider::new(&mut percent, 0..=100).suffix("%"))
                    .changed()
                {
                    self.set_target_volume(&device.id, percent);
                }
            }
        });
        if let Some(running) = &self.engine
            && let Some(stats) = running.stats_for(&device.id)
        {
            ui.label(format!(
                "        {} | fill {} ms | drift {:+} ppm | underruns {} | overruns {}",
                stats.state().as_str(),
                stats.fill_ms(),
                stats.drift_ppm(),
                stats.underruns(),
                stats.overruns()
            ));
            if let Some(error) = stats.failure() {
                let next = self
                    .target_retries
                    .get(&device.id)
                    .map(next_attempt)
                    .unwrap_or_default();
                ui.colored_label(egui::Color32::RED, format!("{error}{next}"));
            }
        }
    }
}

impl eframe::App for App {
    /// Everything that must keep working without a visible window. eframe
    /// calls `ui` only while the window is shown, but `logic` always; the
    /// repaint request belongs here for the same reason.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.reap_stopped_engines();
        // Before the device changes: never reconcile targets of a dead engine.
        self.poll_engine_health();
        let notified = self.watcher.as_ref().is_some_and(|w| w.take_changes());
        let now = Instant::now();
        if notified || self.enumeration_retry.poll(self.device_change_pending, now) {
            self.reconcile_after_device_change();
        }
        self.retry_failed(now);
        self.update_tray(ctx);
        self.save_if_due(false);
        ctx.request_repaint_after(POLL_INTERVAL);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("Audio Multiplexer");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.run_intent.requested() {
                        if ui.button("Stop").clicked() {
                            self.request_stop();
                        }
                        let status = self.status();
                        let color = if status == "running" {
                            egui::Color32::from_rgb(64, 160, 64)
                        } else {
                            egui::Color32::from_rgb(200, 150, 60)
                        };
                        ui.colored_label(color, status);
                    } else {
                        if ui.button("Start").clicked() {
                            self.request_start();
                        }
                        ui.label("stopped");
                    }
                    if self.watcher.is_none() && ui.button("Refresh devices").clicked() {
                        self.reconcile_after_device_change();
                    }
                });
            });
            ui.separator();

            if let Some(error) = self.last_error.clone() {
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(egui::Color32::from_rgb(200, 80, 80), &error);
                    if ui.small_button("x").clicked() {
                        self.last_error = None;
                    }
                });
            }
            if let Some(mut notice) = self.engine_notice.clone() {
                notice += &next_attempt(&self.source_retry);
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(egui::Color32::from_rgb(200, 150, 60), &notice);
                    if ui.small_button("x").clicked() {
                        self.engine_notice = None;
                    }
                });
            }
            if self.devices.is_empty() {
                ui.label("No active render devices found. Install/enable a device and try again.");
            }

            self.source_section(ui);
            self.settings_section(ui);
            ui.separator();
            egui::ScrollArea::vertical().show(ui, |ui| {
                self.targets_section(ui);
            });
        });
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.request_stop();
        for handle in self.retired_engines.drain(..) {
            // Closing the app has no remaining UI to display an outcome.
            let _ = handle.stop();
        }
        // Callback unregistration must precede release of the COM guard.
        self.watcher.take();
        self.save_if_due(true);
    }
}
