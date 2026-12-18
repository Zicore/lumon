# Lumon

Lumon is a desktop process and performance monitor for Windows and Linux.
It records system activity so you can investigate a slowdown after it has passed.
Findings distinguish direct measurements from correlations with busy applications.

![Lumon Overview with CPU, memory, disk, network, GPU and response time charts above a list of processes ranked by CPU usage](docs/images/lumon-overview.png)

## Get started

**Windows** — Download the ZIP from [Lumon releases](https://github.com/Zicore/lumon-releases/releases),
extract the whole folder and start `lumon.exe` as a regular user. Keep the companion
programs and the `plugins` directory together. The features below describe the
current source tree and may differ from the latest package.

**Build from source** — Use [rustup](https://rustup.rs/) with the
[pinned toolchain](rust-toolchain.toml). On Windows use the MSVC toolchain
with the C++ build tools and Windows SDK. On Linux use a native C toolchain
and a desktop session with X11 or Wayland and OpenGL.

```sh
cargo xtask build
```

Run `.\target\release\lumon.exe` in PowerShell or `./target/release/lumon` on Linux.
Add `--demo` for sample data. **Settings** offers English and German.

## Investigate a slowdown

1. Open a finding on **Overview** or select a resource in **Performance**.
   Click or drag on a chart to inspect a point in time. Press `Esc` to return to live data.
2. Select a process to inspect its resource use, command line and startup chain
   when available. The chain identifies who launched the process.
3. For a live CPU spike, choose **Analysis → Analyze now**. The five-second
   sample shows busy threads. You can switch pages while it runs or cancel it.
4. For an earlier incident, open **History**. **Recordings** lists the local
   files, sizes and paths.

Use `Ctrl+K` to search for a page, process or action, `/` to filter processes
and `Space` to pause the view. **Storage** maps file sizes and growth between scans.
**Autostarts** shows which entries run at sign-in.

## Capture and permissions

- **Windows** samples processes without elevation. **Settings → Capture permissions**
  can restart Lumon as administrator to capture short-lived processes and
  per-process network traffic through kernel events.
- **Windows sensors** for CPU temperature and motherboard fans are optional.
  Building the helper requires the .NET 9 SDK. Running it requires the .NET 9
  runtime and the separately installed PawnIO driver. Set up, update or remove
  its elevated task under **Settings → Sensor access**.
- **Linux** samples `/proc` once a second and can miss processes between samples.
  Sensor and GPU readings depend on available drivers and permissions.
  Missing readings appear as gaps.

The Windows build also provides `mon.exe` in the same folder as Lumon.

```powershell
.\mon.exe doctor
.\mon.exe why
.\mon.exe why --since 10m --json
.\mon.exe tree
.\mon.exe incidents
```

Only one recorder can run at a time. To record in the foreground, turn off
**Settings → Record at sign-in** if enabled, close Lumon and run
`.\mon.exe record`. Press `Ctrl+C` to stop. Re-enable **Record at sign-in**
afterwards if you want background recording.

## Recording and privacy

Live capture writes hourly files under `recordings` in the app data directory.
The default retention limits are 24 hours and 1 GiB.

- Windows uses `%LOCALAPPDATA%\monitor-app`. **Record at sign-in** starts
  `collectord.exe` for background recording. Turn it off before moving the folder.
- Linux uses `$XDG_DATA_HOME/monitor-app` (usually `~/.local/share/monitor-app`).
  The desktop app records while open. A separate Linux runner can record as a service.

Command lines and paths can contain secrets. Lumon filters known patterns.
Review reports, screenshots and recordings before sharing them.

**Remote computers** is optional. Enable it under **Settings → Extensions**
as a regular user to accept connections from paired Linux runners. A runner sends
machine information, process names and measurements over TLS and can serve
recorded history. Command lines and working directories require `--share-commands`
on the runner. Compare the key with the runner log before allowing a computer.
Use **Revoke access** to disconnect it. See [pairing and data flow](docs/adr/0005-plugins-remote.md).

## Contributing

Run `cargo xtask check` for formatting, Clippy and tests. Use
`cargo xtask build --debug` for debug builds. See the [contribution guidelines](AGENTS.md)
and [architecture decisions](docs/adr/).

When reporting a bug, include the build, operating system and steps to reproduce
the issue. Use sample data if possible.

## License

Lumon's own code is available under the [MIT License](LICENSE).
Third-party components retain their own licenses. See the [notices and sources](packaging/third-party/README.txt)
and [Rust notices](packaging/third-party/RUST-NOTICES.txt), including the modified
[egui_glow](vendor/egui_glow/) and embedded fonts.
