Lumon Windows distribution: third-party software
================================================

Third-party licences, copyright notices and source rights remain in effect
independently of Lumon. Lumon patches egui_glow 0.37.0 to handle zero-sized
windows when reading screen pixels. The sensor libraries below are unmodified.
RUST-NOTICES.txt includes the Rust dependencies and the embedded font licences
(Hack, Noto Emoji, Ubuntu and egui icons). Build-only dependencies may also be
listed. For dual-licensed Rust dependencies we use the MIT or Apache-2.0 option.

Sensor DLLs and their source
---------------------------
SENSOR-NOTICES.txt includes package versions, copyright notices, pinned source
locations and bundled upstream notices. MPL-2.0.txt contains the full licence.
Source code can be obtained free of charge at these exact public locations:

LibreHardwareMonitorLib 0.9.6 (MPL-2.0):
https://github.com/LibreHardwareMonitor/LibreHardwareMonitor/tree/3d331e3370efb858411f19511373eff65a218701
BlackSharp.Core 1.0.7 (MPL-2.0), copyright Florian K.:
https://github.com/Blacktempel/BlackSharp/tree/c70b735c6cec123ee8a046ac4a0bc6c606f52cf0
DiskInfoToolkit 1.1.2 (MPL-2.0), copyright Florian K.:
https://github.com/Blacktempel/DiskInfoToolkit/tree/25319eae5781e75bcf141e844ceab2afe94d40ea
RAMSPDToolkit-NDD 1.4.2 (MPL-2.0), copyright Florian K.:
https://github.com/Blacktempel/RAMSPDToolkit/tree/3b47b960e0830fef344624ad5e389675d5f0a1ce
This is the no-driver-distribution build: its project excludes the PawnIO and
WinRing0 embedded resources and driver implementation with RELEASE_NDD.

HidSharp 2.6.4 is Apache-2.0, copyright 2010-2025 James F. Bellinger.
Its full licence is reproduced in SENSOR-NOTICES.txt.
Mono.Posix.NETStandard 1.0.0 and its native helper use the Mono licences;
see MONO-LICENSE.txt (MIT and retained third-party notices).
System.CodeDom 10.0.2, System.Management 10.0.2, System.IO.Ports 10.0.3 and
System.Threading.AccessControl 10.0.3 use MIT; see DOTNET-MIT.txt and the
retained .NET third-party notices in SENSOR-NOTICES.txt.

PawnIO modules inside LibreHardwareMonitorLib
-------------------------------------------
These are separate interpreted modules under LGPL 2.1. See LGPL-2.1.txt.
The PawnIO driver/installer and a separate PawnIOLib DLL are not distributed.
The driver is installed separately by the user.

Complete upstream module sources, headers, build workflow and the compiler
source RPM accompany this package in PawnIO.Modules-0.2.2.zip. All twelve
embedded module binaries match the official 0.2.2 release byte for byte.
The upstream LHM resource README's reference to 0.1.6 is outdated.
See SOURCES.txt for original download locations and SHA-256 values.

To rebuild, unpack the source archive and follow .github/workflows/ci.yml:
in Oracle Linux 9, install _pawn/pawn-*.x86_64.rpm, then run
  for f in ./*.p; do pawncc "$f" '-iinclude' '-C64' '-;+' '-(+'; done
Use the included source RPM to rebuild the compiler if needed.
To replace modules, put the resulting modules in the LHM source project's
LibreHardwareMonitorLib/Resources/PawnIo directory under the matching .bin
names and rebuild the net9.0 library with the .NET SDK. Normal PawnIO driver
signature requirements also apply to custom modules; see the upstream wiki:
https://github.com/namazso/PawnIO.Modules/wiki

Lumon loads the separate sensors/LibreHardwareMonitorLib.dll at runtime.
You may replace it with a compatible modified library containing your modules;
there is no Lumon DLL integrity check or static/single-file linking preventing
this. Keep its public API compatible and restart the sensor component after
replacement. For an installed sensor task, use the sensor setup again to copy
your replacement to the task's installation directory.

You may modify these LGPL components for your own use and reverse engineer
the combined work to debug those modifications. Lumon imposes no restriction
on those rights. This distribution makes no warranty for third-party software;
the full disclaimers and conditions in each upstream licence apply.
