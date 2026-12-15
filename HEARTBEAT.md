<!-- cykeek:begin -->
# WinBattery · decisions and corrections

## Status
Session: 2026-12-14 · Last pulse: 2026-12-14 · Pending: 2 · Promotions this refresh: 0
The owner selected Git-visible contracts. Share sanitized versions of the three root contracts. Local evidence stays in `.cykeek/`. Earlier records are preserved in the private dated archive.
2026-12-14: Owner authorized “run it serially” for this refresh after independent scans failed. Independent acceptance remains UNVERIFIED. Future tasks need their own delegation decision.

## Pending
| Date | Correction | Target | Evidence to retain |
| --- | --- | --- | --- |
| 2026-12-10 | Treat component energy intervals separately. Overlapping channels cannot establish per-app attribution or calibrated device watts. | Service telemetry checks | `energy-meter.md`, channel interval regression |
| 2026-12-12 | Preserve gaps in the discharge baseline across AC and non-discharge intervals. | App Usage checks | `tidy-bugs.md`, discharge regression |
| 2026-12-15 | Action buttons use exactly 8 px radius in Figma and code, never 6 and never more than 8. | Settings actions and overlays | `settings-r3.md`; Figma `252:622` |

## Confirmed constraints
- 2026-12-12: Keep startup structure. Derive operation and failure wording from backend checks. Distinguish failed Ping from unavailable first status. See `startup-copy.md`.
- 2026-12-12: Animate internal measurements on one clock. Keep cards still, values keyed by identity and unknowns empty. See `wake-motion.md`.
- 2026-12-11: Motion-only tuning follows a detailed plan and native verification. Visual redesigns still require scoped confirmation. See AGENTS.md §7.
- 2026-12-11: Explicit unsupported evidence alone triggers the countdown. Keep the frozen heading and report action. See `unsupported-fidelity.md`.
- 2026-12-10: Route confirmations and conditions through the alert stack. Service recovery replaces obsolete errors. See `popup-routing.md`.
- 2026-12-09: App scale is independent of Windows DPI. Stack below the compact threshold. Pointer input hides the keyboard ring without clearing focus. See `window-scale.md` and DESIGN.md §§10–11.
- 2026-12-09: Home cards use title-only footers. Use measured net pack power and real application identities. Center empty App Usage content. See `final-home.md` and `app-usage-empty.md`.
- 2026-12-07: Keep the development logger in debug and the normal build in release. See README.md § Build.

## Promotion policy
Capture reusable corrections immediately, including reverts and repeated nudges. Require explicit confirmation for approvals. Prefer a failing check when practical. Never infer acceptance from silence.
Review when three pending items share a target, on a heartbeat request or at explicit task approval. Show the diff first. Promote inside markers only, recording dated evidence and superseded decisions privately.
Keep at most twenty entries. Archive overflow in `.cykeek/decisions/`. Ledger names above resolve under `.cykeek/verify/`. Keep raw quotes, captures, machine paths and transient task status there.
<!-- cykeek:end -->
