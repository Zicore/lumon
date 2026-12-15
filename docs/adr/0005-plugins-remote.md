# ADR 0005 – Extensions and remote computers

The **Remote computers** extension on the host computer accepts connections
from Linux runners. Each runner captures data locally and initiates the
connection. The app can request live readings and recorded history.

## 1. Extensions

[xtask](../../xtask/src/build.rs) embeds SHA-256 hashes of each manifest and
executable in the app. The [extension host](../../crates/plugin/src/host.rs)
starts only enabled packages that match these hashes. It refuses to start them
if privileges are elevated or unknown. Extensions communicate over standard
input and output. The host monitors heartbeats and limits restarts.

A Windows job object or a Linux process group with a seccomp filter ties the
extension's lifetime to the app. This separation limits the impact of a crash.
Extensions run with the user's privileges.

## 2. Sources and identities

The [hub](../../crates/remote/src/hub.rs) assigns each approved device a
persistent source ID. The device table never reuses IDs. A PID and start time
identify a process only on one machine during one boot. The
[runner](../../apps/runner/src/recording.rs) therefore separates recordings by
boot. Gaps in the stream remain visible.

## 3. Connection and pairing

1. As a regular user, enable **Settings → Extensions → Remote computers**.
   By default, the extension listens on all IPv4 interfaces on TCP port 47811.
   To change the binding, edit `listen` in `extensions/remote/remote.txt` under
   the app data directory, then turn the extension off and back on.
2. On Windows, [runner-service.ps1](../../scripts/runner-service.ps1) can set
   up the Linux service over SSH. It builds in WSL and uses systemd and sudo
   on the target. Run it with `-Target <ssh-target>`, then run it again with
   the same target and `-Action Pair`.
3. Select **Add computer…** and copy the invitation. The script reads it from
   the clipboard. Keep it secret. It works once and expires after ten minutes.
   **Cancel invitation** invalidates it immediately.
4. Compare the short key on screen with the runner log (`-Action Status`).
   Select **Allow** only if they match. Otherwise, select **Reject**.
   **Revoke access…** disconnects the device and withdraws approval.
   Approval expires after 90 days without a connection.

Both peers prove possession of their private keys during the TLS 1.3 handshake.
The invitation contains the hub key fingerprint. After the handshake, an
unknown device can only redeem an invitation. The hub binds approval to the
device key verified during the handshake. The [key store](../../crates/remote/src/keystore.rs)
uses DPAPI on Windows and files with mode `0600` in a directory with mode
`0700` on Linux.

**R7 – Separate protocols.** The [local stream](../../crates/ipc/src/wire.rs)
uses `postcard` between processes from the same build. Runners and hubs can
update independently, so [mon-wire](../../crates/wire/src/lib.rs) uses Protobuf
with stable field numbers and a shared major version. Validation and limits
on incoming readings still apply after authentication.

## 4. Data transfer and limits

The [uplink](../../crates/remote/src/uplink.rs) sends machine information,
process names and readings. It strips command lines and working directories
from both live data and requested recordings unless the runner starts with
`--share-commands`.

- The hub allows four concurrent sign-ins, eight devices and one connection
  per device. The message size limit is 1 MiB, or 4 KiB before approval.
- The host limits each extension to 128 MiB of memory (committed memory on
  Windows, `RLIMIT_DATA` on Linux). The runner targets a private working set
  below 30 MiB and average CPU usage below 1% of one logical core.
- Queued data is limited to 4 MiB per connection and 32 MiB overall. On overflow,
  the hub drops the update and requests a fresh snapshot. Local capture never
  waits for the network.
- The connection closes after 15 seconds without a message. After connection
  failures, the runner gradually increases the delay between attempts.
- History queries can span up to 25 hours for an overview or 30 minutes for
  details. All parts of a response together must fit in 8 MiB.

## 5. Capture on Windows and Linux

**R1 – One collector on Windows.** A machine-wide mutex determines which
process captures and records data. Readers follow the stream over a named pipe.
The Windows runner reads this stream and does not support an uplink.

On Linux, the app captures data itself. The Linux runner can independently
record with `--record DIR` and pair with `--uplink DIR`. The
[systemd service](../../packaging/linux/mon-runner.service) uses a dedicated
account and stores up to 24 hours or 256 MiB under `/var/lib/mon-runner`.
It continues recording locally while unpaired. The service configuration
restricts outbound connections to local and private networks.

`-Action Remove` removes the service and keeps recordings. Add `-Purge` to
also remove stored data and the service account created by the installer.
