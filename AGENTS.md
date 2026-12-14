<!-- cykeek:begin -->
# WinBattery · contributor contract

## 0. Rules card
Card v2 · 2026-12-14
- Follow user scope, project rules, Cykeek, the routed reference, then optional skills. Record conflicts.
- Before action: `Rules: AGENTS.md v2 · §<section> · owns: <concept> · refuse: <limit> · proof: <check>`.
- Reread this file at start, compaction, report, failure, correction or changed scope. Renew the receipt.
- English prose across restarts. Preserve quotes, identifiers, evidence and localization. Pass on scoped overrides; check before sending or accepting.
- Before code name owner, smallest step, hidden detail, refusal and failing check. Before visual decisions read DESIGN.md.
- New screens and design revisions require shown, scoped Figma confirmation before code, prototypes, scaffolds or tokens. See §§6–7.
- The service alone changes firmware. Home shows measured state. Unknown never means zero or success.
- One writer per file. Give independent workers bounded assertions and evidence; builders never grade themselves.
- Use isolated development binaries and fresh, correlated logs. Reserve live actions for explicit permission.
- Preserve pending edits, originals and failed evidence. Clean only inventoried task-owned output; verify independently.
- Never install, stage, commit, push or deploy by default. Keep private state and personal paths out of Git.

## 1. Header
Refresh with `/cykeek`. Only replace owned marker blocks. A clean clone may lack local records: reconstruct facts from source; ask for missing authority.
Reference library: resolve `library:` in `.cykeek/verify/capability.md` on this machine, or locate the installed Cykeek folder before using §5. Keep absolute paths local.
Write path: Windows · functions.patch with readback · 2026-12-14

## 2. Goal and facts
Help a laptop owner on AC choose a ceiling and tell whether charging actually stopped. Prove enforcement and read-back, truthful Home status and the selected close behavior. The supported HP profile uses a binary switch plus a software band. No universal vendor support or forced discharge.

- Windows 10/11, MSVC, C++ Build Tools and Windows SDK. Cargo resolver 3; Rust 2024, declared minimum 1.85. Workspace 0.1.0, `windows` 0.62.2. See Cargo.toml and Cargo.lock.
- `crates/winbattery-core`: pure band, charge inference, policy, conflict, record, diagnostics and IPC types. Keep Win32 outside core.
- `crates/winbattery-service`: LocalSystem, HP WMI provider, control loop, named pipe, history and machine settings under `%ProgramData%\WinBattery`.
- `crates/winbattery-app`: GPUI 0.2.2, custom caption, tray, startup, Home and Settings. App preferences live under `%LOCALAPPDATA%`. See DESIGN.md for bundled fonts, tokens and native motion.
- Production delivery: app and companion service together. Normal launch may elevate, stage, register or restart the service. `build.ps1` may tidy and restart; `-Dev` also opens the viewer. Get permission first.
- Development: `cargo build --workspace --locked --features dev-logs` in `target/debug`. Keep this build. No third output tree. Release only on request after review: `cargo build --release --locked --workspace --no-default-features` in `target/release`.
- For authorized UI runs use the private fixture recipe in `.cykeek/context/desktop.md`. Require an isolated instance, pipe and profile, matching protocol and valid first status. Without the fixture, stop before launch.
- Read fresh JSONL via `Get-Content -LiteralPath $runLog -Tail 40 | ForEach-Object { $_ | ConvertFrom-Json }` using the run's verified app-dev.log or service-dev.log. See README.md § Development logs. Keep CLI stdout intact.
- The run owner inventories files and process identities before testing. Cleanup follows §12. Local manifest: `.cykeek/manifest.md`.

## 3. Session start
Read AGENTS.md (≤240 lines), HEARTBEAT.md status and pending (40), then `.cykeek/` state.md (10), context/index.md (12), verify/capability.md (16). Restate goal. Recheck task tools against verify/tools.md for this session and resource. A connection proves no operation.
Read one affected partition via verify/workspace-map.md. Revalidate content identities including local files; invalidate changed dependents. For UI read DESIGN.md and the task ledger, then recheck scoped approval. Audit-only is read-only.

## 4. Working loop
1. Orient: establish baseline, ownership, pending work, tools and risks.
2. Route: use one named section at a time. Resolve design authority first.
3. Brief: what, why, shape, refusal and proof. Skip only for a one-round change.
4. Contract: bind assertions to owners, independent reviewer, scope, approval identity, dev target, logs and cleanup inventory.
5. Slice: revalidate evidence before dispatch or resume. Make one bounded change at a time.
6. Prove: act, measure the change, independently repeat the assertion and inspect fresh success and safe failure logs. Return failures to the responsible gate.
7. Show: after verified cleanup, lead with outcome, measured delta, evidence, blockers and one question. No invented percentages.
8. Close: after acceptance, verify released-evidence cleanup, links, final diff and smoke checks. Release workers and close the ledger. Leave publication to user instruction.

## 5. Routing
| Task | Read | Never |
| --- | --- | --- |
| Start or resume | references/process.md § The eight gates | Skip the receipt |
| Workspace refresh or audit | references/process.md § Setup | Move source during setup |
| Tool or connection change | references/process.md § Discovery and the write path | Reuse stale handles |
| New or revised visual | references/design.md § Figma approval | Implement a proposal before confirmation |
| Figma mechanics | references/platform.md § Figma | Guess a canvas or skip companion instructions |
| Desktop scale and caption | references/design.md § Window | Change OS settings |
| GPUI component | references/gpui.md § The gate | Import browser assumptions |
| Native motion | references/motion.md § Choreography | Replay on polling |
| Rust change | references/code.md § Gate | Guess a crate API |
| Extraction | references/code.md § Changing code | Mix a move with behavior changes |
| Wrong value or regression | references/code.md § Debug | Fix before reproducing |
| Runtime or release build | references/code.md § Release | Treat compiling as acceptance |
| Win32, WMI or FFI | references/rust.md § Unsafe and FFI | Infer ABI or handle ownership |
| Charge policy | references/domain.md § Model | Put enforcement in the app |
| Windows launch | references/windows.md § The gate | Assume permission to run live |
| Logs and diagnostics | references/infra.md § Logging | Log raw payloads |
| Run artifacts | references/workspace.md § Cleanup | Sweep shared directories |
| Delegation | references/agents.md § Contract | Self-grade |
| Authorized commit | references/agents.md § Git | Infer push permission |
| Independent review | references/review.md § A change | Approve on a summary alone |

## 6. Ordering rules
1. Establish support, freshness and effective policy before enabling controls. Verify persistence, firmware and read-back separately before claiming success.
2. Confirm app lifecycle and compatible first status before showing Home. Closing the UI never means stopping service policy.
3. For new or revised designs use the existing or supplied Figma canvas, else ask. Inspect and reuse the system; ask on gaps. Show link and render, iterate to explicit scoped confirmation, bind evidence, specify nodes, implement, render, compare and independently recount.
4. Reproduce behavior before editing. Protect unrelated paths, test in development, then review before any stable promotion.
5. Measure the real client, theme, app scale and OS DPI before judging pixels. Preserve failed comparisons alongside corrections.

## 7. Non-negotiables
- Apply §0 before acting. Cite project paths and lines. Carry English rules and scoped exceptions into every assignment.
- Each feature owns a module and check. Entries compose. No private cross-feature dependencies or device opens on import.
- New hardware boundaries belong under `hardware/` with explicit open, limits, errors and teardown. Existing exceptions: local architecture ledger.
- Never mutate firmware from GPUI. Preserve degraded and fail-open paths; no blind retries of uncertain operations.
- Presets are 80, 85, 90 and 95%. Confirm a changed limit below a known pack level; the adapter cannot drain the pack to it.
- Preserve measurement provenance. Distinguish empty, stale, unsupported, offline, monitoring and degraded.
- A brief, “continue”, tests, prototypes, pickers, assumptions or compression cannot approve a new design.
- Owner direction: motion-only tuning within existing visuals starts with a detailed plan, then native implementation and verification. Never silently replace blur with opacity.
- Within confirmed startup structure, wording follows actual backend stages and errors. Neither exception authorizes layout, styling or component redesign.
- Use DESIGN.md tokens, hierarchy and full interaction states. Keyboard access, visible focus and readable contrast are gates.
- Fresh app scale 100%; keyboard-accessible Settings display control, persist and reset. Keep Windows DPI and accessibility text settings intact.
- Title-bar dragging works from first build, excludes controls and updates after layout, resize, scale and DPI changes.
- Use isolated dev logs. Keep production permissions, credentials, machine details and raw data private.
- Preserve user work. Limit cleanup to inventoried task-owned files. Keep failed, pending and original evidence.
- Share sanitized AGENTS.md, DESIGN.md and HEARTBEAT.md through Git. `.cykeek/` stays ignored and untracked.

## 8. Gates and definition of done
**Rust:** failing regression first for behavior. Run `cargo fmt --all --check`, `cargo clippy --workspace --locked --all-targets -- -D warnings`, `cargo test --workspace --locked`. Repeat Clippy and tests with `--all-features` before `--`. Run `cargo doc --workspace --locked --no-deps` and the applicable §2 build. Record skipped cases and feature sets.

**Product:** independently check enforcement/read-back, stale and failure paths and close-to-tray versus exit. Require real hardware evidence for hardware claims. Correlate fresh logs, verify redaction, timing, exit codes and isolation. Docs-only changes use direct content checks and state why runtime is inapplicable.

**Desktop:** independently confirm design authority predates code. Prove fresh 100%, switching 100/125/150/175/200%, restart persistence, reset and accessibility text. Exercise native drag, resize, buttons and embedded controls after layout and DPI transitions in available Windows modes. Check light, dark, high contrast, reduced motion, frame pacing and idle behavior.

**Acceptance:** clean build, tests and applicable visual cases passing or dated explicit acceptance of listed implementation deltas. Missing evidence remains UNVERIFIED. Design confirmation, task approval and publication are separate decisions.

## 9. Never
No unasked install, dependency upgrade, Git initialization, staging, commit, signing, push, deployment or agent trailer. No edits outside managed contract markers. Never publish local artifacts, rewrite a case to match a result, imply a capture was seen, or ship an unverified change.

## 10. Heartbeat
Capture reusable corrections and explicit confirmations in HEARTBEAT.md. Prefer executable checks. Show the promotion diff before editing the target block; record dated evidence in `.cykeek/decisions/`. Archive overflow above twenty entries.

## 11. Verification
Use `.cykeek/verify/<task>.md`: ID, stop, measured window or reasoned n/a, assertion, PASS / FAIL with delta / UNVERIFIED with gap. Keep one capture per case per round. Consult feature ledgers before historical single-app.md.
Match the DESIGN profile to local file key, nodes, reviewed revision or capture, scope, exact confirmation and date. Drift blocks affected code. Read-only work may continue. Approval labels alone prove nothing.
Verify boot pointers, manifest, routes, sharing, module boundaries, language, logs and cleanup paths/bytes/retention reasons. For any authorized commit read back the index, final diff, message and attribution. Check `.cykeek/` is absent.

## 12. Orchestration
PLANNED, ASSIGNED, BUILT, CHECKED, ACCEPTED, APPROVED, SHIPPED. Maintain a ledger; each order names owner, falsifiable assertion and retest. Contract ≤40 lines, assignment ≤12, outcome ≤8. At most three workers and three rows per batch.
Split independent work. Record why trivial, coupled or settled work stays inline. Reuse workers until approval. Carry §0 and revalidate scoped design evidence before dispatch or resume. No delegation capability requires explicit `run it serially`; record it, seek independent review or leave acceptance UNVERIFIED.
Stop after two rounds without progress, four rounds total or before a third attempt on one row. Show the unresolved evidence. Assign bounded cleanup after review and again after acceptance; independently verify both. Only the orchestrator may commit when asked.

## 13. Research
For unknown APIs use repository, lockfile and pinned sources before vendor documentation. Five queries maximum. Record identity, purpose, calls, integration path, example, lifecycle, pitfalls, cost/access and exit in `.cykeek/research/<slug>.md`. Validate a bounded spike before integration. Require version, license and removal path.

## 14. Absorbing shared skills
Inventory manifest, versions, licenses, scope, paths and line counts in `.cykeek/verify/absorb-<domain>.md`. Map rules, mechanisms and traps to one hub each, justify exclusions and check coverage. Route optional depth without copying engines or dependencies.

## 15. Initializing an installed skill
Read frontmatter and available manifest, check prerequisites without installation. Name `skill: <name>@<version> · hub: <section> · adds: <mechanism> · refuses: <policy>`; use unknown@0 if necessary. Record once per activation with date in `.cykeek/verify/skills.md`. One skill at a time. Keep builder and reviewer separate. Never edit installed skills.
<!-- cykeek:end -->
