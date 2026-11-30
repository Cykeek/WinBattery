# WinBattery

A Windows battery charge limiter built in Rust and GPUI, with a Fluent / WinUI 3
interface and an HP firmware provider.

WinBattery keeps the battery inside a configurable charge band instead of
sitting at 100% on AC. It stops charging at the limit and resumes a few points
lower, reducing time spent at a high state of charge.

## Safety model

- The UI never writes firmware.
- A LocalSystem Windows service owns the firmware provider and the enforcement loop.
- The app talks to the service over a named pipe.
- A charge-related BIOS feature (`Adaptive Battery Extender` on this HP board) is
  detected and respected by default. Automatic mode monitors when the firmware
  feature is enabled; the user can explicitly choose Always to enforce anyway.
- Every firmware write is verified with a read-back. Two mismatches, or sustained
  charging above the limit while inhibit is active, latch the service into a
  degraded state: it stops enforcing and fails open to firmware control.

## Architecture

```
crates/
  winbattery-core/     domain types, charge band, BIOS classification, conflict state machine
  winbattery-service/  HP WMI provider, BIOS inventory, enforcement loop, named pipe, SCM host
  winbattery-app/      GPUI desktop app (Home + Settings)
```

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
cargo test -p winbattery-core -p winbattery-service
cargo build --release -p winbattery-service -p winbattery-app
```

## Service

The service must run elevated (LocalSystem) because the HP WMI interface is
privileged.

### Access

Because the service writes firmware as LocalSystem, its named pipe is the
security boundary:

- The pipe DACL grants SYSTEM and the active console session user only. Other
  accounts are refused by the OS, and remote pipe clients are rejected.
- `C:\ProgramData\WinBattery` is created with a protected DACL: SYSTEM and
  Administrators full control, Users read-only. Standard users cannot edit the
  settings the service loads.
- Diagnostics are written to that directory. The client never supplies a path,
  so a pipe request cannot aim a LocalSystem write at a file of its choosing.

```powershell
# from an elevated terminal
.\target\release\winbattery-service.exe --install
sc.exe start WinBattery

# check
.\target\release\winbattery-service.exe --client status
```

To remove it:

```powershell
.\target\release\winbattery-service.exe --uninstall
```

The service stores settings and a log under `C:\ProgramData\WinBattery`.

## App

```powershell
.\target\release\winbattery-app.exe
```

- Home shows the current charge, the active band, and the firmware feature state.
- Charge limit presets: 60, 70, 80, 85, 90, 100.
- Automatic / Always / Monitor only control how the app relates to OEM firmware.
- Settings exposes service state, BIOS features, diagnostics export, and a
  firmware-auto restore action.

The window uses a DWM Mica backdrop, system light/dark appearance, Fluent
surfaces, and a custom titlebar.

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
- Adaptive Battery Extender is detected and monitored; its semantics are still
  being learned. The app never writes BIOS settings.
- Tray-first behavior and an installer are not implemented yet.
- The timed discharge/resume test (stop 60 / resume 55) is pending a battery
  below 100%.
