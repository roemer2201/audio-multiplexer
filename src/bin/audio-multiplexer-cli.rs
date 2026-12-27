//! Command line frontend: diagnostics and scripted playback. The graphical
//! interface lives in its own executable (src/main.rs), because a Windows
//! program is linked either for the console or for the windowed subsystem.

#[cfg(not(windows))]
compile_error!("audio-multiplexer only supports Windows (WASAPI / Core Audio APIs).");

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use audio_multiplexer::devices::{self, DeviceInfo};
use audio_multiplexer::instance::RunningMarker;
use audio_multiplexer::{capture, com, config, engine};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "audio-multiplexer-cli",
    version,
    about = "Plays Windows system audio on multiple output devices simultaneously and in sync"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List all active audio render endpoints
    List,
    /// Record the loopback stream of a render endpoint into a WAV file
    Record {
        /// Source endpoint (index from `list`, endpoint ID, or name);
        /// defaults to the default render device
        #[arg(long)]
        source: Option<String>,
        /// Recording duration in wall-clock seconds
        #[arg(long, default_value_t = 10)]
        seconds: u64,
        /// Output WAV file path
        #[arg(long, default_value = "capture.wav")]
        out: PathBuf,
    },
    /// Capture a source endpoint via loopback and play it on target devices
    Play {
        /// Source endpoint (index from `list`, endpoint ID, or name);
        /// defaults to the default render device
        #[arg(long)]
        source: Option<String>,
        /// Target endpoint (repeatable); without any --target the saved
        /// configuration from the last run is restored
        #[arg(long = "target")]
        targets: Vec<String>,
        /// Initial volume for a target device (repeatable, default 100)
        #[arg(long = "volume", value_name = "DEV=PERCENT")]
        volumes: Vec<String>,
        /// Stop automatically after this many seconds
        #[arg(long)]
        seconds: Option<u64>,
    },
    /// Play a periodic click pattern on target devices for sync measurement
    TestTone {
        /// Target endpoint (repeatable)
        #[arg(long = "target", required = true)]
        targets: Vec<String>,
        /// Initial volume for a target device (repeatable, default 100)
        #[arg(long = "volume", value_name = "DEV=PERCENT")]
        volumes: Vec<String>,
        /// Stop automatically after this many seconds
        #[arg(long)]
        seconds: Option<u64>,
    },
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    let _running = RunningMarker::new()?;
    match cli.command {
        Command::List => cmd_list(),
        Command::Record {
            source,
            seconds,
            out,
        } => {
            let devices = enumerate()?;
            let source = resolve_source(source.as_deref(), &devices)?;
            println!("Source: {}", source.name);
            capture::record_to_wav(&source.id, seconds, &out)
        }
        Command::Play {
            source,
            targets,
            volumes,
            seconds,
        } => cmd_play(source, targets, volumes, seconds),
        Command::TestTone {
            targets,
            volumes,
            seconds,
        } => {
            let devices = enumerate()?;
            let targets = resolve_targets(&targets, &devices)?;
            apply_volume_args(&volumes, &targets, &devices)?;
            print_targets(&targets);
            engine::run(engine::Source::Tone, targets, seconds)
        }
    }
}

fn cmd_play(
    source_arg: Option<String>,
    target_args: Vec<String>,
    volume_args: Vec<String>,
    seconds: Option<u64>,
) -> Result<()> {
    let devices = enumerate()?;
    let saved = if target_args.is_empty() {
        config::load()?
    } else {
        config::Config::default()
    };
    let (source, targets) = prepare_play_session(
        source_arg.as_deref(),
        &target_args,
        &volume_args,
        &devices,
        &saved,
    )?;
    if !target_args.is_empty() {
        persist_session(source_arg.is_some().then(|| source.id.clone()), &targets);
    }
    println!("Source: {} ({})", source.name, source.mix_format);
    print_targets(&targets);
    engine::run(
        engine::Source::Loopback {
            device_id: source.id.clone(),
            sample_rate: source.mix_format.sample_rate,
        },
        targets,
        seconds,
    )
}

/// Both explicit and restored sessions use the same validation/override
/// path. An override on a restored session is temporary; explicit targets
/// retain the existing policy of saving the selected session.
fn prepare_play_session(
    source_arg: Option<&str>,
    target_args: &[String],
    volume_args: &[String],
    devices: &[DeviceInfo],
    saved: &config::Config,
) -> Result<(DeviceInfo, Vec<engine::Target>)> {
    let (source, targets) = if target_args.is_empty() {
        restore_session(source_arg, devices, saved)?
    } else {
        let source = resolve_source(source_arg, devices)?.clone();
        let targets = resolve_targets(target_args, devices)?;
        for target in &targets {
            if target.id == source.id {
                bail!(
                    "target '{}' is the loopback source; playing onto the captured \
                     endpoint would create a feedback loop",
                    target.name
                );
            }
        }
        (source, targets)
    };
    apply_volume_args(volume_args, &targets, devices)?;
    Ok((source, targets))
}

/// `play` without --target: rebuild source and targets from the saved
/// configuration. Stale (unplugged) targets are skipped with a warning but
/// stay in the config file.
fn restore_session(
    source_arg: Option<&str>,
    devices: &[DeviceInfo],
    saved: &config::Config,
) -> Result<(DeviceInfo, Vec<engine::Target>)> {
    if saved.targets.is_empty() {
        bail!(
            "no --target given and no saved configuration found ({}); \
             specify at least one --target",
            config::config_path()?.display()
        );
    }
    let source_selector = source_arg.or(saved.source.as_deref());
    let source = resolve_source(source_selector, devices)?.clone();
    let mut targets = Vec::new();
    for entry in &saved.targets {
        let display_name = if entry.name.is_empty() {
            &entry.id
        } else {
            &entry.name
        };
        match devices.iter().find(|d| d.id == entry.id) {
            Some(device) if device.id == source.id => {
                eprintln!("warning: skipping saved target '{display_name}' (loopback source)");
            }
            Some(device) => targets.push(engine::Target {
                id: device.id.clone(),
                name: device.name.clone(),
                volume: engine::Volume::new(entry.volume),
            }),
            None => {
                eprintln!("warning: saved target '{display_name}' is not connected; skipping");
            }
        }
    }
    if targets.is_empty() {
        bail!("none of the saved targets are currently available");
    }
    Ok((source, targets))
}

/// Saves the session (phase 7: restart restores devices and volumes). An
/// explicitly given source is stored; otherwise the source stays None so a
/// restore keeps following the default render device. Settings that only the
/// GUI uses and reserved fields (delay_ms) of existing entries are preserved.
fn persist_session(source: Option<String>, targets: &[engine::Target]) {
    let previous = match config::load() {
        Ok(config) => config,
        Err(err) => {
            eprintln!("warning: leaving unreadable configuration untouched: {err:#}");
            return;
        }
    };
    let new_config = config::Config {
        source,
        targets: targets
            .iter()
            .map(|t| config::TargetConfig {
                id: t.id.clone(),
                name: t.name.clone(),
                volume: t.volume.percent(),
                delay_ms: previous.target(&t.id).map(|p| p.delay_ms).unwrap_or(0),
            })
            .collect(),
        ..previous
    };
    if new_config != previous
        && let Err(err) = config::save(&new_config)
    {
        eprintln!("warning: could not save the configuration: {err:#}");
    }
}

fn enumerate() -> Result<Vec<DeviceInfo>> {
    let _com = com::ComGuard::new()?;
    Ok(devices::list_render_devices()?)
}

fn cmd_list() -> Result<()> {
    let devices = enumerate()?;
    if devices.is_empty() {
        println!("No active render devices found.");
        return Ok(());
    }
    println!("Active render devices:");
    println!();
    for (index, device) in devices.iter().enumerate() {
        let default_marker = if device.is_default { " (default)" } else { "" };
        println!("[{index}] {}{default_marker}", device.name);
        println!("    id:         {}", device.id);
        println!("    mix format: {}", device.mix_format);
        println!();
    }
    Ok(())
}

/// Resolves a device selector: an index from `list`, an endpoint ID, or an
/// exact friendly name. Without a selector the default endpoint is used.
fn resolve_device<'a>(selector: &str, devices: &'a [DeviceInfo]) -> Result<&'a DeviceInfo> {
    if let Ok(index) = selector.parse::<usize>() {
        return devices.get(index).with_context(|| {
            format!(
                "device index {index} is out of range (0..{})",
                devices.len().saturating_sub(1)
            )
        });
    }
    if let Some(device) = devices.iter().find(|d| d.id == selector) {
        return Ok(device);
    }
    let mut matches = devices.iter().filter(|d| d.name == selector);
    let device = matches
        .next()
        .with_context(|| format!("no active render device matches '{selector}'"))?;
    if matches.next().is_some() {
        bail!("multiple devices named '{selector}'; use an endpoint ID or index from list");
    }
    Ok(device)
}

fn resolve_source<'a>(selector: Option<&str>, devices: &'a [DeviceInfo]) -> Result<&'a DeviceInfo> {
    match selector {
        Some(selector) => resolve_device(selector, devices),
        None => devices
            .iter()
            .find(|d| d.is_default)
            .context("no default render device found; specify --source"),
    }
}

fn resolve_targets(selectors: &[String], devices: &[DeviceInfo]) -> Result<Vec<engine::Target>> {
    let mut targets = Vec::with_capacity(selectors.len());
    for selector in selectors {
        let device = resolve_device(selector, devices)?;
        if targets.iter().any(|t: &engine::Target| t.id == device.id) {
            bail!("target '{}' was specified more than once", device.name);
        }
        targets.push(engine::Target {
            id: device.id.clone(),
            name: device.name.clone(),
            volume: engine::Volume::new(100),
        });
    }
    Ok(targets)
}

/// Applies `--volume <DEV>=<PERCENT>` arguments; the device part accepts the
/// same selectors as `--target` and must name one of the chosen targets.
fn apply_volume_args(
    volume_args: &[String],
    targets: &[engine::Target],
    devices: &[DeviceInfo],
) -> Result<()> {
    for arg in volume_args {
        let (selector, percent) = arg
            .rsplit_once('=')
            .with_context(|| format!("--volume '{arg}' must have the form <device>=<percent>"))?;
        let percent: u8 = percent
            .parse()
            .ok()
            .filter(|p| *p <= 100)
            .with_context(|| format!("--volume '{arg}': percent must be between 0 and 100"))?;
        let device = resolve_device(selector, devices)?;
        let target = targets
            .iter()
            .find(|t| t.id == device.id)
            .with_context(|| format!("--volume device '{}' is not a target", device.name))?;
        target.volume.set_percent(percent);
    }
    Ok(())
}

fn print_targets(targets: &[engine::Target]) {
    println!("Targets:");
    for target in targets {
        println!("  - {} (volume {}%)", target.name, target.volume.percent());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixtures() -> (Vec<DeviceInfo>, config::Config) {
        let devices = ["source", "target"]
            .into_iter()
            .map(|id| DeviceInfo {
                id: id.into(),
                name: id.into(),
                is_default: id == "source",
                mix_format: devices::MixFormat {
                    sample_rate: 48000,
                    channels: 2,
                    channel_mask: 3,
                    bits_per_sample: 32,
                    sample_type: devices::SampleType::Float,
                },
            })
            .collect();
        let saved = config::Config {
            source: Some("source".into()),
            targets: vec![config::TargetConfig {
                id: "target".into(),
                name: "target".into(),
                volume: 80,
                delay_ms: 0,
            }],
            ..Default::default()
        };
        (devices, saved)
    }

    #[test]
    fn selectors_prefer_ids_and_reject_ambiguous_names() {
        let (mut devices, _) = fixtures();
        devices[0].name = "target".into();
        assert_eq!(resolve_device("target", &devices).unwrap().id, "target");
        for device in &mut devices {
            device.name = "USB".into();
        }
        assert!(resolve_device("USB", &devices).is_err());
        assert_eq!(resolve_device("1", &devices).unwrap().id, "target");
    }

    #[test]
    fn restored_session_applies_volume_override_without_changing_saved_config() {
        let (devices, saved) = fixtures();
        let (_, targets) =
            prepare_play_session(None, &[], &["target=20".into()], &devices, &saved).unwrap();
        assert_eq!(targets[0].volume.percent(), 20);
        assert_eq!(saved.targets[0].volume, 80);
    }

    #[test]
    fn restored_session_rejects_invalid_and_non_target_volume_overrides() {
        let (devices, saved) = fixtures();
        for arg in ["target=101", "target=wrong", "source=20", "target"] {
            assert!(
                prepare_play_session(None, &[], &[arg.into()], &devices, &saved).is_err(),
                "{arg}"
            );
        }
    }

    #[test]
    fn explicit_and_restored_sessions_apply_the_same_override() {
        let (devices, saved) = fixtures();
        for selections in [vec![], vec!["target".into()]] {
            let (_, targets) =
                prepare_play_session(None, &selections, &["target=30".into()], &devices, &saved)
                    .unwrap();
            assert_eq!(targets[0].volume.percent(), 30);
        }
    }
}
