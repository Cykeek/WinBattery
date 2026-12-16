# WinBattery troubleshooting codes

Find the `0xNNN` code shown by WinBattery. Codes identify the observed **cause**, not the button pressed. Uppercase hexadecimal, three digits; assigned values never change meaning or get reused. The sample values in the Figma artwork are not assigned codes.

## Before retrying

- A timeout, lost connection, or missing read-back does **not** prove a change failed. Wait for the automatic status update; inspect **Settings → Last change**. Never repeatedly press a firmware action.
- Acknowledging a notification only dismisses that notification. Offline, conflict, and history conditions remain visible until their cause changes.
- When enforcement is paused or unknown, do not rely on the app's charge limit. Use the laptop's supported BIOS charging controls if needed. Do not disable Windows security, change service-folder permissions, or remove history files to clear an alert.
- Copy error to clipboard copies the code and a safe summary, not raw firmware inventory, paths, device names, or diagnostic contents. Export diagnostics separately if support requests it; review exported data before sharing.

## Catalog

All entries below are **active**. Codes can appear in generic Process Error notifications or persistent status/details. Battery Limit Error uses the same cause code only when failure is established; an uncertain result uses Process Error plus the uncertainty explanation. Service notifications say “not running” only when Windows explicitly reports the service stopped; a lifecycle error alone is not proof. An unanswered service remains “not responding”; an incompatible reply reports its protocol cause. Severity belongs to the condition, not the numeric category.

| Code | Category / observed trigger | Safe next step |
| --- | --- | --- |
| `0x101` | Lifecycle — shipped/installed service image could not be prepared or refreshed | Close WinBattery; verify app and service binaries came from the same trusted release. Relaunch with normal Windows elevation. Preserve the OS error. |
| `0x102` | Lifecycle — service registration/installation failed | Check elevation and security-software reports. Repair using the same release; do not manually relax folder permissions. |
| `0x103` | Lifecycle — Windows refused to start the service | Inspect the displayed Windows error and Windows service status. Correct that cause, then relaunch. |
| `0x104` | Lifecycle — running service could not restart onto the current image | Finish pending service operations; reopen the matching app/service release. Do not assume the old process stopped. |
| `0x201` | Transport — named pipe could not be opened | Wait for the automatic status update; check service status. This alone does not prove the service stopped. |
| `0x202` | Transport — client request deadline elapsed | Wait for the automatic status update and inspect Last change before deciding whether another action is safe. The change may have applied. |
| `0x203` | Transport/security — pipe server was not LocalSystem | Stop interacting with that endpoint. Check the installed service path and trusted release; do not bypass identity verification. |
| `0x204` | Transport/security — pipe server identity could not be verified | Retain the OS error; check service permissions through normal installation/repair. Never trust unverified numbers. |
| `0x205` | Transport — connection/read/write interrupted | Wait for the automatic status update before retrying a mutation; it may already have reached the service. |
| `0x206` | Transport — safe client deadline/watchdog could not be established | Reopen WinBattery; inspect OS resource/security errors. No unbounded request is sent. |
| `0x207` | Transport — worker queue full; this command was not queued | Wait for current operations to finish; wait for the automatic status update before submitting again. |
| `0x208` | Transport — worker unavailable; this command was not queued | Check service status; reopen/repair the matching release if it persists. |
| `0x209` | Transport — worker reply deadline elapsed | Outcome may be unknown. Wait for the automatic status update and inspect Last change; do not automatically repeat firmware actions. |
| `0x20A` | Transport — worker dropped its reply | Wait for the automatic status update and inspect Last change. Do not assume the command was never executed. |
| `0x301` | Protocol — app/service protocol versions differ | Install matching app/service binaries; restart WinBattery. Controls remain disabled. |
| `0x302` | Protocol — invalid response length, JSON, or unexpected response type | Use a matching trusted release; export diagnostics if reachable. Do not trust the response. |
| `0x303` | Protocol — status request returned no snapshot | Wait for the automatic status update; verify matching binaries. Live measurements and writes remain unavailable. |
| `0x304` | Protocol — mutation reply omitted the required outcome | Wait for the automatic status update; inspect Last change. The action may have applied; do not repeat blindly. |
| `0x305` | Protocol — request could not be encoded or exceeded framing limits | Reopen the app and report the action/code. Do not modify pipe data manually. |
| `0x401` | Provider — supported charge-control provider/capability or BIOS WMI interface unavailable before submission | Use supported BIOS controls. Observation/diagnostics may remain available; no cross-vendor firmware writing is attempted. |
| `0x402` | Provider — current firmware/battery reading or fresh BIOS inventory read failed | Wait for the automatic status update after the machine resumes/settles. Enforcement cannot be claimed from cached evidence. |
| `0x403` | Provider — this write requires AC power | Connect the supported AC adapter; wait for the automatic status update. A limit may already have been saved; inspect Last change first. |
| `0x404` | Provider — unexpected firmware reply or BIOS method/parameter/path shape before submission | Keep the error and export diagnostics. Use supported BIOS controls; do not force repeated writes. |
| `0x405` | Provider — telemetry is missing, stale, or future-dated | Wait for the automatic status update; confirm the service is reading again. Unknown is not zero or enforced. |
| `0x501` | Mutation — service settings could not be persisted | Check disk space and normal service access to ProgramData. Do not edit ACLs or delete settings. The requested policy was not committed to storage. |
| `0x502` | Mutation — firmware write outcome uncertain, or later writes blocked by that latch | Wait for the automatic status update and inspect read-back. Only use the existing explicit recovery after reviewing current state; no automatic retries. |
| `0x503` | Mutation — write accepted but charge-mode read-back unavailable | The mode may have changed. Wait for the automatic status update; do not repeat the write automatically. |
| `0x504` | Mutation — policy/degraded state refused the write | Review Charge control and the persistent conflict explanation. A refusal is not a firmware failure. |
| `0x505` | Mutation — fresh telemetry no longer authorizes the change | Wait for the automatic status update; choose the action again only if it still applies to the measured state. |
| `0x506` | Mutation — requested limit outside supported bounds | Select a supported preset in the app. Report unexpected requests; do not edit storage to bypass validation. |
| `0x507` | Mutation — outcome unavailable/unclassified after a change request | Wait for the automatic status update; inspect Last change. Treat the result as unknown, not unsuccessful. |
| `0x601` | Conflict — charge-mode read-back differs from the requested mode | Review the persistent firmware conflict; use supported BIOS charging controls or the explicit reviewed recovery. Two confirmed mismatches latch degraded. |
| `0x602` | Conflict — firmware override confirmed by conflict tracking | WinBattery pauses enforcement. Review BIOS battery features; use BIOS-managed charging if appropriate. No blind retry loop. |
| `0x701` | BIOS — fresh inventory/metadata unavailable | Wait for the automatic status update; controls remain unavailable until current metadata is readable. Do not guess BIOS values. |
| `0x702` | BIOS — edit rejected by current metadata, input limits, stale value, or edit restrictions | Check current BIOS controls; select only a detected battery-related editable value. No write is performed after validation rejection. |
| `0x703` | BIOS — write outcome unconfirmed | Check current BIOS state; do not retry or roll back automatically. |
| `0x704` | BIOS — accepted write could not be read back | The BIOS value may have changed. Check BIOS status and consult vendor restart guidance; no automatic retry. |
| `0x705` | BIOS — read-back does not confirm the requested value | Inspect current BIOS value; a restart may be required. Do not assume success or repeatedly write. |
| `0x801` | History/warning — saved history was modified or a prior seal incident is retained | Review History in Settings. Earlier data is not trusted; preserve quarantined evidence. Acknowledgment does not restore old history. |
| `0x802` | History/warning — existing history/seal cannot be read | Check disk/service access through normal repair. Preserve files; missing history is not a zero measurement. |
| `0x901` | Diagnostics — bundle construction or service-owned export failed | Check disk space and service access; retain the displayed error. Retry export only after correcting the cause. |
| `0xF01` | Internal — unclassified failure or unknown future code | Record the action, app/service versions, time, and code; export diagnostics if possible. A known cause must not be deliberately mapped here. |

## Presentation and evidence

| Template | Exact message | Primary button |
| --- | --- | --- |
| Battery Limit success | Battery Limit is now updated to {measured requested limit}% | Marked as read |
| Battery Limit error | Something went wrong. Battery limit can’t be applied. Error Code {code} | Copy error to clipboard |
| Process success | Your action has been successfully applied | Marked as read |
| Process error | Something went wrong. Error code {code} | Copy error to clipboard |
| Service running | Winbattery Services is running | Marked as read |
| Service stopped | Winbattery Services is not running | Marked as read |

All headings: **Action Status**. Uncertain mutation outcomes retain their safety explanation, not the definitive Battery Limit Error sentence. Saving a policy without writing firmware can complete successfully; it must not claim that firmware was changed. Settings retains persistence, firmware, read-back steps. Polling repeats no toast for unchanged service state. Warning/info conditions keep warning/info styling.

## Source and test ownership

Paths below are relative to the repository root; symbol names are stable lookup anchors.

| Category | Source of classification | Evidence / regression |
| --- | --- | --- |
| Lifecycle | `crates/winbattery-app/src/bootstrap.rs`: `ensure_service` boundaries | bootstrap tests; no live SCM failure injection |
| Transport/protocol | `crates/winbattery-app/src/client.rs`: `request`, `exchange`, `exchange_with_deadline`, `require_protocol`; `crates/winbattery-service/src/pipe.rs`: worker dispatch | private named-pipe deadline/trust tests, queue-full/unavailable tests |
| Provider/mutation/conflict/BIOS | `crates/winbattery-service/src/service.rs`: `tick_control`, `write_firmware`, `set_band`, `set_bios_setting`, `mutation_response`; `crates/winbattery-core/src/ipc.rs`: status diagnostics | `service::tests::diagnostic_causes_survive_mutation_context`, existing no-write/read-back/conflict tests |
| History | `crates/winbattery-core/src/ipc.rs`: status diagnostics from typed record state/incident | existing record seal/quarantine tests; status diagnostic regression |
| Diagnostics | `crates/winbattery-service/src/service.rs`: `Command::Export` | service response mapping; no production filesystem fault injection |
| Catalog/wire | `crates/winbattery-core/src/error_codes.rs`; additive fields in `ipc.rs` | `crates/winbattery-service/tests/error_codes.rs`: uniqueness, exact display/wire, documentation coverage, legacy/future payloads |
| Alerts | `crates/winbattery-app/src/notifications.rs`, `notification_view.rs`, `main.rs` | exact-copy/safety tests; private native fixture verification |

Diagnostics exports carry status codes with measured state and existing redacted context. Raw provider/OS messages remain local details, not clipboard payloads. Do not add device names, secrets, inventory dumps, or arbitrary destination paths to copied errors.

## Change checklist

1. For each new failure path, classify its observed cause **at the source**. Reuse a code only when its meaning matches; never parse message text.
2. Assign an unused `0xNNN` in the category range in `DiagnosticCode`; add a catalog row here with trigger and safe recovery. Reserve `0xAxx`–`0xExx` for future categories, not ad-hoc failures.
3. Choose severity and template independently. Preserve Figma wording/button labels; keep uncertain results honest and persistent conditions authoritative.
4. Add a focused regression proving code propagation and safety. Run `cargo test -p winbattery-core -p winbattery-service -p winbattery-app`, format, strict Clippy, release build, and applicable native checks.
5. Update source/test ownership above when moving code. Deprecate entries explicitly; retain their identifiers and recovery history. New features and resolved issues must update this file in the same change.

Wire compatibility: optional code fields default to `None` for older payloads; unknown future code strings decode as `0xF01`. Existing protocol version remains unchanged because these are additive fields. Unknown code is never grounds to trust an otherwise invalid response.
