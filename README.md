# WinBattery

WinBattery is a Windows app that helps you limit how much your laptop battery charges while plugged in. Choose an 80%, 85%, 90%, or 95% charge limit, see whether charging actually stopped, and keep the limit active after closing the window.

WinBattery reduces time spent at a high charge level. Charging control requires supported hardware and firmware; it is not a universal battery-life guarantee.

## What it does

- **Charge limits:** choose 80%, 85%, 90%, or 95%. WinBattery stops charging at the limit and resumes when the battery falls to 5 percentage points below it (for example, stop at 80%, resume at 75%).
- **Measured status:** Home shows the current charge, measured power and charging state, battery health, estimated app usage, charging speed, and a 7-day routine history.
- **Background enforcement:** a Windows service keeps enforcing the limit when the app window is closed or the app exits.
- **BIOS controls where available:** Settings can display eligible battery-related BIOS settings exposed by the firmware, with confirmation and read-back checks.
- **Clear failure states:** missing or stale readings are shown as unknown, not zero or confirmed. Firmware write outcomes are reported separately from settings persistence and read-back.
- **Keyboard and display options:** keyboard navigation, visible focus, and an interface scale from 100% to 200% that is independent of Windows scaling.

## Compatibility

**Tested hardware:** WinBattery's charge control has been tested on an HP Laptop 15-fc0xxx (board 8B2F, BIOS F.25). Charging control requires this verified hardware and firmware profile plus a successful firmware probe. Other devices and BIOS versions may behave differently, even within the same manufacturer. On unsupported hardware, the app shows an unsupported-device notice and exits without attempting firmware writes.

Only one charging profile is currently implemented. No Lenovo, Dell, or Asus firmware adapters are included.

## How charging control works

WinBattery uses the laptop's binary charge inhibit/auto switch plus a software charge band. It does not set a firmware charge percentage and does not force the battery to discharge.

- At or above the selected limit on AC power, the service inhibits charging.
- When the battery falls to 5 points below the limit, the service returns control to the firmware so charging can resume.
- If you lower the limit below the current charge level, WinBattery asks for confirmation. Further charging stops, and the battery stays at its current level until it drains below the resume point on battery power.
- If enforcement is paused, degraded, or unknown, do not rely on the selected limit. Use the laptop's BIOS charging controls if needed.

The service alone writes firmware. The app displays the service's measured state and sends requests over a named pipe; it never writes firmware directly.

## Getting started

WinBattery is delivered as two executables that must stay together:

- `winbattery-app.exe`
- `winbattery-service.exe`

Run `winbattery-app.exe`. The app requests elevation through Windows UAC, stages the service binary into `%ProgramFiles%\WinBattery`, registers the `WinBattery` service as LocalSystem with automatic startup, and starts it. On later launches, it updates the staged service if the binary changed.

A second launch activates the existing window instead of opening another one.

There is no MSI installer and no auto-update channel. The app's first launch is the installation step.

### Closing the window

Settings → General → Closing the window controls what the title-bar close button does:

- **Tray** (default): hides the window and keeps the app running in the notification area.
- **Exit**: closes the app.

In both cases, the Windows service keeps running and continues enforcing the saved charge policy.

## Settings overview

Settings has four tabs: **General**, **Charging**, **Service**, and **Diagnostics**.

- **General:** interface scale (100%, 125%, 150%, 175%, 200%), close behavior, and a support summary.
- **Charging:** Battery Limit enable/disable, firmware and BIOS settings, advanced BIOS settings, BIOS authentication, and the last change result. Disabling Battery Limit switches the service to monitoring only, without firmware writes.
- **Service:** service status, version, diagnostic codes, and firmware details.
- **Diagnostics:** export a JSON diagnostics bundle, restore firmware auto control, and toggle Windows telemetry (DiagTrack) collection system-wide.

Changes apply when selected or confirmed; there is no global Save button. Controls are disabled when the service is offline or the current status is stale. Settings updates automatically as the service reports new state.

### BIOS settings and authentication

Where the firmware exposes eligible battery-related settings, WinBattery lists the current value and the choices reported by the firmware. Edits require confirmation and a fresh read-back. Settings that require a reboot may remain unconfirmed. There is no automatic retry.

If the BIOS requires a setup password, Settings → Charging → Advanced Settings → Authenticate opens a password prompt. The running service keeps the password only in memory for the current service session. It is not saved to preferences or written to logs, and restarting the service clears it. Passwordless systems need no authentication. This build includes no verified BIOS setting recommendations.

**Restore firmware auto** in Diagnostics asks the service to save Battery Limit as disabled and then request firmware auto control. It requires confirmation. If the firmware step fails after saving, the limit stays off.

## Build from source

### Prerequisites

- Windows 10 or 11.
- [Git for Windows](https://git-scm.com/download/win).
- [Rustup](https://rustup.rs/) with the current stable MSVC toolchain, Rustfmt, and Clippy.
- [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) with the **Desktop development with C++** workload and a Windows SDK.
- Internet access for the first build so Cargo can download the crates pinned by `Cargo.lock`.

### Fresh clone

```powershell
git clone https://github.com/Cykeek/WinBattery.git
cd WinBattery
rustup default stable-x86_64-pc-windows-msvc
rustup component add rustfmt clippy
```

### Run checks

Run formatting, Clippy, and tests before building:

```powershell
cargo fmt --all --check
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo clippy --workspace --locked --all-targets --all-features -- -D warnings
cargo test --workspace --locked
cargo test --workspace --locked --all-features
```

`cargo build` does not run these checks.

### Build

Development build with the development logger:

```powershell
cargo build --workspace --locked --features dev-logs
```

Outputs in `target\debug`:

- `winbattery-app.exe`
- `winbattery-service.exe`
- `winbattery-devlog.exe` (development log viewer)

Release build without the development logger:

```powershell
cargo build --release --locked --workspace --no-default-features
```

Outputs in `target\release`:

- `winbattery-app.exe`
- `winbattery-service.exe`

Keep the app and service binaries from the same build together. They communicate using IPC protocol 8; mismatched versions disable controls and report a protocol error.

### Build script

The repository also includes `build.ps1`:

```powershell
.\build.ps1             # release build; runs checks first
.\build.ps1 -Dev        # debug build with dev-logs; opens the log viewer
.\build.ps1 -NoTidy -NoRestart
```

`build.ps1` runs formatting, Clippy, and tests for both default and all-features configurations before building. It can also:

- remove run artifacts and stale binaries;
- rename locked executables that are still running;
- request elevation to restart a running app or service;
- open the development log viewer with `-Dev`.

`-NoTidy -NoRestart` reduces those side effects but still runs the checks and build. If PowerShell blocks local scripts, run:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\build.ps1
```

### Launch a local build

```powershell
.\target\release\winbattery-app.exe
```

Keep `winbattery-service.exe` in the same folder. The first launch stages and installs the service. To compile without touching an installed service, use the direct `cargo build` commands above.

## Service and data

The service runs as LocalSystem because the firmware interfaces are privileged. From an elevated terminal:

```powershell
.\target\release\winbattery-service.exe --client status
.\target\release\winbattery-service.exe --client diagnostics
.\target\release\winbattery-service.exe --client export
.\target\release\winbattery-service.exe --probe
.\target\release\winbattery-service.exe --uninstall
```

- `--client` commands talk to the running service through its named pipe.
- `--probe` reads firmware state and the BIOS inventory.
- `--uninstall` removes the Windows service. Settings, history, and diagnostics under `C:\ProgramData\WinBattery` are left in place.

### Data locations

- Staged service: `%ProgramFiles%\WinBattery\winbattery-service.exe`
- Service settings and history: `%ProgramData%\WinBattery` (`settings.json`, `history.dat`, `history.key`)
- Service log: `%ProgramData%\WinBattery\service.log`
- App preferences: `%LOCALAPPDATA%\WinBattery\app.json`
- Development app log: `%LOCALAPPDATA%\WinBattery\app-dev.log`
- Development service log: `%ProgramData%\WinBattery\service-dev.log`

The service data folder uses a protected ACL: SYSTEM and Administrators have full control, and standard users have read-only access. Charging history is sealed with a service-only key; a modified or unreadable record is quarantined and reported instead of being shown as trusted history.

## Diagnostics and logs

For diagnostic codes, causes, safe recovery steps, and maintenance rules, see [Troubleshooting codes](ERROR_CODES.md).

- **Diagnostics export:** Settings → Diagnostics → Export JSON writes `C:\ProgramData\WinBattery\diagnostics-<timestamp>.json`. It includes status, BIOS inventory with SKU and model partially redacted, conflict events, and provider quirks. Review exported files before sharing; they are not guaranteed to be anonymous.
- **Service log:** `C:\ProgramData\WinBattery\service.log`.
- **Development logs:** builds with the `dev-logs` feature write one-line JSON events to the app and service development log paths above. Files rotate at 10 MiB with five generations. The `winbattery-devlog.exe` viewer tails both logs; closing the viewer does not stop the app or service. It honors the `WINBATTERY_APP_LOG` and `WINBATTERY_SERVICE_LOG` path overrides.

### Troubleshooting cautions

- A timeout, lost connection, or missing read-back does not prove a firmware change failed. Wait for the automatic status update and inspect Settings → Last change before retrying.
- Do not repeatedly press firmware actions after an uncertain result.
- Unknown outcomes are not success. No automatic rollback follows a partial firmware operation.
- If the app reports a protocol mismatch, use matching app and service binaries from the same build.

## Architecture

```text
crates/
  winbattery-core/     charge band, charging classification, policy, conflict, history, diagnostics, IPC types
  winbattery-service/  LocalSystem service, HP WMI provider, BIOS inventory, control loop, named pipe, history, SCM host
  winbattery-app/      GPUI desktop app, Home and Settings, tray, elevation, service staging
```

The app verifies that the named-pipe server is the LocalSystem service before trusting its status. Firmware mutations pass through one serialized service worker with fresh telemetry, capability, and input checks.

## Contributing

Issues and pull requests are welcome at [github.com/Cykeek/WinBattery](https://github.com/Cykeek/WinBattery).

- For bug reports, include your Windows version, app and service versions, steps to reproduce, expected and actual behavior, any displayed error code, and a diagnostics export if possible. Review the export before sharing it.
- Keep pull requests focused. Run formatting, Clippy, and tests for default and all-features configurations before opening a PR.
- Update [ERROR_CODES.md](ERROR_CODES.md) when adding or changing a failure path.
- Include real hardware evidence for hardware claims, and state which cases remain unverified.
