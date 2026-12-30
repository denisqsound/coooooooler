# Apple Silicon Fan Control

Experimental macOS fan control app for Apple Silicon Macs, written in Rust.

This project focuses on a simple workflow for M-series MacBooks:

- choose the component temperature to watch
- choose the temperature where fan speed should reach maximum
- let the app ramp fan speed smoothly from quiet to max
- switch back to system control at any time
- force maximum cooling when needed
- see the speed and temperature of every fan in the menu bar
- see which apps produce the most heat

The app currently targets Apple Silicon only. Intel Macs are out of scope.

## Status

This is an experimental utility that talks to Apple SMC and uses a privileged helper for real fan writes.

Use it carefully:

- this is not an official Apple utility
- this is not affiliated with or derived from the commercial Macs Fan Control app
- hardware behavior and sensor mappings may differ between models and macOS versions
- incorrect fan control can lead to noise, battery drain, or thermal behavior you do not want

## Modes

Each fan has three modes:

- `Adaptive`: watch a selected component and smoothly ramp the fan to maximum at a chosen temperature
- `System`: return control to the default macOS thermal policy
- `Max`: force the fan to maximum allowed RPM

The intended main mode is `Adaptive`. All fans share one setup until you turn off
`Same for all fans`. Changes apply right away and are saved automatically.

## Menu Bar

The fan icon in the menu bar shows the speed and temperature of every fan and switches
the mode of all fans.

Closing the window keeps the app running in the menu bar. To quit when the window closes,
turn off `Keep running after closing the window` in `Settings`.

## What Produces The Heat

The window lists the five apps that use the most power, the menu bar the top three. Click
an app in the window to see the programs it started and the power each of them uses. macOS counts the energy the CPU spends on every process, and practically all of it
turns into heat. The values are averaged over about ten seconds.

- helper processes, command line tools and build jobs count towards the app that started
  them, for example a compiler towards the terminal or editor it runs in
- programs that no app started appear under their own name
- power used by the GPU is not included
- processes of macOS and of other users are not included, because reading them needs root

## What Happens When The App Quits

SMC keeps the last manual fan speed even after the program that set it is gone. The app
therefore returns the fans to macOS whenever it stops:

- on a regular quit (⌘Q, the menu bar, logout, `kill`) the app does it itself
- after a crash or `kill -9` the helper does it, once it has not heard from the app for 20 seconds
- when the helper is stopped or removed, it does it before it exits

The mode you chose is remembered and applies again the next time the app starts.
The last two need helper 0.2.0. The app offers to update an older one.

## Supported Platform

- macOS on Apple Silicon
- tested against an M3 Max profile in this repository
- Rust toolchain required for building from source

## Project Layout

- `src/engine.rs`: control loop on a background thread, independent of the window
- `src/policy.rs`: how fast a fan should spin at a given temperature
- `src/heat.rs`: power used by each app
- `src/gui/`: main window, drawn on the CPU because macOS reserves hundreds of megabytes for apps that draw with the GPU
- `src/menu_bar.rs`: menu bar icon and menu
- `src/helper_server.rs`: privileged helper that writes to SMC
- `src/bin/`: helper and CLI binaries
- `assets/`: app icon and the script that draws it
- `config/`: example config files for the CLI
- `Taskfile.yml`: tasks for development, install, and autostart

## Build

```bash
task dev
```

Or directly:

```bash
cargo build --bins
cargo run
```

## Installation

```bash
task install
```

This will:

- build release binaries
- install a Finder-visible app bundle at `~/Applications/coooooooler.app`
- install the helper binary inside that app bundle
- restart the app if it is running

## Enable Real Fan Control

The GUI can monitor temperatures without privileges, but changing fan RPM requires the privileged helper.

After launching the app:

1. Click `Install helper`
2. Approve the macOS administrator prompt
3. The helper will be installed and used for live fan writes

You can inspect helper state with:

```bash
task helper:status
```

## Autostart

Launch in the menu bar at login:

```bash
task autostart
```

Disable it:

```bash
task autostart:off
```

Remove local installation:

```bash
task uninstall
```

## Other Useful Tasks

```bash
task test
task doctor
```

- `task test`: run Rust tests
- `task doctor`: print model, helper, SMC, and fan diagnostics

## How Adaptive Mode Works

`Adaptive` mode does not require you to hand-edit a full fan curve.

Instead you choose:

- the component or sensor group to track
- the temperature where cooling should reach maximum

The app then builds a smooth curve automatically:

- lower temperatures stay near the fan's quiet minimum
- fan speed ramps up as temperature rises
- maximum RPM is reached at your chosen threshold

If the selected sensor cannot be read, the fan goes back to macOS until it can.

## Known Limitations

- sensor mappings are model-specific and may need adjustment for some Macs
- helper installation is currently triggered from the app and depends on macOS administrator approval
- this project is currently source-first and developer-oriented, not yet a polished packaged `.app`
- the repository currently does not include signing, notarization, or a packaged installer

## Publishing Notes

Before making the repository public, review local build artifacts and local machine files.

At minimum, do not publish:

- `target/`
- local terminal logs
- local app install directories under `~/Applications`
- any future private certificates, signing identities, or secret config files

## License

Add the license you want to publish this under before making the repository public.

## Disclaimer

This software is provided as-is. You are responsible for testing it on your own hardware and deciding whether you trust its fan behavior on your machine.
