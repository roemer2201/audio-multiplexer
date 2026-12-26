# audio-multiplexer

An open-source application for Windows 10 and 11 that plays system
audio on multiple physical output devices simultaneously and in sync
(same-room use case).

Applications play into a silent virtual audio device; audio-multiplexer
captures that endpoint via WASAPI loopback and renders the stream to N
user-selected real devices, with per-device volume and clock-drift
compensation. Playback alignment uses driver-reported device clocks and
accounts for queued output and resampler delay. Physical synchronization
still requires hardware validation; Bluetooth transport or speaker DSP
latency not reported by the driver can leave an audible offset.

## Status

Feature-complete for v1 (phases 0-10 of [PLAN.md](PLAN.md)). There is
no release yet; see [Building](#building).

The GUI (`audio-multiplexer.exe`) offers:

- source picker, target checkboxes with volume sliders, live status per
  device
- hot-plug handling and automatic recovery: replugged devices rejoin,
  and devices that fail (for example after a sample rate change) are
  opened again with growing delays of up to 30 seconds
- a tray icon to show the window, start or stop the engine, and quit;
  optionally minimize to the tray and start minimized in the tray
- settings persisted to `%APPDATA%\audio-multiplexer\config.toml`

The command line tool (`audio-multiplexer-cli.exe`) offers:

- `list` - enumerate all active render endpoints with ID, friendly
  name, default marker, and shared-mode mix format
- `record` - capture a render endpoint via WASAPI loopback into a WAV
  file (verification tool)
- `play` - capture a source endpoint and play it on one or more
  target devices simultaneously, with per-device clock-drift
  compensation (see [docs/drift.md](docs/drift.md)) and per-device
  volume (adjustable at runtime, click-free ramping)
- `test-tone` - play a periodic click pattern on multiple devices to
  measure their relative drift

Runtime validation on real hardware (drift measurement, see
docs/drift.md) is still pending before a v1.0.0 release is tagged.

Deferred to a later version: per-device delay configuration (the
config file already reserves `delay_ms`), starting with Windows, and
starting playback automatically.

## Requirements

- Windows 10 (21H2 or later) or Windows 11, x64
- A virtual audio device to use as the silent source endpoint
  (user-installed, not bundled). Tested options:
  1. [VirtualDrivers/Virtual-Audio-Driver](https://github.com/VirtualDrivers/Virtual-Audio-Driver)
     (MIT, signed release available, project labeled beta)
  2. [VB-Cable](https://vb-audio.com/Cable/) (donationware, closed
     source, stable signed driver)

Without a virtual device, loopback capture of a real device still
works, but that device is also rendered directly by Windows and cannot
be delayed, so the copies will audibly lag behind it (echo limitation).

## Installation

Once the first version is published, the
[GitHub releases](https://github.com/roemer2201/audio-multiplexer/releases)
provide:

- `audio-multiplexer-setup-<version>.exe` - per-user installer (no
  administrator rights needed, installs below
  `%LOCALAPPDATA%\Programs`, creates a Start Menu entry and an
  uninstaller). Built with Inno Setup by the release workflow. Setup and
  Uninstall ask to close a running application first; silent runs
  (`/VERYSILENT /SUPPRESSMSGBOXES`) stop with a nonzero exit code instead.
- `audio-multiplexer-<version>-windows-x64.zip` - portable version;
  unpack anywhere and run `audio-multiplexer.exe`.

The binaries are not code-signed; Windows SmartScreen may warn on
first launch ("More info" > "Run anyway"). If Smart App Control is
active on Windows 11, it can block them, and Windows offers
[no exception for a single application](https://support.microsoft.com/en-us/topic/what-is-smart-app-control-285ea03d-fa88-4d56-882e-6698afdb7003).
Uninstalling keeps the
per-user config (`%APPDATA%\audio-multiplexer\config.toml`).

## Setup

1. Install one of the virtual audio devices above (the installer does
   not bundle a driver; the app is driver-agnostic).
2. Set the virtual device as the Windows default output (Settings >
   System > Sound), so applications play into it silently.
3. Start `audio-multiplexer.exe`: pick the virtual device as source
   (or leave "Default render device"), tick the real output devices,
   press Start, and adjust the sliders.

Selections and volumes are saved automatically and restored on the
next start.

Capture and recording use stereo. Mono is duplicated. For common 5.1
and 7.1 layouts the speaker mask routes center dialogue to both sides
and surround channels to their respective sides. The mix is normalized
to allow for simultaneous peaks and omits the dedicated LFE channel.
For unknown multichannel layouts, select stereo in the source settings.

### Tray

- "Minimize to tray" hides a minimized window completely, also from the
  taskbar. The close button still ends the application.
- "Start minimized in tray" opens no window at startup. Playback does not
  start by itself; use "Start" in the tray menu.
- A left click on the icon or "Show window" in its menu brings the window
  back. Starting the application a second time does the same instead of
  opening another instance.

## CLI usage

```
audio-multiplexer-cli list
audio-multiplexer-cli record [--source <DEV>] [--seconds 10] [--out capture.wav]
audio-multiplexer-cli play [--source <DEV>] --target <DEV> [--target <DEV> ...]
                           [--volume <DEV>=<0-100> ...]
audio-multiplexer-cli play        (restores the saved configuration)
audio-multiplexer-cli test-tone --target <DEV> --target <DEV> [--seconds N]
```

`<DEV>` is an index from `list`, an endpoint ID, or a unique exact device
name. `--source` defaults to the Windows default render device.
The engine prints a status line per device every 5 seconds (buffer
fill, volume, applied drift correction, underruns); stop it with
Enter or `--seconds`.

While the engine runs, volumes can be changed per device without
clicks (short gain ramp): type `v <target#> <0-100>` and press Enter,
where `<target#>` is the index shown in the status lines.

`play` with explicit `--target` arguments saves the session to the
config file; `play` without targets restores it (unplugged devices
are skipped with a warning but stay configured).

`--volume` is validated and applied in both modes. With restored targets
it overrides the saved volume for this run only; with explicit targets
the selected session, including initial volumes, is saved as before.

Notes:

- Loopback only delivers audio while something is playing on the
  source endpoint; during silence the engine rebuffers.
- The CLI does not reopen failed devices. It exits with an error if the
  source or all targets fail, so that a calling script can react.
- A target must not be the same device as the loopback source (this
  would create a feedback loop); the CLI rejects it and the GUI
  excludes the source from the target list.

## Building

Rust stable toolchain on Windows:

```
cargo build --release
```

CI runs `cargo fmt --check`, `cargo clippy -- -D warnings`, build and
tests on windows-latest. It also builds the portable zip and the Inno
Setup installer (`installer/setup.iss`) and tests installation and
uninstallation (`.github/workflows/package.yml`).

To release, set the version in `Cargo.toml` and push the matching tag
(`v1.0.0` for version 1.0.0). The release workflow repeats the packaging
and drafts a GitHub release; a tag that does not match fails.

To build the installer locally, install Inno Setup 6 and run:

```
cargo build --release
iscc /DAppVersion=1.0.0 installer\setup.iss
```

## License

MIT, see [LICENSE](LICENSE).
