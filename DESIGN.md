<!-- cykeek:begin -->
# WinBattery · native interface

## 0. Design card
Design card v17 · 2026-12-15
Kind: Windows utility. One resizable GPUI window, custom caption and system tray.
Purpose: tell a laptop owner what the battery is doing and whether the chosen limit is enforced.
Action: choose a charge limit. Retry or exit only when startup fails.
First: current startup operation, then charge and limit, then health, usage and history.
Focus: the Battery percentage, fill and limit marker share one scale.
Palette: dark Home tokens, Windows-aware light palette and Settings. Use status colors for meaning.
Type: Stack Sans Headline for headings and labels, Nata Sans for body text, IBM Plex Mono for numerical values only.
Refuse: speculative progress, invented measurements, extra panels and decorative labels.
Sizes: adapt to actual client dimensions and chosen app scale. Stack below 980 app units wide; a wide short client shrinks the card rows.
States: loading, delayed, failure, denied, unsupported, ready, stale, missing, busy, degraded.
Review: independent native checks, measured windows and recorded deltas. See §14.

## 1. Principles
1. **Tell the truth.** Show the measurement, its unit and its limits. A missing reading is never a measured zero.
2. **Keep control separate from reporting.** The service owns enforcement. A saved preference does not prove a firmware write.
3. **Give one decision at a time.** Confirm a new ceiling below the current charge before submitting it.
4. **Keep the frame steady.** Animate values inside cards. Alerts must not shift the grid.
5. **Respect the desktop.** Use native drag, resize and window commands. App zoom leaves Windows settings alone.
6. **Keep recovery reachable.** Preserve keyboard focus, scrolling and actionable failure messages at every scale.

## 2. Reference profiles
This describes the current working tree. All Rust citations below are relative to `crates/winbattery-app/src/`. Source describes implementation; it does not grant approval for new visuals.

| Profile | Reviewed scope | Evidence and limits |
| --- | --- | --- |
| Home · 2026-12-09 | Final five title-only cards. Health 380 at reference density. Normalize App Usage, Charging Speed and Routine to 496:530:530. | `final-home.md`, `app-usage-empty.md`. Keep measured watts, real icons and readable secondary text. Reconfirm any missing exact approval before design work. |
| Unsupported · 2026-12-11 | Frozen 18 px heading, two-line reason, countdown and two actions. | `unsupported-fidelity.md`, `token-sync.md`. Later canvas changes do not silently replace the frozen target. |
| Startup v3 · 2026-12-11 | Four completed checks, unchanged loading view, outlined Retry and red Exit on failure. | `startup-loading.md`, `startup-loading-code.md`. Runtime wording follows the classified backend state per 2026-12-12 correction (`startup-copy.md`). |
| Motion · 2026-12-12 | One internal Home wake, stationary cards, real blur where available. | `wake-motion.md` supersedes card translation. Exact settled parity remains open. |
| Settings · 2026-12-15 | Owner-edited dark Charging master `190:400` at 1920 × 1304. Desktop comparison at 1920 × 1024 with scrolling. | `settings-r3.md` · follow the supplied master. Reference heights: 236 / 208 / 236 / 314. Advanced Settings card (`247:649`) follows Charging sources; BIOS settings card (`193:475`) keeps Battery Limit and Battery Care. Supplied palette retained by owner 2026-12-15; measured contrast accepted as exception. |

Private source bindings: `.cykeek/verify/design-sources.md` and the named ledgers beside it. Match file key, nodes, capture or revision, exact scope, confirmation and date before dispatch and resume. Missing evidence or drift blocks affected visual work. Never reconstruct approval from this table.
For new screens or revisions inspect the supplied canvas and existing system, show the proposed revision in Figma, resolve gaps and obtain explicit confirmation. No starter tokens, code prototype or screenshot approximation. Apply AGENTS.md §7 only within its stated scope.

## 3. Colour
`tokens.rs:1–11` defines opaque dark colors. `main.rs:2010–2021` maps the shared dark Home and Settings palette. Keep the Windows palette separate (`main.rs:81–126`).

| Role | Dark Home | Light base |
| --- | --- | --- |
| Window / card / hover | #1A1A1A / #212121 / #282828 | #F3F3F3 / #FFFFFF / #FFFFFF |
| Border / primary / muted | #2B2B2B / #FFFFFF / #929292 | #00000014 / #1B1B1B / #5D5D5D |
| Accent | #0060CE | system, fallback #0067C0 |

Settings R3 uses the dark Home surfaces and accent. Master section headings (#737373) and secondary readings (#838383) fall below 4.5:1 on the card under the scoped exception in §2. Description text (#929292) meets the target on both #212121 and #2B2B2B. Keep Windows light and high contrast independent. Check hover and press as well as rest.
Limit marker #535353; danger token #DA0000. Unsupported reason #838383 and countdown #737373 are scoped reference choices. The recorded countdown contrast exception does not extend to other text.
Health uses red at 0–20%, amber at 21–80% and blue above, with within-band shading. Pair color with the actual value. Cap the gauge at 37 segments, preserve the reading (`main.rs:2152–2170`).

## 4. Type
`assets.rs::load_fonts` embeds Stack Sans Headline, Nata Sans Regular/Medium and IBM Plex Mono. Use `tokens::FONT_BODY` explicitly for subtitles, descriptions and word-valued readings. Use mono only for numbers with their units, including percentages, durations and versions. Line height 1.2. Preserve Unicode executable names.
Home compact to full: display 30–38, label 11–13, metadata 10–12, chart labels 9–12, footer titles 14–16. Use `Metrics` interpolation and measured wrapping, never a marketing type ramp.
Startup: medium title 18/22, body 13/16, mono elapsed 12/15. Unsupported: 18/22 heading, 13/16 reason with 2% tracking (`tokens.rs:43–68`). Preserve native shaping and optical centering.

## 5. Space and grid
`main.rs:1719–1751,1793–1807`: 10 unit gutters, 6–12 gap, 14–20 card padding, 8–17 body gap, 4–7 footer gap. Budget caption and measured footer before sizing plots. Align content optically rather than rounding every gap to a multiple of four.
`tokens.rs:13–19,27–76`: shared 7/13/17/20/22/40 spacing. Startup column 400, track 4 high, row gap 12. Retry 80 × 44, Exit 69 × 44. Unsupported reason up to 500, buttons 122 and 126 wide, 44 high. Preserve the question and both actions when wrapping.

## 6. Elevation and surfaces
Opaque client, DWM appearance and corner preference (`main.rs:3461–3492,3643–3661`). Keep tone and a 1 px border between panels; no dependence on wallpaper or a Mica effect. Home radius 12–18, all action buttons exactly 8, fully rounded pills. Reserve overlay priority for decisions, errors and unsupported state.

## 7. Motion tokens
`motion.rs:3–25,55–116` owns timing, easing and retargeting. Appearance (0.22,1,0.36,1), fade (0.4,0,0.2,1), reposition (0.25,1,0.5,1). Progress follows a slope-aware curve. No spring preset.
- `startup_loading.rs:7,212–286`: 1200 ms progress follows completed checks. Freeze failures. Prepare handoff at displayed 100%; respect the 100 ms capture budget and release snapshots. Blur reveal 1000 ms.
- One 1800 ms Home clock. Delay/duration in ms: Battery 200/1400, Health 250/1400, details 300/600, usage 350/1100, speed 400/1300, Routine 450/1080. Keep axes, labels, limits and cards still.
- `home_presentation.rs`: stagger usage by 50 ms and days by 45 ms. Key by stable identity, retarget from the painted value over the remaining beat, clear unknown values immediately. No wake replay on polls.
- Notice enter/move/exit 1000/800/600 ms. Reduced motion: immediate values, no stagger or blur capture, 120 ms linear opacity where applicable. Check interruption, resize, theme, scale and idle redraws.

## 8. Iconography
Use the bundled SVG shapes and strokes, including `battery-charging-02.svg` and `laptop-remove.svg`; center the 24 or 34 unit icon in its 74 unit circle. Caption glyphs scale 14–18 within 30–38 buttons (`main.rs:2047–2052,2282–2311`). Check optical alignment at fractional scales.
Reuse `assets.rs:9–27` for health segments and `appicons.rs:49` for measured application identities. Distinguish a missing icon from a missing reading. Tray icon generation stays in `tray_icon.rs`.

## 9. Density modes
`Metrics::grid` reserves a 320 unit sidebar when at least 874 content units remain after gutters; otherwise use the 86 unit rail. Scale the entire card, including labels, marks and targets, with usable height and width. Settings R3 keeps a single stack of cards. Stack the label above its controls when the row cannot fit. Keep every option reachable at 200%.

## 10. Responsive ladder
`main.rs:1731–1798,2015–2035,4150,4296–4310`: use the real client and rendering scale. The initial and minimum window options specify 980 × 560. Below 980 app units wide, stack Home vertically; a wide but short client keeps the two-row grid and shrinks card heights to fit. Keep caption and sidebar fixed. Avoid sideways scrolling, clipped captions and unreachable decisions.
Settings display control is labelled **Interface scale** (`main.rs:1432–1445`, `prefs.rs:19–36`). Default 100%. Support keyboard and pointer selection of 100/125/150/175/200%, persist on restart, reset by selecting 100%. Verify save failure. Preserve OS DPI and accessibility text scaling independently.
Native drag begins in the empty title strip only. Exclude buttons, embedded controls and resize edges. Recheck hit regions after first layout, maximize/restore, resize, scale and DPI changes (`main.rs:1251–1289`, `window_controls.rs:58–165`).
Record real client pixels, app scale, Windows DPI, theme, text scaling, capture method and build identity. Re-measure after changes. Compare compact and reference states at reachable sizes; do not force dimensions to match a screenshot.

## 11. Component contracts
Use `.cykeek/components/index.md` to locate current owners. Historical names such as hero and band card refer to parts of Battery. A separate sidebar service chip is not a requirement.
Before adding a component specify purpose, anatomy, tokens, rest/hover/press/focus/disabled/loading/empty/error states, density, movement, accessibility, misuse, observable checks and open questions. One canonical implementation per family.
Keep keyboard focus visible without shifting layout. Pointer movement, click and wheel hide the keyboard edge without clearing focus (`main.rs:1807–1821,1953–1974`). Test Tab, Enter, Space and pointer paths.

## 12. Composition patterns
- Startup occupies the client before Home. Progress counts completed checks in quarters. A response to Ping alone is insufficient. Distinguish setup denial, failed Ping and missing first status. Freeze the failed attempt; Retry starts a fresh one.
- Home: Health and Battery above App Usage, Charging Speed and Routine. Use title-only footers. A stale reading cannot authorize a write. Unknown watts stay unavailable. Do not connect missing samples or plot isolated points.
- App Usage: center the empty message in the body like Charging Speed. Show estimates as estimates. Routine uses the latest seven days at most; unsealed or empty days are gaps.
- Settings: General · Charging · Service · Diagnostics. At reference size, use 32 horizontal padding, 20 top, 24 bottom, 18 between sections, 44 header, 60 tab band and a shared 2 px rule. Cards: radius 12, padding 20 horizontal / 16 vertical. Section title 14 Medium, 12 below. Rows: 380 label column, 40 gap, flexible control column, 12 vertical padding and 1 px dividers between rows. Title 13 Medium, description 11 Regular with 4 gap. Advanced Settings uses equal flexible columns and 14 px description line height. Align General controls to the start of the column, other values to its end.
- General: Display, Window and WinBattery. Scale uses separate 36-high options with 8 gaps. Tray (default) or Exit affects the app only. Both preferences persist immediately. Charging: Firmware, BIOS settings, Charging sources and Advanced Settings. BIOS settings keeps Battery Limit and Battery Care; Advanced Settings holds one BIOS Authentication row; Authenticate opens a password overlay whose button carries progress, success, rejection and unconfirmed states. It also holds Adaptive Battery Extender and read-only Battery Remaining Time. BIOS edits require service-held authentication when firmware reports a setup password; the password stays in service memory only and is never logged or persisted. Keep service policy separate from actual BIOS inventory, read-back and recovery. Show service startup type only from companion evidence; DiagTrack startup belongs to Diagnostics.
- Segmented controls: 48-high track, 1 border, 5 padding, 2 gap; 36-high rounded segments, 10 vertical / 18 horizontal padding. Fill only the confirmed choice. Telemetry requires fresh Windows read-back of Running + Automatic or Stopped + Disabled. Neither choice is selected on partial, unknown or stale readings. Preserve keyboard activation and visible focus.
- `notifications.rs:4–7`, `notification_view.rs:15–58`: bottom-right stack, up to three visible and sixteen pending, 360–415 wide capped to the client. Typical confirmation 4 s, service error 10 s. Decisions require action. Recovery replaces stale service alerts.
- `unsupported_device.rs:8–58`: only compatible, fresh, explicit unsupported evidence with no provider triggers this screen. Five seconds from display. Report Issue leaves the countdown running. No unsupported inference from silence.

## 13. Content voice
Name the operation, observed result and available action. Use plain language and concrete verbs. Avoid filler subtitles, invented ETAs and diagnostics dumps. `ERROR_CODES.md:61–74` governs action templates. Keep uncertain results distinct from definite failure. Net battery power is not wall input.

## 14. Acceptance checks
Current source contract. No new runtime checks. Prior failures remain open. Existing detailed cases and approvals stay in private ledgers; never transfer a pass across builds. Verify §2 before design code. Task acceptance is separate.

| ID | Stop | Window | Observable assertion | Status |
| --- | --- | --- | --- | --- |
| V-S1 | Startup | fresh measurement due | First valid status precedes Home; failed attempt freezes; Retry and Exit work. | UNVERIFIED |
| V-B1 | Battery | fresh measurement due | Below-pack confirmation, service read-back and stale refusal agree with actual state. | UNVERIFIED |
| V-W2 | First Home, settled | prior main 100%, dark and light | Charging Speed title pixels match the settled reference exactly. | FAIL: one gray pixel per theme, maximum difference 1/255; cause open. |
| TS4 | Unsupported buttons | prior 1920 × 1024, dark 100% | Vertical edges match the frozen reference. | FAIL: ink at y 558–601 instead of 559–600. |
| TS7 | Unsupported screen | prior 1920 × 1024, dark 100% | Native capture matches the frozen reference exactly. | FAIL: 7,479 different pixels. The countdown contrast exception does not waive this. |
| V-D1 | Settings | fresh profile and restart due | All five scales persist, reset to 100% and preserve accessible text. | UNVERIFIED |
| V-D2 | Caption | mixed DPI measurement due | Only empty strip drags; controls and resize edges work after transitions. | UNVERIFIED |
| V-D3 | Compact and expanded | measured light/dark/high contrast due | No clipping; keyboard reaches actions; notice stack preserves layout. | UNVERIFIED |
| V-D4 | Motion | reduced and normal capture due | Values settle without replay, including interrupted transitions. | UNVERIFIED |
| V-D5 | Close | real tray and exit check due | Saved close preference controls the app only. | UNVERIFIED |
<!-- cykeek:end -->
