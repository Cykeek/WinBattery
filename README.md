# WinBattery

A Windows battery charge limiter built in Rust and GPUI, with a Fluent / WinUI 3
interface and an HP firmware provider.

WinBattery keeps the battery inside a configurable charge band instead of
sitting at 100% on AC. It stops charging at the limit and resumes a few points
lower, reducing time spent at a high state of charge.

## Safety model

For diagnostic codes, causes, safe recovery, and maintenance rules, see [Troubleshooting codes](ERROR_CODES.md).

- The UI never writes firmware. A LocalSystem Windows service owns the provider
  and the enforcement loop; the app talks to it over a named pipe.
- The app asks for elevation when it launches and installs the service itself: it
  copies the shipped service binary into `%ProgramFiles%\WinBattery`, registers
  SCM against that copy, and starts it. A standard account cannot replace that
  image, and the folder's ACL is what enforces it.
- The window trusts a number only after the pipe's server is proved to be the
  LocalSystem service (server process id, then its token user SID); a second
  process answering on that name is refused with a sentence, not drawn.
- All mutations pass through one serialized service worker. Policy, capabilities,
  fresh telemetry and input values are checked before firmware calls. Dry runs
  and Monitor only perform no firmware writes.
- Every firmware write is verified with a read-back. Two mismatches, or sustained
  charging above the limit while inhibit is active, latch the service into a
  degraded state: it stops enforcing. Outside Monitor only, one automatic recovery
  attempt requests Auto; a failed attempt is reported, never retried blindly.
- Mutation replies separate completion, settings persistence, firmware acceptance
  and read-back. A timeout means the outcome is unknown, not that nothing changed.
  No automatic rollback follows a partial firmware operation.
- The service's record of charging days is sealed with a key only the service can
  read; a record that does not match its seal is reported as an incident, never
  drawn as history.

## Architecture

```
crates/
  winbattery-core/     domain types, charge band, charge classification, trend, history and seal
  winbattery-service/  HP WMI provider, BIOS inventory, enforcement loop, named pipe, record, SCM host
  winbattery-app/      GPUI desktop app (Home + Settings), pipe client, tray, elevation, service install
```

Delivery is one elevated app. Its first launch stages and registers the service,
claims a single-instance mutex before the UAC prompt, and keeps the window and the
tray icon in step with the service's real state. Closing the window follows the
owner's preference: keep running in the tray, or exit.

### HP protocol

Verified on an HP Laptop 15-fc0xxx (board 8B2F, BIOS F.25):

- `root\wmi:hpqBIntM` exposes `hpqBIOSInt4`.
- `InData` is an embedded `hpqBDataIn` instance.
- `Command` 1 reads, 2 writes; `CommandType` 0x2B; `Size` 4.
- `hpqBData` is a little-endian u32 with the mode in bits 15:8:
  - `0x0000` — auto (firmware controls charging)
  - `0x0500` — inhibit charging
- `OutData` is a `hpqBDataOut4` with `rwReturnCode`, `Sign` and `Data`.
- The call must target the `hpqBIntM` **instance**, not the class path.
- A raw value without the mode shift is a silent no-op, so read-back verification
  is mandatory.

The built-in writable profile requires that manufacturer, model, board and BIOS
version, plus a valid protocol probe. Detection alone never enables writing.
Other hardware remains observable as unsupported; no speculative vendor fallback
is used. Optional BIOS inventory failure does not disable verified charging control.

### BIOS settings

The service inventories `root\HP\InstrumentedBIOS:HP_BIOSEnumeration` and uses
`HP_BIOSSettingInterface.SetBIOSSetting` only for enumerated settings whose fresh
metadata permits editing. Clients send setting IDs, expected current values and
enumerated choices; raw WMI paths and method names are never accepted from clients.

Unknown protection metadata, unreadable password state, physical-presence
requirements, prerequisites, hidden or read-only settings deny edits. When a setup
password is required, **Settings → Charging → Advanced Settings → Authenticate**
submits the existing password with a same-value firmware write to an eligible
battery setting and checks fresh read-back. Only the running service retains the
credential for later edits. Restarting the service clears it. WinBattery never
logs it or saves it to preferences. Passwordless systems need no authentication.
Accepted edits require matching fresh read-back; settings requiring a reboot can
remain unconfirmed. There is no automatic retry.

Recommendations require setting-specific applicability, rationale and evidence.
Without those, Settings displays **No verified recommendation**. This build has
no verified setting recommendations. Current-machine BIOS editability and live
write/read-back remain unverified; implementation tests do not establish hardware
support for a particular BIOS setting.

## Build

Requirements:

- Rust stable with the MSVC target (`rustup default stable-x86_64-pc-windows-msvc`)
- Visual Studio Build Tools with the C++ workload and a Windows SDK
- Windows 10/11

```powershell
.\build.ps1             # main build (target\release, no logger); restarts what is stale
.\build.ps1 -Dev    # development build (target\debug, logger + log console)
cargo test -p winbattery-core -p winbattery-service
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

There are exactly two builds. The development build in `target\debug` carries
the development logger and is the one to test changes in; the main build in
`target\release` is the final artifact, made once the changes are confirmed. No
other build folders are used, and `target\debug` is reused for every test round.

The build embeds a VERSIONINFO resource so a Windows shell shows WinBattery, not
the executable's file name.

## Service

The service runs as LocalSystem because the HP WMI interface is privileged. Launch
the app to stage, install and start it. CLI installation and console service mode
are disabled to avoid unsafe image paths and a second firmware writer.
From an elevated terminal:

```powershell
.\target\release\winbattery-service.exe --client status
.\target\release\winbattery-service.exe --uninstall
```

### Access

Because the service writes firmware as LocalSystem, its named pipe is the security
boundary:

- The pipe DACL grants SYSTEM and the active console session user. If that user
  cannot be resolved, it falls back to SYSTEM and Administrators. Remote pipe
  clients are rejected.
- `C:\ProgramData\WinBattery` is created with a protected DACL: SYSTEM and
  Administrators full control, Users read-only. Standard users cannot edit the
  settings the service loads.
- Users can read, never write, `history.dat`; its key is service-only. A record
  failing its seal is kept aside before a new chain starts. Unreadable files or
  missing keys never silently replace existing history.
- Diagnostics are written to that directory. The client never supplies a path, so
  a pipe request cannot aim a LocalSystem write at a file of its choosing.

## App

```powershell
.\target\release\winbattery-app.exe
```

- Home shows the live charge, the band in force, the measured charge rate (held,
  charging or discharging) and the daily history the service recorded.
- Charge limits: 80–95%; stop and resume are shown as the
  band actually enforced.
- Settings shows service state, BIOS features and service-owned enumerated BIOS
  controls, diagnostics export and the firmware
  auto-restore action, plus the window's close behaviour.
- The window uses a DWM Mica backdrop, system light/dark appearance, Fluent
  surfaces, a custom titlebar and a tray icon drawn at runtime.
- Keyboard: Tab reaches the controls, Enter and Space activate them, and focus is a
  visible edge.

## Diagnostics

```powershell
winbattery-service --probe                 # read state and full BIOS inventory
winbattery-service --client diagnostics    # JSON through the running service
winbattery-service --client export         # write a redacted diagnostics bundle
```

The service log is at `C:\ProgramData\WinBattery\service.log`.

### Development logs

While the project is in development, `.\build.ps1 -Dev` builds a
`dev-logs` variant of both binaries into `target\debug` and opens a console
viewer (`winbattery-devlog.exe`). The app also opens that viewer on start in
dev-logs builds. Closing the console exits only the viewer; the app and
service keep running, and the viewer can be relaunched at any time. The main
build (`target\release`) has no logger.

Structured one-line JSON events (timestamp, source, level, event, operation,
duration, outcome, diagnostic code, and allowlisted fields) are appended to:

- App: `%LOCALAPPDATA%\WinBattery\app-dev.log`
- Service: `C:\ProgramData\WinBattery\service-dev.log`

Both files rotate at 10 MiB into five generations. Coverage includes app and
service lifecycles, elevation and staging, pipe requests with raw OS errors
and timings, sensor reads (power, health, drain and rate state), charging-flow
changes, settings persistence,
firmware mutation outcomes, notifications, and panics. Logging is queued on
a bounded channel so it never blocks enforcement; queue overflows are
reported as `log.dropped` events. Logs never contain credentials, tokens,
usernames, or BIOS setting values. Normal builds without `-Dev` keep the
original plain service log only.

The viewer honors `WINBATTERY_APP_LOG` and `WINBATTERY_SERVICE_LOG` path
overrides. It colors each line by severity when the console supports virtual
terminal sequences: errors bright red, warnings yellow, info cyan, debug gray.
The JSONL files themselves stay plain text.

## Current scope

- One verified HP charging profile. Lenovo, Dell and Asus adapters are not implemented.
- The service enforces a binary inhibit/auto switch plus a software band. It does
  not set a firmware percentage.
- Adaptive Battery Extender is detected and monitored. Automatic and Always enforce
  the selected charge band; Monitor only reports. Choosing Use BIOS persists
  Monitor only across restarts. Restore persists Monitor only before its explicitly
  authorized one-shot Auto request; partial completion remains visible.
- IPC protocol 3 requires matching app/service binaries. CLI `--apply` requests the
  running LocalSystem service; it never creates a second firmware writer. Read-only
  console observation does not open the production history store.
- No MSI or packaged installer: the app's first launch is the install, and
  `--uninstall` removes the service. There is no auto-update channel.
