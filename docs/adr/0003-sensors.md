# ADR 0003 – CPU and motherboard sensors on Windows

## Privileges and lifecycle

[MonSensors](../../sidecars/sensors/Program.cs) reads sensors through
LibreHardwareMonitor and the separately installed PawnIO driver. In testing,
`pawnio_open` failed with `0x80070005` without administrator privileges and the
library returned zero values. Only the optional helper needs elevation to take
these readings.

[Sensor settings](../../apps/desktop/src/sensors.rs) offer setup, updates and
removal with a Windows confirmation prompt. Setup copies the helper to
`%ProgramFiles%\monitor-app\sensors`. The scheduled task `monitor-app\Sensors`
starts it with elevated privileges at sign-in. The protected directory prevents
standard users from replacing the executable that the task runs. After updating
the app, update the installed copy of the helper separately.

## Readings

The helper samples only while a reader is connected. On Windows 11, an elevated
update took about 5 to 11 ms at a one-second sampling interval. Available
readings depend on the motherboard.

The named pipe `\\.\pipe\monitor-app-sensors` carries one tab-separated line
per second with the identifier `mon-sensors 1`. The helper accepts no commands.
The [reader](../../crates/platform-windows/src/sensors.rs) skips unknown fields
and rejects unknown protocol versions. Readings become unavailable after five
seconds without fresh data.

## Distribution

[MonSensors.csproj](../../sidecars/sensors/MonSensors.csproj) references
LibreHardwareMonitorLib 0.9.6 (MPL-2.0) and uses a locked
[NuGet dependency graph](../../sidecars/sensors/packages.lock.json).
The twelve embedded PawnIO modules (LGPL-2.1) match version 0.2.2 byte for byte.
The Windows package includes their source code and build files along with the
replaceable sensor library. The driver is distributed separately.

- [Licenses, sources and library replacement](../../packaging/third-party/README.txt)
- [Module source provenance and checksums](../../packaging/third-party/SOURCES.txt)
- [Sensor dependency notices](../../packaging/third-party/SENSOR-NOTICES.txt)
