# WinBattery

A Windows battery charge limiter built in Rust and GPUI, with a Fluent / WinUI 3
interface and an HP firmware provider.

WinBattery keeps the battery inside a configurable charge band instead of
sitting at 100% on AC. It stops charging at the limit and resumes a few points
lower, reducing time spent at a high state of charge.

## Safety model

- The UI never writes firmware. A LocalSystem Windows service owns the provider
  and the enforcement loop; the app talks to it over a named pipe.
- The app asks for elevation when it launches and installs the service itself: it
  copies the shipped service binary into `%ProgramFiles%\WinBattery`, registers
  SCM against that copy, and starts it. A standard account cannot replace that
  image, and the folder's ACL is what enforces it.
- The window trusts a number only after the pipe's server is proved to be the
  LocalSystem service (server process id, then its token user SID); a second
  process answering on that name is refused with a sentence, not drawn.
- Every firmware write is verified with a read-back. Two mismatches, or sustained
  charging above the limit while inhibit is active, latch the service into a
  degraded state: it stops enforcing and fails open to firmware control.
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

## Build

Requirements:

- Rust stable with the MSVC target (`rustup default stable-x86_64-pc-windows-msvc`)
- Visual Studio Build Tools with the C++ workload and a Windows SDK
- Windows 10/11

```powershell
.\build.ps1                                        # release build, sweeps stale artifacts,
                                                   # restarts a running window or service
cargo test -p winbattery-core -p winbattery-service
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

The build embeds a VERSIONINFO resource so a Windows shell shows WinBattery, not
the executable's file name.

## Service

The service runs as LocalSystem because the HP WMI interface is privileged, and it
is installed by the app rather than by hand. From an elevated terminal:

```powershell
.\target\release\winbattery-service.exe --install   # same registration the app performs
sc.exe start WinBattery
.\target\release\winbattery-service.exe --client status
.\target\release\winbattery-service.exe --uninstall
```

### Access

Because the service writes firmware as LocalSystem, its named pipe is the security
boundary:

- The pipe DACL grants SYSTEM and the active console session user only. Other
  accounts are refused by the OS, and remote pipe clients are rejected.
- `C:\ProgramData\WinBattery` is created with a protected DACL: SYSTEM and
  Administrators full control, Users read-only. Standard users cannot edit the
  settings the service loads.
- The record (`history.dat`) and its key are readable only through the service; a
  tampered record is refused, not repaired.
- Diagnostics are written to that directory. The client never supplies a path, so
  a pipe request cannot aim a LocalSystem write at a file of its choosing.

## App

```powershell
.\target\release\winbattery-app.exe
```

- Home shows the live charge, the band in force, the measured charge rate (held,
  charging or discharging) and the daily history the service recorded.
- Charge limit presets: 60, 70, 80, 85, 90, 100; stop and resume are shown as the
  band actually enforced.
- Settings shows service state, BIOS features, diagnostics export and the firmware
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

## Current scope

- HP provider only. Lenovo, Dell and Asus adapters are not implemented.
- The service enforces a binary inhibit/auto switch plus a software band. It does
  not set a firmware percentage.
- Adaptive Battery Extender is detected and monitored; the app never writes BIOS
  settings. Automatic mode defers to it, Always enforces anyway, and Monitor only
  reports.
- No MSI or packaged installer: the app's first launch is the install, and
  `--uninstall` removes the service. There is no auto-update channel.
