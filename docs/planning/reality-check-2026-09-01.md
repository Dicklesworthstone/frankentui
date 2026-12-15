# FrankenTUI Reality Check and Bridge Plan (updated 2026-12-14)

## Current assessment: 2026-12-14, post-`bd-hv1k5` / G46 end-to-end reality check (`6b6b5d99`, 201 commits past `v0.11.1`)

### Verdict

Since the 2026-12-10 reality check (`45fe3b43` / epic `bd-hv1k5`), **85 commits** landed on `main` (total **201 commits** past `v0.11.1` / `27144047`, **95 commits** past the Dec 7/8 `frankentui.com/web` deploy `6d7a5e92`). All 14 implementation and companion-test children of `bd-hv1k5` (`.1`–`.13`, `.15`) were closed, plus 6 commits (`f2cc119d..6b6b5d99`) implemented the first local assistive-technology host bridge (`crates/ftui-a11y/src/bridge.rs`, 2,465 LOC) under `bd-g00-root-epic-ewths.13.10`.

**However, a brutally honest, line-by-line audit of all 20 crates, every verification script, every doc/ledger/spec file, and live shipped artifacts at `6b6b5d99` reveals that apparent 98.7% bead completion masks 11 concrete `NO_BEAD` correctness, security, gate-vacuity, observability, widget, and provenance gaps — AND shipped reality has drifted even further behind `main`:**

- **Beads landscape (before `bd-12whz`):** `3,208` total (`3,167` closed, `39` open, `2` `in_progress` [`.6.37`, `.13.10`] = **98.7% closed**, `0` cycles, **32 stale >14 days**). Only `bd-hv1k5` and `bd-hv1k5.14` remained open from the Dec 10 epic.
- **Shipped reality (verified live via `curl` on 2026-12-14):**
  - **crates.io (`ftui` + all 17 library crates) & GitHub Releases:** frozen at **`v0.11.1`** (`2026-11-26`, **201 commits behind `HEAD`**).
  - **`https://frankentui.com/web`:** HTTP 200, `last-modified: Tue, 08 Dec 2026 06:03:54 GMT`, `source_inputs_sha256: 5fdc725e...`, `ftui_showcase_wasm_bg.wasm: 99b5cca9...` (**95 commits behind `HEAD`**).
- **Live verification checks on `6b6b5d99`:**
  - All 7 `make gates` python scripts pass (`reachability`: 467 modules, `ALLOWLISTED=13`, `EXPERIMENTAL=119`, `FEATURE_GATED=48`, `OK=268`, `REEXPORT_ONLY=7`, `TEST_ONLY=12`; `claims`: 167 rows, 109 proven / 56 retracted / 2 pending-code [`V67`, `V70`]; `env-docs`: 89 checks 0 fail; `close-audit`: 0 enforced fail; `baseline-benches`: 0 unresolved; `workflows`: pass; `repo-facts`: 53 markers pass; `render_todo_bead_map --check` & `render_perf_readme --check`: pass).
  - Node `showcase-host.test.mjs`: **11/11 pass**; `cargo test -p ftui-a11y --lib bridge` via RCH (`vmi1227854`): **PASS (`RC=0`)**; `scripts/vision_scorecard.py --skip-cargo-sweeps`: **correctly failed closed (`status: stale_binary`, 1 pass / 6 fail)** against stale Dec 7 / Dec 11 `target/debug/` binaries; `scripts/release_preflight.sh v0.11.1 --strict`: **13/14 pass, 1 fail** (`ci_green_on_commit`: missing DSR receipt on `HEAD`).
  - **HOWEVER — live failures & hidden rot:**
    - **23 of 85 commits since 2026-12-10** explicitly declare tests were not run — including ALL 6 G46 a11y-bridge commits (`f2cc119d..6b6b5d99`), `policy_config.rs` (`a684964b`, `a2d708ff`), and the `fuzz_render_thread_ops.rs` rewrite (`1edd16a1`).
    - **`python3 -B scripts/check_module_reachability.py --self-test` CRASHES (`AssertionError` at `:1074`)** — never caught because neither `Makefile` nor `.config/dsr-quality.yaml` runs it.
    - **Whole-tree `rustfmt --edition 2024 --check` FAILS** on `crates/ftui-runtime/src/sos_barrier_coeffs.rs` (lines 29–53), `crates/ftui-render/tests/repro/grapheme_double_free.rs`, and crashes with **`error[E0762]`** on `crates/ftui-core/tests/repro/parser_swallow.rs:11`.
    - **Infra status:** `dsr status` reports `Overall: degraded`, `Signing: Keypair not configured`, all 3 hosts (`trj`, `mmini`, `wlap`) cached `error`; `rch status` has 11/12 workers online (`wsurf` offline) with `allow_local_fallback = false`, and remote tests hit `RCH-E330` disk-budget admission on `hz4` and `RCH_SYNC_LIVE_CHECKOUT_REFUSED` on `ovh-a` (`ftui-runtime` `RC=103`, `ftui-demo-showcase` `RC=120`; `policy_config`/clippy queued 14m+ with zero output).

### The Five Reality-Check Questions (at `6b6b5d99`, 2026-12-14)

1. **What specifically IS working right now?**
   - The core rendering engine (`Cell`, scissor/opacity `Buffer`, sparse `reset_for_frame_against`, certified `BufferDiff`, Bayesian `DiffStrategySelector`, DP `Presenter`, DEC 2026 sync brackets, `FrameArena`), core Elm runtime (`Program`, `Cmd`, `Subscription`, `ProcessSubscription`, `ResizeCoalescer`, `InputFairnessGuard`, `ConformalPredictor`, `RenderBudget`), inline scrollback (`OverlayRedraw` + `ScrollRegion`), `InputParser`/`KeyMap`/`GestureRecognizer`, `PaneTree`, `CachedWidget` hit/a11y/cursor replay, `FenwickTree64` unification, UAX #9 visual-order BiDi editing, 45 showcase screens, `ftui-web` `StepProgram` + `showcase-host.js` (11/11 Node tests pass), `ftui-a11y::bridge` unit tests (`RC=0`), `doctor_frankentui` 20 real core modules, and `vision_scorecard.py`'s fail-closed `stale_binary` detection.
2. **What is NOT working, half-wired, broken, or drifted?**
   - **23 untested post-Dec-10 commits, `rustfmt` / `tests/repro/` parse error `E0762`, stale local binaries, and `PolicyConfig` validation bugs** (`lambda` outside `[0.05, 2.0]` silently clamped on frame 1, `fallback_budget_us = 1e300` saturating to 584k years, 0 windows / inverted BOCPD / non-positive VOI priors unvalidated, `policy-config` missing on `ftui` facade) (`Gap #1`).
   - **G46 local `A11yBridgeHost` critical protocol, security, concurrency, live-showcase & WASM defects:** `BoundedOutboundQueue::push` (`bridge.rs:341-354`) evicts `urgent: true` packets (`hello`/`tree_snapshot`/assertive) for polite frames (`C1`); Unix socket `bind`-to-`chmod` TOCTOU + symlink-following `set_permissions` + never-unlinked socket -> permanent `EADDRINUSE` on restart (`C2`); live `ftui-demo-showcase/src/main.rs:195-202` stays on `max_mirror_nodes = 128` while `6b6b5d99` raised only the unit test (`app.rs:12801`) to `512` — truncating `Toggle Help`/`Toggle Command Palette` from live `--a11y-bridge-socket` snapshots + catch-22 A11y panel button (`M1`); worker single-client starvation / 200Hz busy-poll / `MAX_LINES_PER_TICK` byte-loop bypass / double-lock TOCTOU (`M2`); `HeadlessEventSource::poll_event` 100% CPU busy-spin (`M3`); zero `StepProgram` `InProcess` bridge integration despite docs advertising WASM support (`M4`); dropped `RequestSnapshot.request_id` & stale 32-action batch validation (`m2`) (`Gap #2`).
   - **Cross-backend terminal lifecycle & one-writer races:** `TtyBackend::open` lacks session exclusivity (separate automaton from `TerminalSession`) and leaves `TTY_SESSION_LIFECYCLE = Inactive` while raw mode + signal thread are live (`C3`); `TerminalSession::new` startup signal race strands terminal in raw mode + alt screen (`C4`); late signal during `Program::shutdown_once()` fires unacknowledged `std::process::exit(128+sig)` + permanent zombie `ftui-tty-term-signal` thread breaks post-TUI signals (`C5`); `SIGTSTP` + pending termination signal leaves `self.running = true` so `poll()`/`Cmd::Log`/resize scribble over suspended foreground shell (`C6`); Mode B `send_best_effort` blocking channel deadlock + dropped worker errors + cursor drop in `present_ui` (`M5`); unpaired `\x1b[?1049l` in inline mode + `caps_probe` DECOM (`?6h`) leak & `Instant + timeout` panic (`M6`); `StdioCapture` unwired wakeup hook (62.5Hz idle poll) + drain chunk loss (`M7`) (`Gap #3`).
   - **Broken truth gates, missing `check_e2e_registry.py`, active GitHub Actions triggers & Rule-1 temp deletions:** `check_module_reachability.py --self-test` crashes (`:1074`) and lets 7 dead `TEST_ONLY` research modules (7,098 LOC) pass silently; `scripts/check_e2e_registry.py` was silently dropped from `bd-hv1k5.5`/`.6` leaving 39/79 (49.4%) E2E scripts unregistered and `run_all.sh:181` dropping `CARGO_PREFIX`; all 4 `.github/workflows/*.yml` still enable automatic `push`/`pull_request`/`schedule` triggers while `check_workflows.py` never parses YAML or checks `on:`; 5 proof loopholes in `check_readme_claims.py` (including `path:x; manual:2020-01-01:y` bypassing expiry forever); `check_close_evidence.py` ignores `.beads/policy.yaml` drift; `check_baseline_benches.py` never checks `.beads/issues.jsonl`; 11 live scripts still call `TemporaryDirectory`/`unlink`/`rm -f` (`Gap #4`).
   - **Hollow DSR, preflight, scorecard & RCH shim v9 gates:** `frankentui-full-gates`/`frankentui-all-features` never run workspace doctests (`cargo nextest` skips doctests); `frankentui-vision-scorecard` runs `--skip-cargo-sweeps` with no build step; `Makefile` binds `build`/`check`/`test`/`clippy` to online `sync-refs`; 5 `release_preflight.sh` bypasses (`--selftest` synthetic-only `consumer_smoke`, stale/empty `perf_gate`, `PREFLIGHT_CI_STATUS_OVERRIDE`/`PREFLIGHT_CRATESIO_FIXTURE` honored under `--strict`, hollow DSR receipt acceptance, bare `--allow-dirty` `cargo package`); grep-theater in `release_preflight_test.sh:387-416`; 3 broken entries in `docs/release-checklist.md`; spoofable `mtime` freshness + fork-after-threads hazard in `vision_scorecard.py`; 52+ scripts missing RCH shim v9 self-probe (`Gap #5`).
   - **20 of 24 builtin Prometheus `METRICS` permanently `0`** (only 4 wired: `RenderFramesTotal`, `RenderFrameDurationUs`, `TerminalActive`, `TraceCompatFailuresTotal`; `DegradationLevel` help omits `5=SkipFrame`; experimental-only metrics exported as `0` in default builds) (`Gap #6`).
   - **Live `AppModel` global `Tab`/`BackTab` hijack & widget/extras/GPU invariant bugs:** `app.rs:2960,2984` hijacks `Tab`/`BackTab` before active screens, breaking `DragDropDemo` mode cycling and `WidgetGallery` `Dialog` focus cycling in the live app; `ErrorBoundary` wipes cells on `SkipFrame`; `Backdrop::render` ignores `DegradationLevel` with `quality_override`; 0 production callers for `MarkdownRenderer`/`DoomEngine`/`QuakeEngine` `render_with_degradation`; `ModalEasing::Back` overshoot clamped away; remaining `get_mut`/`set_raw` wide-char/opacity bypasses (`command_palette/mod.rs`, `ftui-extras/src/help/{tooltip,spotlight}.rs`, `text_effects.rs`); `CachedWidget` replays signals on empty clip; `gpu.rs:149` panics on poisoned mutex instead of CPU fallback; missing `markdown_rich_text`/`mermaid_mega_showcase` a11y nodes; `DragDropDemo` drops source item on `Rejected` drop (`Gap #7`).
   - **Unicode search & CLDR-45 i18n/widget localization holes:** `shakespeare.rs` & `virtualized_search.rs` bypass `ftui-text::normalization`; `ftui-i18n` `DATA_AR` defaults to ASCII separators, ignores 3-digit UN M.49 regions (`es-419`), maps `pt-PT` to `PluralRule::French`, `I18nDemo` exercises 0 regional/Arabic-native/standalone/`Many` cases, and 6 core widgets hardcode English strings (`Gap #8`).
   - **Performance provenance & gate holes:** 6 hardcoded `p50`/throughput literals in `scripts/render_perf_readme.py:122-127`; `perf_regression_gate.sh:681-705` downgrades Tier-2 regressions to `WARN` + exit `0` on wide CI; `scripts/perf_gate_e2e.sh` reuses stale `presenter_bench.txt` and never injects byte/alloc breaches; heterogeneous 7-worker Dec 11 baseline; `README.md:3415` & `claims-ledger.md` `N16` contradict `README.md:1644,2718-2719` (`Gap #9`).
   - **Doc, claims-ledger, spec & safety-attribute drift:** 7-way `doctor_frankentui` count contradiction (`23`/`101` + `intent_inference` core vs actual `20`/`94`/`10`); 8 major post-Oct-2026 features absent from `docs/claims-ledger.md` + weak `V51`/`C21` proofs + 59 drifted `C`/`V` anchors; `README:248` e-graph & `:2962` a11y bridge omission; `AGENTS:197` false pedantic/nursery claim; inverted `docs/mermaid-coverage-gap-ledger.md`; broken links in `docs/one-writer-rule.md:262` & `docs/WINDOWS.md:150`; stale `telemetry-events.md` & `state-machines.md`; disabled `ci.yml` reference in `crates/ftui-web/src/release_readiness.rs:450,583`; unnecessary `#![cfg_attr(not(test), forbid(unsafe_code))]` in `crates/ftui-core/src/lib.rs:2-3` (0 `unsafe` blocks exist in `ftui-core/src/`) and `#![allow(unsafe_code)]` in `standalone_isolation.rs:1` (`Gap #10`).
   - **Experimental `doctor_frankentui` broken repros, 7 dead `TEST_ONLY` research modules & 9 assertion-free fuzz targets:** 16 experimental `doctor_frankentui` modules (40 sites) omit `--features experimental`; 7 dead `TEST_ONLY` research modules (7,098 LOC) escape reachability; 9 of 20 active fuzz targets have 0 invariant assertions, `fuzz_render_thread_ops.rs` was rewritten after the Dec 11 fuzz campaign, and `fuzz_campaign_e2e.sh` omits `--locked` (`Gap #11`).
3. **What is blocking us from getting there?**
   - **Zero external blockers for ALL 11 gaps (`bd-12whz.1`..`.17`):** Every code, gate, widget, i18n, doc, and fuzz fix is executable on a healthy Rust build host (with RCH disk-budget / native DSR host stability tracked under `.6.23`/`.6.37`).
   - **External / host / owner-bounded (already tracked):** DSR native host repair & signing keypair (`.6.23`, `.6.24`, `.6.37`), native Windows (`wlap`, `.6.5`/`.6.6`/`.36.*`), native macOS (`mmini`, `.6.17.*`/`.6.18`), live `zellij` (`bd-271h1`/`bd-e6bdy`), manual OS screen-reader verification on one named AT host (`.13.11`, now explicitly blocked by `bd-12whz.3`), owner authorization for crates.io `--publish`, DSR GitHub Release `v0.12.0`, and `frankentui.com/web` redeploy (`bd-hv1k5.14`, now explicitly blocked by `bd-12whz.16`), and owner decisions (`.49.3`, `bd-qicyr`, `bd-gqit2`, `bd-5h57k`).
4. **If we implemented all 41 existing open/in-progress beads, would we close the gap completely?**
   - **NO.** Completing all 41 existing open/in-progress beads would still leave **ALL 11 newly discovered gaps (Gaps #1–#11)** completely unfixed — `BoundedOutboundQueue::push` would still evict `hello`/`tree_snapshot` for polite frames, Unix AT sockets would still leak `EADDRINUSE` and lack peer-UID authentication, live `--a11y-bridge-socket` would still truncate its own status bar at 128 nodes, `TtyBackend::open` and `TerminalSession::new` would still have cross-backend exclusivity and startup/teardown/suspend signal races, `check_module_reachability.py --self-test` would still crash, 39/79 E2E scripts would stay unregistered, all 4 `.github/workflows/*.yml` would keep automatic triggers, `release_preflight.sh --strict` would still honor bypass env vars and hollow DSR receipts, workspace doctests would still never run in DSR, 20/24 Prometheus `METRICS` would stay `0`, live `AppModel` `Tab` would still break `DragDropDemo` and `WidgetGallery` dialogs, `render_perf_readme.py` would still hardcode 6 `p50` literals, and 9/20 fuzz targets would still carry zero invariant assertions.
5. **What goals from the vision had ZERO bead coverage (`NO_BEAD`) before this pass?**
   - **All 11 gaps above (Gaps #1 through #11)** had zero bead coverage and are now operationalized under parent epic **`bd-12whz`** into **17 self-contained, dependency-wired child beads** (`bd-12whz.1`..`bd-12whz.17`: 12 implementation beads, 4 dedicated companion verification/test suites, and 1 cross-cutting release-readiness gate blocking `bd-hv1k5.14`, with `bd-12whz.3` also blocking `bd-g00-root-epic-ewths.13.11`).

### Gap Analysis Summary & Ambition-Escalated Bridge Plan (2026-12-14, 3 Ambition Rounds + 5 Plan-Space Refinement Rounds)

**Parent Epic:** `bd-12whz` (`P0`, label `reality-check-2026-12-14`, 17 children, `0` dependency cycles verified via `br dep cycles`, `0` priority inversions, `0` broken file paths).

| Gap | Vision Pillar(s) | Status (2026-12-14) | Severity | Pre-Audit Coverage | Bead ID(s) (Impl + Test) | Bridge Architecture (Ambition-Escalated) |
|---|---|---|---|---|---|---|
| **Gap #1** | V70, DoD §5, G13 (`policy_config`) | `REGRESSED` / `UNPROVEN` | **Critical** | `NO_BEAD` | `bd-12whz.1` (P0) | Verify all 23 untested post-Dec-10 commits (`check`/`clippy`/`doc`/`test --doc`/nextest + targeted experimental & a11y suites), fix `sos_barrier_coeffs.rs` & `tests/repro/` rustfmt/E0762 syntax hygiene (Rule 1 compliant), harden `PolicyConfig` validation (`lambda` range, finite `fallback_budget_us <= 60s`, positive windows/priors, BOCPD bounds) + `ftui` `policy-config = ["runtime", "ftui-runtime/policy-config"]`, and rebuild fresh local binaries for `vision_scorecard.py`. |
| **Gap #2** | V46, G46 (local AT bridge), DoD §1/§3/§4 | `PARTIAL` / `WRONG_APPROACH` | **Critical** | `NO_BEAD` (defects inside `.13.10`) | `bd-12whz.2` (P0), test `bd-12whz.3` (P0 -> blocks `.13.11`) | Strict two-class priority conservation (`!urgent` NEVER evicts `urgent`, single-lock `bridge_dropped_count`), symlink-rejecting Unix socket with kernel `SO_PEERCRED`/`getpeereid` peer-UID auth + `(dev, ino)`-guarded IPC socket teardown + `nix::poll::poll` self-pipe worker (0 idle wakeups) + byte-loop `MAX_LINES_PER_TICK` + bounded `client_busy` rejection for 2nd client, `request_id` echo + unified `nodes`/`mirror` + mid-batch re-render on state mutation, non-busy-spinning `HeadlessEventSource`, live `main.rs` `max_mirror_nodes = 512` + `chrome.rs` unconditional A11y button + `Dismiss`/`Focus` wiring, and real `ftui-web::StepProgram` `InProcess` bridge (`wasm32`-clean). |
| **Gap #3** | V01, V03, V04, R1, R7 (One-writer & RAII teardown) | `PARTIAL` | **Critical** | `NO_BEAD` | `bd-12whz.4` (P0), test `bd-12whz.5` (P0) | Merge `TtyBackend` + `TerminalSession` into one process-wide `GLOBAL_SESSION_LIFECYCLE` (`Inactive -> Entering -> Active <-> Suspended -> TearingDown -> TornDown`) + `ACTIVE_TERMINAL_MODES` bitmask in `ftui-core::session_teardown` (zero new inter-crate deps, exhaustive finite-state model checker in `.5`), add `EXPLICIT_TEARDOWN_STARTED` + `signal_hook::low_level::emulate_default_handler` post-drop disposition + immediate `running = false` on `SIGTSTP`+signal, suppress unpaired `?1049l` in inline mode, restore DECOM `?6l` + `checked_add` + Unix `poll(2)` in `caps_probe`, make Mode B `send_best_effort` non-blocking + cursor-preserving, and wire `StdioCapture` wakeup hook + lossless retry buffer. |
| **Gap #4** | V70, G04/G06/G37, Rule 1, DSR-only | `WRONG_APPROACH` / `REGRESSED` | **Critical** | `NO_BEAD` (`check_e2e_registry.py` dropped from `.5`/`.6`) | `bd-12whz.6` (P0, after `.14` & `.17`), test `bd-12whz.8` (P0) | Repair `check_module_reachability.py --self-test` + fail closed on un-allowlisted `TEST_ONLY` via `docs/test-only-infra-allowlist.txt` + fix `examples/`/`self::`/README-prose leaks; build missing `scripts/check_e2e_registry.py` + `docs/e2e-registry-allowlist.txt` + `run_all.sh` fix (`make gates` -> 8 checks); neutralize automatic `on:` triggers across all 4 `.github/workflows/*.yml` and parse real YAML across all 18 DSR tools in `check_workflows.py`; close all 5 `check_readme_claims.py` loopholes + Prometheus `--telemetry-literals`; fail closed on `.beads/policy.yaml` drift in `check_close_evidence.py` and bead status in `check_baseline_benches.py`; eliminate Rule-1 `TemporaryDirectory`/`rm -f`/`unlink` deletions across 11 live scripts + `python3 -B` in `Makefile`. |
| **Gap #5** | V05, V08, V66, V70, G04/G42 (DSR/release/scorecard) | `WRONG_APPROACH` | **Critical** | `NO_BEAD` | `bd-12whz.7` (P0, after `.1`), test `bd-12whz.8` (P0) | Create canonical `scripts/ci/rch_cargo_env.sh` (toolchain pin + RCH shim v9 self-probe + `CARGO_BUILD_FINGERPRINT=content` + `-Zchecksum-freshness`) sourced across release/E2E/perf/fuzz scripts; add `cargo test --doc --workspace --locked` to `frankentui-full-gates` & `frankentui-all-features`; add binary build step to `frankentui-vision-scorecard`; decouple `Makefile` `sync-refs`; close all 5 `release_preflight.sh --strict` bypasses (override env vars, hollow DSR receipt, stale/empty perf report, `--allow-dirty` `cargo package`, synthetic-only `consumer_smoke`) + fix `docs/release-checklist.md`; upgrade `vision_scorecard.py` to SHA/build-provenance freshness & fork-safe PTY runner; replace `release_preflight_test.sh:387-416` grep-theater with real subprocess mutation tests in `.8`. |
| **Gap #6** | V36, G26 (Prometheus `METRICS`) | `HOLLOW_INSTRUMENTATION` | **Critical** | `NO_BEAD` | `bd-12whz.9` (P1), test `bd-12whz.12` (P1) | Instrument all production-backed builtin `METRICS` across Mode A & Mode B with lock-free `Ordering::Relaxed` atomics (`< 15 ns/frame` paired-bench verified, respecting crate layering via `InputParser` counters / `ftui-render` diff stats / `ftui-widgets` animation hooks), fix `DegradationLevel` help text (`0=Full..5=SkipFrame`), gate experimental-only metrics (`slo`/`ivm`/`eprocess_throttle`) behind `#[cfg(feature = "experimental")]` (with real experimental call sites), and sync `docs/spec/telemetry-events.md` §3.5. |
| **Gap #7** | V01, V07, V12, V15, V18, V39, V51 (Showcase & widgets) | `PARTIAL` / `INVARIANT_VIOLATION` | **Major** | `NO_BEAD` | `bd-12whz.10` (P1), test `bd-12whz.12` (P1) | Add screen-priority `Tab`/`BackTab` arbitration in `AppModel` (unbreaking live `DragDropDemo` & `WidgetGallery` `Dialog`), enforce `SkipFrame`/degradation in `ErrorBoundary`, `Backdrop` (even with `quality_override`), `NotificationStack`, `MermaidRenderer`, and live `markdown_rich_text`/`visual_effects` (`DoomEngine`/`QuakeEngine`)/`quake`, fix `ModalEasing::Back` pre-easing time clamping & `ftui-core::animation` docstring, replace remaining `get_mut`/`set_raw` wide-char/opacity bypasses (`command_palette/mod.rs`, `ftui-extras/src/help/{tooltip,spotlight}.rs`, `text_effects.rs`), gate `CachedWidget` empty-clip signal replay, fall back to CPU on poisoned GPU mutex (`gpu.rs:149`), wire markdown/mermaid a11y nodes, and fix `DragDropDemo` rejected-drop item loss. |
| **Gap #8** | V19, V52, V54 (Unicode search & i18n) | `PARTIAL` | **Major** | `NO_BEAD` | `bd-12whz.11` (P1), test `bd-12whz.12` (P1) | Wire `ftui-text::normalization` (with grapheme-accurate highlight mapping) into `shakespeare.rs` & `virtualized_search.rs`; fix `ftui-i18n` UN M.49 3-digit region parsing (`es-419`), CLDR-45 `pt-PT` vs `pt-BR` plurals, and `DATA_AR` Arabic-Indic native separators (`٫`/`٬`) + upgrade `I18nDemo`; add opt-in `*Labels` localization structs to 6 widgets (`Paginator`, `KeyboardDrag`, `FilePicker`, `JsonView`, `LogViewer`, `ErrorBoundary`) preserving zero-`ftui-i18n` `standalone_isolation`. |
| **Gap #9** | V33, V43, V44, N16 (Perf provenance & gate) | `DRIFT_CONTRADICTION` / `PROVENANCE_GAP` | **Major** | `NO_BEAD` | `bd-12whz.13` (P1, after `.7`) | Eliminate all 6 hardcoded `p50`/throughput literals in `scripts/render_perf_readme.py:122-127` (read from structured paired baseline JSON), fix `perf_regression_gate.sh:681-705` wide-CI Tier-2 `WARN` bypass + `budget_expr` validation + `rch_cargo_env.sh`, isolate `scripts/perf_gate_e2e.sh` runs + add byte/alloc regression injection, recapture a clean single-host `opt-level=3` baseline, and sync `README.md:1644,2678-2722,3415` + `docs/claims-ledger.md` `N16`. |
| **Gap #10** | V67, V70, DoD §4 (Doc/ledger/spec/unsafe truth) | `DRIFT_CONTRADICTION` | **Major** | `NO_BEAD` | `bd-12whz.14` (P0, after `.1`, blocks `.6`) | Add `doctor_frankentui` module/test counters to `scripts/repo_facts.py` fixing all 7 drifted locations (`20`/`94`/`10` + `intent_inference` experimental); add honest claims-ledger rows `N21`–`N28` (strict proof-class discipline: `pending-code` until `.3`/`.5`/`.12` pass, promoted in `.16`) + strengthen `V51`/`C21` + reconcile 59 `C`/`V` anchors; fix `README:248,399-429,2962`, `AGENTS:197`, `docs/mermaid-coverage-gap-ledger.md`, `docs/risk-register.md:21`, broken links (`one-writer-rule.md:262`, `WINDOWS.md:150`), `telemetry-events.md` & `state-machines.md`, `ftui-web/src/release_readiness.rs:450,583` (`ci.yml` -> DSR); restore unconditional `#![forbid(unsafe_code)]` in `ftui-core/src/lib.rs:2-3` and remove `#![allow(unsafe_code)]` in `standalone_isolation.rs:1`. |
| **Gap #11** | V30, V47, V68 (Experimental hygiene & fuzzing) | `PARTIAL` / `UNPROVEN` | **Major** | `NO_BEAD` | `bd-12whz.17` (P0 -> blocks `.6`), `bd-12whz.15` (P1, after `.4` & `.7`) | Split into two clean beads: **`.17` (P0)** quarantines all 7 dead `TEST_ONLY` research modules (7,098 LOC) behind existing `experimental` features + gates all 10 dependent tests/benches (`layout_bench.rs`, `trybuild` `compile_fail/*.rs`, etc.) so `bd-12whz.6` keeps `main` green; **`.15` (P1)** fixes 40 broken experimental CLI repro commands across 16 `doctor_frankentui` modules (+ synthetic disclaimers), adds semantic invariant assertions to all 9 assertion-free fuzz targets (including Mode A vs B differential fuzzing in `fuzz_render_thread_ops.rs`), enforces `--locked` + `rch_cargo_env.sh` in `fuzz_campaign_e2e.sh`, and re-runs the fuzz campaign. |
| **Gate** | All pillars + Shipped Reality (`v0.12.0` + web) | `BLOCKING_RELEASE` | **Critical** | `bd-hv1k5.14` (now blocked by `.16`) | `bd-12whz.16` (P1 -> blocks `bd-hv1k5.14`) | Final cross-cutting signoff on one pinned `HEAD` SHA: all 8 `make gates` + self-tests + Rule-1 purity, whole-tree `rustfmt`, `--all-features` check/clippy/rustdoc, workspace doctests, native DSR receipt (`CARGO_BUILD_FINGERPRINT=content`), all companion test suites (`.3`/`.5`/`.8`/`.12`), WASM build + browser pixel smoke, single-host perf gate, `--locked` 20-target fuzz campaign, `N21`–`N28` ledger promotion, and zero-bypass `release_preflight.sh v0.12.0 --strict --verify-package`. |

### Plan-Space Refinement Convergence Log (5 Rounds on `bd-12whz.1`..`.17`)
- **Round 1 (Architecture, Linux Kernel Security & Mid-Flight Gate Ordering):** Caught two mid-flight red-`main` traps if `bd-12whz.6` tightened reachability/claims before tree fixes landed -> split 7-module `TEST_ONLY` quarantine into P0 prerequisite `bd-12whz.17` and promoted `bd-12whz.14` to P0 ahead of `bd-12whz.6`; replaced Linux-unreliable `fchmod` on `AF_UNIX` with kernel `SO_PEERCRED`/`getpeereid` peer-UID verification via Unix-only `nix` (`#![forbid(unsafe_code)]`, zero `wasm32` impact); fixed `ftui-core` Unix `nix` poll dep for `caps_probe`; fixed mutually-exclusive argparse flags on `check_readme_claims.py` and added Prometheus metric sync.
- **Round 2 (Manifests, File Paths & Exact Counts):** Caught 4 wrong file paths (`ftui-extras/src/help/{tooltip,spotlight}.rs`, `screens/{visual_effects,quake}.rs`, `ftui-i18n/src/format/{data,number}.rs`), corrected `.config/dsr-quality.yaml` tool count (`14 -> 18`), enumerated all 10 test/bench targets importing the 7 `TEST_ONLY` modules (including `layout_bench.rs` and `trybuild` `compile_fail/*.rs`), aligned `ftui` `policy-config = ["runtime", "ftui-runtime/policy-config"]` with existing runtime features, and decoupled `.9`/`.10` parallelism.
- **Round 3 (Cross-Bead Dependencies, `Makefile` & Proof-Class Honesty):** Caught `scripts/repo_facts.py` filename (vs `check_repo_facts.py`), wired `.13 -> .7` and `.15 -> {.4, .7}` (shared `rch_cargo_env.sh` + Mode B differential fuzzing after `.4`), added explicit `pending-code -> proven` discipline for `N21`–`N28` across `.14` and `.16` to prevent proof-class inflation, and added `Makefile` `python3 -B` + 8-gate table sync.
- **Round 4 (Automated Path Check, No File Proliferation & Priority Inversion):** Automated regex path check caught `scripts/perf_gate_e2e.sh` (vs `tests/e2e/scripts/perf_gate_e2e.sh`) and existing test suites (`widget_invariants_matrix.rs`, `lifecycle_contract.rs`, `render_thread_parity.rs`, `stdio_capture_e2e.rs`, `global_shortcuts_e2e.rs`, `drag_drop_e2e.rs`, `backdrop_e2e.rs`, `i18n_e2e.rs`, `virtualized_search_e2e.rs`) so `.5`/`.12` extend existing files in-place; promoted `.15` `P2 -> P1` eliminating `P1 -> P2` priority inversion into `.16`; synced `epic.md` exact counts (`4/24` wired metrics, `40` `doctor_frankentui` sites, 17 children).
- **Round 5 (Convergence Verification):** Automated path verifier (`0` typo'd paths; all 13 non-existent paths are genuinely new artifacts), `br dep cycles` (`0` cycles), priority-inversion audit (`[]`), description completeness (`4,163–11,908` chars per child), and `bv --robot-triage` ranking verified cleanly with **zero changes needed**.

---

## Current assessment: 2026-12-10, post-v0.11.1 end-to-end reality check (`2d65d984`, 115 commits past `v0.11.1`)

### Verdict

Since `v0.11.1` (`27144047`, 2026-11-26) and the Wave 4 update (`2026-11-27`), **115 commits** (+47,659 / -7,357 lines across 309 files) landed on `main`: Mode B `RenderThreadPresenter`, `StdioCapture`, UAX #9 visual-order BiDi editing, 11+ newly accessible widgets, `CachedWidget` hit/a11y/cursor replay, `FenwickTree64` unification (shrinking `docs/module-reachability-allowlist.txt` to **13** entries), Doom/Quake engine overhauls, WASM a11y/locale/gesture parity, and dozens of fresh-eyes correctness/security fixes.

**However, a brutally honest end-to-end code, gate, and shipped-reality audit across all 20 crates at `2d65d984` exposes a sharp split between *apparent* health and *actual* ground truth:**

- **Beads landscape (before new beads):** `3,152` closed / `37` open / `1` `in_progress` (`.6.37`, idle 46.2 days) = **98.8% closed**, `0` cycles, **35 of 38 non-closed items stale >14 days**. `docs/main-todo-bead-map.md` shows `86/87` `[x]` and `1` `[~]`, making 37 of 38 open beads invisible.
- **Claims ledger (`docs/claims-ledger.md`):** `167` rows (`109` proven, `56` retracted, `2` pending-code: `V67` Windows, `V70` mandatory DSR gates). `make gates` passes 7/7 today and will **not** fail on `2026-12-18` (all 13 `manual:2026-09-19` rows are `retracted`, not `proven`), **but** the checker has major vacuity holes (see Gap #4).
- **Live check failures & unverified code on `main`:**
  - `cargo fmt --all --check`: **FAILS on `HEAD`** (5 formatting diffs in `crates/ftui-runtime/src/render_thread.rs:795,1039,1991,2011,2123` introduced by `e6c9234d`).
  - **20 of 115 commits** since `v0.11.1` explicitly end with **`"Tests were not run."`** — including **all 6 code commits after the Dec 7 web deploy** (`95620033`, `7d8b2837`, `59260704`, `f8327310`, `7fead414`, `e6c9234d`: +4,878 / -1,205 lines across 34 files, including rewritten Doom/Quake golden checksums).
  - `node --test crates/ftui-showcase-wasm/sdk/showcase-host.test.mjs`: **11/11 pass**; `make gates`: **7/7 pass**; `bash -n` on release/cross scripts: **pass**; `dsr status`: **degraded** (`trj`, `mmini`, `wlap` cached errors); `/dev/sda1` at **99% (7.5 GiB free)** so local full rebuilds risk disk exhaustion.
  - `scripts/vision_scorecard.py --skip-cargo-sweeps`: **6/6 pass** (45 showcase screens, examples, sync brackets, scrollback identities, real `tmux`) **BUT ran against stale `2026-12-07 00:39` binaries** (18 commits behind `HEAD`) while stamping `git_commit: 2d65d984` onto the receipt — exposing a critical gate-integrity defect.

### The Five Reality-Check Questions (at `2d65d984`, 2026-12-10)

1. **What specifically IS working right now?**
   - Core render kernel (16-byte `Cell`, scissor/opacity `Buffer`, sparse `reset_for_frame_against`, certified `BufferDiff`, Bayesian `DiffStrategySelector`, DP shortest-path `Presenter`, DEC 2026 sync brackets, `FrameArena`), Elm runtime (`Program`, `Cmd`, `Subscription`, `ProcessSubscription` w/ Unix PTY, `ResizeCoalescer`, `InputFairnessGuard`, `ConformalPredictor`, `RenderBudget` PID+GRAPA e-process, `FrameGuardrails` CUSUM), inline `OverlayRedraw` + `ScrollRegion` (10/10 real `tmux 3.6` 100k-line journeys), `InputParser` (CSI/DCS/APC/Kitty/SGR-Pixels), `KeyMap`/`KeyDispatcher`, `GestureRecognizer`, `PaneTree` workspace, 44/55 `ftui-widgets` emitting accessibility nodes, `FenwickTree64`-backed `VirtualizedList`/`LogViewer`, `ftui-web` `StepProgram` + `showcase-host.js` (11/11 JS host tests pass), 45 showcase screens, `doctor_frankentui` 20/23 real core CLI modules, and 0 `todo!()`/`unimplemented!()` across all 20 crates.
2. **What is NOT working, half-wired, broken, or drifted?**
   - **`cargo fmt` is RED on `HEAD`**, and 20 recent commits (~5k LOC of runtime/widgets/showcase) have never been test-verified (`Gap #1`).
   - **Mode B `RenderThreadPresenter`** (`59260704`, `e6c9234d`) has 9 real correctness/perf/teardown bugs (inline resize height check vs terminal height, main-thread panic defeat of `release_terminal_state`, 250ms detach violating one-writer, stale `scroll_region_active`, missing `take_render_buffer()` killing sparse diff, blind `estimate_memory_usage()`, fake enqueue-time budget/conformal metrics, unflushed `Osc52`, silently ignored `ProgramConfig::render_thread` outside `AppBuilder`) (`Gap #2`).
   - **RAII teardown & one-writer gaps** across BOTH backends (`TerminalSession::suspend` never clears `TERMINAL_SESSION_ACTIVE` or claims `KittyPopLatch`; `TerminalSession::new` unclaimed Kitty latch when `kitty_keyboard: false`; `cleanup`/`best_effort_cleanup_to` emit `?2026l` in muxes and call `disable_raw_mode()` before `stdout.flush()`; `RawModeGuard::drop` restores termios over foreground shell if killed while suspended; `caps_probe` writes `/dev/tty` unlocked after signal threads arm; `Program::shutdown_once` drops `StdioCapture` before `begin_shutdown()`) (`Gap #3`).
   - **5 verification/release scripts can pass vacuously** (`vision_scorecard.py` stamps `HEAD` onto stale binaries; `release_preflight.sh` greps YAML instead of verifying DSR receipts, skips `claims --check`, skips `perf_regression_gate.sh`, and skips `cargo publish --dry-run`; `cross_platform_e2e.sh` exits 0 if `mingw` is absent and runs Linux binaries as Windows smoke; `check_readme_claims.py` ignores `cmd:`/`count:` on 14 proven rows and lets `ident:` match markdown prose; `frankenterm_js_release_rehearsal_e2e.sh` emits `GO_FOR_SIGNOFF` despite open `wasm_packaging_out_of_tree` blocker; `build-wasm.sh:126` breaks on RCH shim v9; `browser_showcase_smoke.mjs` is unwired in DSR; 39/78 E2E scripts unregistered; `test_action_timeline.sh:471` passes ignored `FTUI_HARNESS_VIEW`) (`Gap #4`).
   - **Shipped reality lags `main` by 115 commits** (`v0.11.1` on crates.io/GitHub vs `HEAD`) and `frankentui.com/web` (`6d7a5e92`) lags by 8 commits (`Gap #5`).
   - **Performance gate has 71×–7,812× non-protective slack** (`tests/baseline.json` duplicate `ansi_emit`/`present_80x24_sparse`), `README.md:1642` conflates `7.99 µs` (`make_styled_pair`) with `169 B` (`make_sparse_runs_pair`), `alloc_count_bench.rs` injects a synthetic `format!` decoy misattributed to `GraphemePool::intern`, and Dec-2026 hot paths have 0 benchmarks (`Gap #6`).
   - **7 production `Buffer::get_mut` scissor-bypass bugs**, 9 missing + 8 partial `DegradationLevel` widgets (+ 0 in `ftui-extras` renderers), and `CachedWidget` scroll-translation cache-busting / opacity / signal / memory-accounting defects (`Gap #7`).
   - **Pervasive doc drift**: `docs/one-writer-rule.md` documents fictional APIs (`StdioCapture::enable()`, `app.log_sink()`) and falsely claims third-party `println!()` is captured; `docs/risk-register.md:262` calls `stdio_capture` "fd redirection / Experimental"; `README.md:2157,2213,2978` cites non-existent `EffectQueueConfig::scheduler_enabled`; `README.md:2954` falsely claims `LogViewer`/`JsonView`/`Popover`/charts/pane workspaces lack a11y; `README.md:1812,1824` contradicts itself (`34` vs `33` vs actual `51` modules); `program.rs:634` (`Cmd::RestoreState`), `cli.rs:63` (`AdvancedFeatures`), `ErrorBoundary` vs `panic = "abort"`, and `docs/compat-matrix.md` (3+ months stale) (`Gap #8`).
   - **Mock/dead showcase & widget wiring**: `DragDropDemo` is a non-functional mock (no mouse drag/up; keyboard drop never moves items), `AppModel::history` and `AppModel::stylesheet` are dead/write-only, `Canvas` has 0 `.aria_label` callers, showcase `chrome.rs` emits flat `Label`s, only 1/45 screens calls `FocusManager::sync_to_frame` (with dummy `Rect::default()`), `with_visual_bidi(true)` and `ftui-text::normalization` search have 0 production callers, `ftui-i18n` silently drops region subtags (`en-GB` -> US) and widgets have 40+ hardcoded English strings, and `ftui-runtime::metrics_registry::METRICS` has 0 runtime instrumentation (`Gap #9`).
   - **Fuzzing 52 days stale** (`2026-10-19`) with 0 targets for Dec-2026 parsers/state machines; `doctor_frankentui` core hides 3 uncalled modules (5,089 LOC, incl. `harness.rs` mock-only `FixtureRunner`) and `experimental` ships 12 `*_tests.rs` modules (21,231 LOC) in `src/` plus fabricated `parity_score: 0.97` / retracted `FTUI_HARNESS_VIEW=dashboard` repros (`Gap #10`).
3. **What is blocking us from getting there?**
   - Locally executable right now: **Gaps #1–#4, #6–#8, #9 (mostly), #10** have ZERO external blockers (only require local/RCH-healthy Rust compilation, disk headroom on `/dev/sda1`, and disciplined bead execution).
   - Externally / host-bounded (already tracked): DSR host health (`trj`/`mmini`/`wlap`, `.6.23`/`.6.24`/`.6.37`), native Windows (`wlap`, `.6.5`/`.6.6`/`.36.*`), native macOS PTY parity (`mmini`, `.6.17.*`/`.6.18`), live `zellij` (`bd-271h1`/`bd-e6bdy`), OS screen-reader AT bridge (`.13.10`/`.13.11`), and owner decisions (`.49.3`, `bd-gqit2`, `bd-5h57k`, `bd-qicyr`, plus Rule-1 deletion sign-off for uncompiled orphans).
4. **If we implemented all 38 existing open/in-progress beads, would we close the gap completely?**
   - **NO.** Completing all 38 existing open/in-progress beads would still leave **ALL 10 newly discovered gaps (Gaps #1–#10)** unfixed — `main` would still fail `cargo fmt`, Mode B `RenderThreadPresenter` would still corrupt inline resize & panic teardown, `TerminalSession::suspend` & `RawModeGuard::drop` would still clobber foreground shells, `vision_scorecard`/`release_preflight`/`cross_platform_e2e`/`check_readme_claims` would still pass vacuously, `tests/baseline.json` would still allow 100× regressions, 7 widgets would still bypass scissor clipping, `DragDropDemo` would still be a mock, and `docs/one-writer-rule.md` would still advertise fictional APIs.
5. **What goals from the vision had ZERO bead coverage (`NO_BEAD`) before this pass?**
   - **All 10 gaps above (Gaps #1 through #10)** had zero bead coverage and are now operationalized under epic **`bd-hv1k5`** into 15 self-contained, dependency-wired child beads (11 implementation beads including split Gap #9a/9b + 4 dedicated companion verification/test beads: `bd-hv1k5.1`..`bd-hv1k5.15`, refined across 5 plan-space rounds to zero-cycle convergence).

### Gap Analysis Summary & Ambition-Escalated Bridge Plan (2026-12-10, 3 Ambition Rounds + 5 Bead-Refinement Rounds)

**Parent Epic:** `bd-hv1k5` (`P0`, label `reality-check-2026-12-10`, 0 cycles verified via `br dep cycles` & `bv --robot-triage`).

| Gap | Vision Pillar(s) | Status (2026-12-10) | Severity | Pre-Audit Coverage | Bead ID(s) (Impl + Test) | Bridge Architecture (Ambition-Escalated) |
|---|---|---|---|---|---|---|
| **Gap #1** | V70, DoD §5 (`fmt`/tests green) | `REGRESSED` / `UNPROVEN` | **Critical** | `NO_BEAD` | `bd-hv1k5.1` (P0) | Fix `render_thread.rs` fmt + run full `--workspace`, `--features render-thread,stdio-capture`, `--all-features`, and doctest sweep + golden checksum audit across all 20 untested commits (with disk/DSR preflight). |
| **Gap #2** | V01, V02, V03, V37 (Mode B render thread) | `PARTIAL` / `WRONG_APPROACH` | **Critical** | `NO_BEAD` | `bd-hv1k5.2` (P0), test `bd-hv1k5.4` (P0) | Upgrade Mode B to recycled buffer ring (`take_render_buffer` + `reset_for_frame_against`, generation-gated pool/link sync, 0 clones, 114× sparse-diff parity), monotonic `(epoch, w, render_height_hint)` resize matching, `ShutdownReason::MainThreadPanicking`, cancellation-safe teardown under `terminal_output_lock()`, real worker timing/memory telemetry feedback, immediate `Osc52` flush, and explicit `ProgramConfig::render_thread` handling. |
| **Gap #3** | V03, V04, R1, R7 (One-writer + RAII teardown) | `PARTIAL` | **Critical** | `NO_BEAD` | `bd-hv1k5.3` (P0), test `bd-hv1k5.4` (P0) | Unify `SessionLifecycleState = {Inactive, Active, Suspended, TornDown}` CAS automaton + `KittyPopLatch` in `ftui-core::session_teardown` shared by BOTH `TtyBackend` and `TerminalSession` (fixing suspend signal/panic scribble, double/unpaired Kitty pop, mux `?2026l`, flush-before-`disable_raw_mode`, suspended `RawModeGuard::drop`), lock `caps_probe` `/dev/tty` & `EvidenceSink` stdout writes, keep `StdioCapture` alive past `begin_shutdown()` with bounded channel + wakeup + poison recovery, and harden `RwLock`/`asupersync` panic sites. |
| **Gap #4** | V08, V67, V70, G04/G06 (Non-vacuous truth gates) | `WRONG_APPROACH` | **Critical** | `NO_BEAD` | `bd-hv1k5.5` (P0), test `bd-hv1k5.6` (P0) | Make all 6 verification scripts fail-closed & content-bound: `vision_scorecard.py` binary-vs-HEAD hash freshness (`STALE_BINARY`), `release_preflight.sh` real DSR receipt/claims `--check`/perf/package verification (+ `docs/release-checklist.md`), `cross_platform_e2e.sh` fail-closed on missing mingw & honest host labeling, `check_readme_claims.py` executable `cmd:`/`count:` + `#[test]` non-`#[ignore]` + `crates/`-only `ident:`, `frankenterm_js_release_rehearsal_e2e.sh` blocker enforcement, `build-wasm.sh:126` RCH v9 self-probe + DSR `browser_showcase_smoke.mjs`, and a new `make gates` `check_e2e_registry.py` completeness gate (+ `test_action_timeline.sh:471` fix). |
| **Gap #5** | V05, V08, V66 (Shipped vs Code reality) | `PARTIAL` | **Major** | `NO_BEAD` (`.6bx3o` closed at `6d7a5e92`) | `bd-hv1k5.14` (P1, blocked by `.4`,`.6`,`.7`,`.9`,`.10`,`.12`,`.6.37`) | Cut verified `v0.12.0` release (crates.io + GitHub Releases + `CHANGELOG.md`, including 12-target fuzz refresh) closing the 115-commit delta, and redeploy `frankentui.com/web` past `6d7a5e92` with real CDP pixel verification. |
| **Gap #6** | V29, V35, N16 (Perf budgets & provenance) | `WRONG_APPROACH` | **Major** | `NO_BEAD` | `bd-hv1k5.7` (P1) | Replace 71×–7,812× slack ceilings with a two-tier envelope (absolute 60fps SLO ceiling + tight relative baseline / Hodges-Lehmann shift CI gate), eliminate duplicate `ansi_emit` binding (enforced in `check_baseline_benches.py`), pair `README.md:1642` latency + bytes on identical workload, remove synthetic `format!` decoy in `alloc_count_bench.rs`, and add paired Mode A/B, `CachedWidget`, and `FenwickTree64` benchmarks. |
| **Gap #7** | V02, V06, V37 (Scissor, Degradation, CachedWidget) | `PARTIAL` | **Major** | `NO_BEAD` | `bd-hv1k5.8` (P1), test `bd-hv1k5.9` (P1) | Eliminate `Buffer::get_mut` scissor footguns across 7 sites via clipped mutation helpers; complete `DegradationLevel` shedding across 9 missing + 8 partial `ftui-widgets` + `ftui-extras` renderers; make `CachedWidget` translation-invariant with opacity/signal replay and accurate `cache_size_bytes()`; lock all invariants with a workspace-wide widget matrix property test. |
| **Gap #8** | G06, N06–N20 (Doc truth & snippet parity) | `DOC_DRIFT` | **Major** | `NO_BEAD` | `bd-hv1k5.10` (P1) | Rewrite `docs/one-writer-rule.md` (with compiled snippet test), fix `docs/risk-register.md:262`, `README.md` (`EffectQueueConfig`, a11y list, tree-derived degradation counts), `docs/ACCESSIBILITY.md`, `program.rs:634`, `cli.rs:63`, `ErrorBoundary` `panic = "abort"` caveat, `docs/compat-matrix.md`, `claims-ledger.md:204` + `V08` proof-class reconciliation, and stale items in `.49.3`. |
| **Gap #9a** | V06, V40, V46 (Showcase interactivity & live a11y) | `PARTIAL` / `STUB` | **Major** | `NO_BEAD` | `bd-hv1k5.11` (P1), test `bd-hv1k5.12` (P1) | Replace `DragDropDemo` mock with real `DragSource`/`DropTarget` mutations; wire `AppModel::stylesheet`, `AppModel::history` undo/redo, and interactive `Dialog`; add `Canvas` `.aria_label`, semantic `chrome.rs` a11y, 5 overlay + `Markdown`/`Mermaid` a11y nodes, real `FocusManager::sync_to_frame` bounds, and `ModalEasing::Back` fidelity. |
| **Gap #9b** | V43, V47, V54 (BiDi, Unicode search, i18n, METRICS, facade) | `PARTIAL` / `UNWIRED` | **Major** | `NO_BEAD` | `bd-hv1k5.15` (P1), test `bd-hv1k5.12` (P1) | Wire `with_visual_bidi(true)` into `i18n_demo`/`advanced_text_editor` & `ftui-text::normalization` search across 4 search screens; fix `ftui-i18n` BCP-47 region subtags/Arabic numerals/Russian nominative/CLDR 45 plurals + widget localization hooks; wire measured zero-overhead runtime `METRICS` across Mode A & Mode B (or quarantine cleanly); complete `ftui` facade feature forwarding (`asupersync-executor`, `sinkhorn-morph`, `experimental`). |
| **Gap #10** | V68, fuzzing & codebase hygiene | `UNPROVEN` / `PARTIAL` | **Minor–Major** | `NO_BEAD` | `bd-hv1k5.13` (P2) | Refresh `fuzz/` (52 days stale) + add 8 structure-aware targets for Dec-2026 parsers/state machines (`pane`, `markup`, visual `bidi`/`editor`, `ws_bridge`, `render_thread`, `markdown`/`mermaid`, `ftui-web::input_parser`, `caps_probe`); resolve 3 unreachable `doctor_frankentui` core modules (`harness.rs`, `intent_inference.rs`, `migration_ir.rs`), remove fabricated `parity_score: 0.97` & retracted `FTUI_HARNESS_VIEW=dashboard` in `experimental` (with regression tests), gate 12 `*_tests.rs` modules behind `#[cfg(test)]`, and catalog Rule-1 deletion candidates in `.49.3`. |

---

## Current assessment: 2026-11-27, Wave 4 post-v0.11.1 (delta from `b1dbb830`)

### Verdict

Wave 4 completed the DSR RCH shim v9 fix (`bd-o56er` — CLOSED, `3f639e0f`), ran an `--all-features` compilation and rustdoc rot sweep across all 26 crates (0 warnings, 0 errors), diagnosed the exact LLVM feature-table root cause of `bd-9mleu`, and implemented (but intentionally kept uncommitted in the working tree pending RCH `RCH-E330` recovery for test/snapshot execution) a broad 11-widget accessibility coverage expansion in `ftui-widgets`:

1. **DSR quality config & remaining E2E script RCH shim v9 compatibility (`bd-o56er` — CLOSED, `3f639e0f`):**
   - Replaced all 19 remaining hardcoded `RCH_CARGO_WRAPPER_BYPASS=1` prefixes in `.config/dsr-quality.yaml` with POSIX self-probing (preserving local bypass where supported while cleanly falling through to RCH with `RCH_QUEUE_WHEN_BUSY=1` on shim v9), added matching shim-v9 probes to `scripts/pane_e2e.sh`, `scripts/fuzz_campaign_e2e.sh`, and `scripts/perf_regression_gate.sh`, and updated the stale `27-threshold` comment on `frankentui-perf-gate` to `28-threshold`.
   - **Verified live on RCH shim v9:** `bash -n` on all 3 scripts, `python3 -B scripts/check_workflows.py --self-test` + `check_workflows.py`, `DSR_REPOS_FILE="$PWD/.config/dsr-quality.yaml" dsr quality --tool frankentui-truth-gates -w "$PWD"` (**30/30 passed**, receipt `20261127T132226-NIjRqWQ4`), and `dsr quality --tool frankentui-wasm-matrix` (cleanly executed all Cargo lines without exit-1 bypass refusal; checks 1/2/4 passed and check 3 only hit worker `vmi1167313` lacking `rust-std-wasm32-unknown-unknown`).
2. **`--all-features` workspace rot sweep (verified clean):**
   - `cargo check --workspace --all-targets --all-features`: **0 errors, 0 warnings**.
   - `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`: **0 errors, 0 warnings** across all 26 crates and all gated/experimental modules.
3. **`bd-9mleu` aarch64 `cargo-zigbuild` linker warning diagnosis (annotated on bead, kept open):**
   - Confirmed exact root cause on `zig 0.14.1` (LLVM 19.1.7) vs `rustc 1.100.0-nightly (908501772 2026-08-30)` (LLVM 23.1.0): `/opt/zig-0.14.1/lib/std/Target/aarch64.zig:301-302,1344` emits `-b16b16` and `-use-scalar-inc-vl`, which LLVM 19.1.7 recognizes but LLVM 20+ removed/split (`sve-b16b16`/`sme-b16b16`; reproduced live with `zig cc -target aarch64-linux-gnu.2.28 -emit-llvm -S`, `ld.lld-21`, `ld.lld-22`, and `rust-lld` 23.1.0). Kept open pending an actual aarch64 release `profile_sweep` build and `qemu-aarch64` run.
4. **In-progress / uncommitted (held out of `main` pending RCH `RCH-E330` test execution):**
   - Implemented scissor-clipped, zero-overhead accessibility tree emission across 11 `ftui-widgets` widgets (`ErrorBoundary`, `StatusLine`, `Panel`, `Popover`, `Paginator`, `Badge`, `Stopwatch`, `Timer`, `LogViewer`/`VirtualizedList` via `RenderItem::accessible_label` + `is_accessible_selected`, `JsonView`, `Help`, plus `Tabs::render_panel`), 4 new integration tests in `crates/ftui-widgets/tests/accessibility_keyboard_navigation.rs`, and `docs/ACCESSIBILITY.md`.
   - Passed `cargo check -p ftui-widgets --all-targets`, `cargo build -p ftui-widgets --test accessibility_keyboard_navigation --test modal_dialog_accessibility --test virtualized_list_regression`, `cargo fmt --all --check`, and `make gates`, but execution of `cargo test` (`ftui-widgets` + `ftui-demo-showcase` including `a11y_tree_dump_dashboard_80x24` which renders `Badge`), `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo doc --workspace --no-deps` hit fleet-wide RCH disk-budget admission saturation (`RCH-E330`, 10–30 GiB budgets rejected across all 7 large workers). Kept uncommitted in the working tree so `main` stays 100% test-verified.

### Remaining Open Beads (40 total — External-Host / Owner-Decision Bounded)

With `bd-o56er` closed, the remaining 40 open/in_progress beads require either external hosts/tooling not available locally (native macOS `mmini` / Windows `wlap` / live `zellij` / real browser WebGPU / `frankentui.com/web` deploy / `aarch64` release `profile_sweep` execution / real AT host bridge) or explicit owner decisions (`.49.3`, `bd-qicyr`, `bd-gqit2`, `bd-5h57k`).

---

## Current assessment: 2026-11-27, Wave 3 post-v0.11.1 (delta from `abe4ab1a`)

### Verdict

Wave 3 closed the remaining locally actionable product, wiring, and performance-provenance gaps (`bd-b8isx`, `bd-gy2jc`), repaired a feature-gating test failure under `--features telemetry`, and wired three more finished modules into production surfaces (shrinking `docs/module-reachability-allowlist.txt` from `21 -> 18`, down 5 total across Waves 2–3):

1. **Coherent UAX #9 visual-order bidi editing & caret affinity (`bd-b8isx` — CLOSED, `abf683df`):**
   - `crates/ftui-text/src/cursor.rs`, `crates/ftui-text/src/editor.rs`, `crates/ftui-text/src/lib.rs`: added `CaretAffinity` (`Downstream`, `Upstream`), `CursorPosition.affinity`, public `VisualGrapheme` & `VisualLineLayout` (including `for_wrapped_slice` preserving enclosing UAX #9 paragraph direction and L1/L2 rules), bijective visual-slot navigation in `CursorNavigator::with_visual_bidi(true)` (preserving affinity across direction changes, keeping distinct stops around zero-width controls without loops, reaching trailing RTL logical ends, and snapping wide-cell hit-tests cleanly), and `Editor::with_visual_bidi` / `set_visual_bidi`.
   - `crates/ftui-widgets/src/input.rs`, `crates/ftui-widgets/src/textarea.rs`, `crates/ftui-widgets/tests/textarea_edge_cases.rs`: added opt-in `with_visual_bidi(true)` to `TextInput` and `TextArea`, wiring visual-order rendering with original-byte selection & syntax highlighting, wrapped-slice visual navigation (Left/Right/Up/Down/Home/End), IME slot placement, visual scroll snapping, and mouse click/drag/word/line hit-testing. Updated `README.md`.
   - **Verified:** `ftui-text` default & `--features bidi` (`162/162` cursor/editor tests), `ftui-widgets` default (`159/159`) & `--features bidi` (`163/163` + `77/77` `textarea_edge_cases`), workspace `fmt`/`check --features experimental`/`clippy -D warnings`/`rustdoc -D warnings`.
2. **Telemetry test feature gate + high-value finished-code wiring (`dda73273`, allowlist `21 -> 18`):**
   - `crates/ftui-runtime/tests/e2e_evidence_ledger.rs`: fixed `#![cfg(all(feature = "telemetry", feature = "experimental"))]` so `cargo clippy -p ftui-runtime --features telemetry --tests -- -D warnings` passes cleanly without forcing `experimental` (while `telemetry,experimental` also passes).
   - Wired `ftui-harness::asciicast` into `ftui-harness` CLI via `--record-cast <out.cast> [--input <raw>] [--width N] [--height N] [--title STR] [--chunk-bytes N]` (`record_cast_writes_valid_asciicast_v2_from_raw_stream` passes).
   - Wired `ftui-extras::help::Tooltip` onto `ftui-demo-showcase` chrome hover (TabBar/Category/StatusToggle; `chrome_hover_renders_contextual_tooltip` passes, default unhovered snapshots unchanged) and `ftui-extras::sinkhorn_morph` as an opt-in transition mode via Command Palette `"cmd:toggle_sinkhorn_morph"` (`sinkhorn_morph_transition_runs_transport_pipeline_when_enabled` passes).
   - Removed `ftui-extras::help`, `ftui-extras::sinkhorn_morph`, and `ftui-harness::asciicast` from `docs/module-reachability-allowlist.txt` (`ALLOWLISTED=18`, `OK=266`, `FEATURE_GATED=42`).
3. **`opt-level = 3` performance baseline & README provenance refresh (`bd-gy2jc` — CLOSED, `3984f55e`):**
   - Compiled all 13 `tests/baseline.json` benchmarks plus `diff_paths_paired` with workspace `[profile.release]` (`opt-level = 3`, `lto = true`, `codegen-units = 1`, `panic = "abort"`) on pinned `rustc 1.100.0-nightly (908501772 2026-08-30)` (`nightly-2026-08-31`) and executed locally on AMD EPYC-Genoa Linux `x86_64` (run `20261127T102710-2160615`): **28/28 thresholds passing** (`80x24@5%` full pipeline `7.99 µs` vs `17.74 µs` at `opt-level="z"`, 80×24 sparse diff `967.8 ns`, presenter `6.59 µs`, cached width `16.0 ns`, Fenwick 100k scroll `6.95 ns`, command palette 1k scan `105.67 µs`, `169 B` ANSI, `0` ASCII / `3` Unicode steady-state heap allocs).
   - Updated `scripts/render_perf_readme.py` (dynamic row count, `opt-level = 3` provenance, fresh 120×40 `diff_paths_paired` & full-scan numbers) and regenerated `docs/perf/baseline_2026-10-19.md`, `docs/perf/regression_report_2026-10-19.jsonl`, `docs/perf/README_BLOCK.sha256`, `docs/perf/README.md`, `README.md` (`<!-- perf:begin -->..<!-- perf:end -->` + FAQ), and `docs/claims-ledger.md` row N16.
   - **Verified:** `./scripts/perf_gate_e2e.sh` (all 3 phases: 28/28 clean pass + JSONL schema, injected regression detection, and provenance + 13-case decision matrix), `render_perf_readme.py --self-test --check`, and `make gates` (all 7 green).

### Remaining Open Beads (41 total — External-Host / Owner-Decision Bounded)

All remaining locally actionable product/wiring/provenance gaps from the reality check are now closed. The remaining 41 open/in_progress beads require either external hosts/tooling not available locally (native macOS `mmini` / Windows `wlap` / live `zellij` / real browser WebGPU / `frankentui.com/web` deploy / native DSR `.config/dsr-quality.yaml` / `aarch64` zigbuild) or explicit owner decisions (`.49.3`, `bd-qicyr`, `bd-gqit2`, `bd-5h57k`).

---

## Current assessment: 2026-11-27, Wave 2 post-v0.11.1 (delta from `ecd29210`)

### Verdict

Wave 2 closed the three highest-leverage runtime/rendering/test-harness gaps surfaced in Wave 1 (`bd-n1e59`, `bd-d5lro`, `bd-l7pds`), wired two finished user-facing modules into `ftui-demo-showcase` (`ftui-extras::validation` and `ftui-widgets::debug_overlay`, shrinking `docs/module-reachability-allowlist.txt` from 23 -> 21), fixed RCH shim v9 `RCH_CARGO_WRAPPER_BYPASS=1` refusal across all 11 repo scripts (`bd-o56er`), and fixed the startup `tcsetattr(TCSAFLUSH)` early-input race across the macOS-failing PTY E2E suites (`.6.17.2`, `.6.17.6`):

1. **G49 live-`Program` sparse reset & zero-clone certified diff (`bd-n1e59` — CLOSED):**
   - Added per-row `occupied_spans` tracking and `Buffer::reset_for_frame_against(&mut self, prev: &Buffer)` (`crates/ftui-render/src/buffer.rs`) so reused/fresh `TerminalWriter::take_render_buffer` frames sparse-clear only previously written spans, seed dirty spans from `prev.occupied_spans`, and anchor `dirty_baseline_gen = Some(prev.mutation_gen)` instead of calling `clear() -> mark_all_dirty()`.
   - Added borrowed `BufferDiff::compute_certified_with_certificate_into` (`crates/ftui-render/src/diff.rs`) and wired both into `crates/ftui-runtime/src/terminal_writer.rs` (eliminating `dirty_rows` cloning on the hot frame-presentation path).
   - **Same-invocation paired measurement (`reset_for_frame_against_paired_live_loop_measurement`, 120x40 x 60 sparse frames):** incumbent `reset_for_frame` + full diff touched `2,400` dirty rows / `288,000` scanned cells in `6.71 ms` (`111.8 us/frame`); candidate `reset_for_frame_against` + borrowed certified narrow diff touched `120` dirty rows (**20x reduction**) / `2,520` scanned cells (**114.3x reduction**) in `1.92 ms` (`32.0 us/frame`, **3.50x faster**) with byte-for-byte identical diff changes. Verified with `138/138` `ftui-render` buffer/certificate/diff tests and live-loop `NarrowToDirty`/`SkipAll` tests.
2. **Inline DECSTBM scroll-region resize-storm fix (`bd-d5lro` — CLOSED):**
   - Enabled `bottom_addressed()` (`cup_from_bottom`) for all bottom-anchored inline strategies (`OverlayRedraw | ScrollRegion | Hybrid`) and updated `position_cursor_for_log` to address `log_row` from bottom (verified on real `tmux 3.6`: `CUP(9999, 1) + CUU(k)` lands on exact target rows under active DECSTBM `1..7`), eliminating pre-SIGWINCH absolute-CUP overwrites on height growth.
   - Added `BackendPresenter::scroll_region_active(&self) -> bool` (`crates/ftui-backend/src/lib.rs`, implemented in `crates/ftui-runtime/src/terminal_presenter.rs`) and `Program::sync_live_size_if_scroll_region_active()` (`crates/ftui-runtime/src/program.rs`) to reconcile live TTY dimensions before `Cmd::Log` and `present_ui_owned` whenever DECSTBM is active (zero overhead once in `OverlayRedraw`).
   - **Verified 10/10 on real `tmux 3.6`** (`flagship_journey_scroll_region`, 10,000 lines x 10 = 100,000 lines, 50-resize storm, 6.1–6.6s/round, retained in `/tmp/ftui_bd_d5lro_tmux10_1795767274`) **and 10/10 on non-tmux `ftui-pty::VirtualTerminal`** (`plain_pty_flagship_journey_with_cpr` + `5/5` `agent_shell_plain_pty`). Updated the 0.10.0 `CHANGELOG.md` Known Issue.
3. **Telemetry microbench calibration & 10x regression gate (`bd-l7pds` — CLOSED):**
   - Added 16-iteration warmup, replaced unscaled 200us/400us debug budgets and preemption-flaky `p99` check with `FTUI_TEST_TIME_SCALE`-scaled tight `p50` budgets (`550ns`/`6,000ns` debug; `250ns`/`3,000ns` release) + generous `p95` guard (`100us`/`200us`), and added permanent `perf_telemetry_config_budget_catches_10x_regression` proving a 10x slowdown fails decisively. Passed at both `scale=1` and `scale=4`.
4. **High-value finished-code wiring (`docs/module-reachability-allowlist.txt`: 23 -> 21):**
   - Wired `ftui-extras::validation` (`Required`, `Email`, `Range`, `Url`, `Validator`) into `FormValidationDemo` (`crates/ftui-demo-showcase/src/screens/form_validation.rs`, `20/20` unit tests + all `form_validation_*` snapshots pass).
   - Wired `ftui-widgets::debug_overlay` (`DebugOverlayState`, `DebugOverlay`, `WidgetDebugInfo`, honoring `FTUI_DEBUG_OVERLAY` and adding `"Toggle Widget Bounds Overlay"` palette action + hover tracking) into `AppModel` (`crates/ftui-demo-showcase/src/app.rs`, `widget_debug_overlay_renders_bounds_when_enabled` + `app_debug_overlay_120x40` snapshot pass).
5. **RCH shim v9 compatibility (`bd-o56er` — 11/11 repo scripts fixed; `.config/dsr-quality.yaml` coordinated with `.6.24`/`.6.37`):**
   - Replaced hardcoded `RCH_CARGO_WRAPPER_BYPASS=1` across `scripts/ci/toolchain_pin_contract.sh`, `scripts/vision_scorecard.py`, `tests/e2e/lib/pty.sh`, `scripts/e2e_test.sh`, `scripts/widget_api_e2e.sh`, `scripts/cross_platform_e2e.sh`, `scripts/release_preflight_test.sh`, and `scripts/doctor_frankentui_{core_time_budget,happy_e2e,failure_e2e,coverage}.sh` with a self-probing check that preserves local bypass on native/pre-v9 DSR hosts while unsetting bypass and falling through cleanly to RCH on shim v9 (`RCH_REQUIRE_REMOTE`). Verified live: `toolchain_pin_contract.sh`, `parse_toolchain_pin_test.sh` (18/18), `vision_scorecard.py --self-test`, and `bash -n` on all 11 scripts pass on this RCH shim v9 host.
6. **PTY E2E startup readiness & macOS diagnosability (`.6.17.2`, `.6.17.6` — Linux live-verified, kept open pending native macOS confirmation):**
   - Added `PTY_SEND_AFTER_OUTPUT` first-frame readiness (`' Command '`, `'Dir: LTR'`, `'Virtualized Search'`) across `tests/e2e/scripts/test_keybinding.sh`, `test_bidi_voi_overlay.sh`, and `test_virtualized_search.sh` so `tcsetattr(TCSAFLUSH)` and startup capability probes cannot discard early keystrokes on slower/debug macOS builds; added specific `CASE_FAIL_REASON` labels and full `.6.17.2` JSONL diagnostics (`send_delay_ms`, `esc_window_ms`, `identity`, `hash`) to `test_keybinding.sh`, and macOS `shasum -a 256` fallback to `test_bidi_voi_overlay.sh`.
   - Verified live locally against freshly compiled binaries: `test_keybinding.sh` **8/8**, `test_virtualized_search.sh` **7/7**, `test_bidi_voi_overlay.sh` **12/12** (`0` failures).

### Executed Verification Summary (2026-11-27 Wave 2)

- `cargo fmt --all --check`: **pass**
- `cargo check --workspace --all-targets` & `--features experimental`: **pass**
- `cargo clippy --workspace --all-targets -- -D warnings`: **pass (0 warnings)**
- `cargo doc --workspace --no-deps --config 'build.rustdocflags=["-D", "warnings"]'`: **pass (0 warnings)**
- Unit/integration/snapshot suites: `ftui-render` (`138/138`), `ftui-runtime` (`--features telemetry`, `bd-n1e59` + `bd-d5lro` + `bd-l7pds` at `scale=1` & `scale=4` + 10x regression test), `ftui-demo-showcase` (`21/21` lib + `app_debug_overlay_120x40` & `form_validation` snapshots), `ftui` `agent_shell_plain_pty` (`5/5` + `10/10` `plain_pty_flagship_journey_with_cpr`).
- Real PTY / mux E2E: `tmux 3.6` `flagship_journey_scroll_region` (`10/10` rounds, 100,000 lines), `test_keybinding.sh` (`8/8`), `test_virtualized_search.sh` (`7/7`), `test_bidi_voi_overlay.sh` (`12/12`).
- Non-Cargo gates: `make gates` (`ALLOWLISTED=21`, `OK=266`, `FEATURE_GATED=39`, all 7 green), `toolchain_pin_contract.sh`, `parse_toolchain_pin_test.sh` (`18/18`), `vision_scorecard.py --self-test`, `render_todo_bead_map.py --check`, `render_perf_readme.py --check`.

---

## Current assessment: 2026-11-25, post-v0.11.0 (delta from `354f39cd`)

### Verdict

End-to-end reality-check audit and execution pass across the 21-crate workspace (`ftui` v0.11.0 + `354f39cd`), closing a high-impact batch of soundness bugs, unconnected wiring, flaky tests, doc/gate drifts, and 13 verified Beads issues (while honestly leaving unexecuted host-dependent items open):

1. **Kernel & runtime soundness fixes:**
   - **Buffer dirty-witness soundness (`crates/ftui-render/src/buffer.rs`)**: Removed the unsound `|| base_gen == 0` bypass in `is_dirty_witness_valid_for` and `collect_dirty_witness_for` so a freshly constructed empty buffer with `clear_dirty()` (`dirty_baseline_gen == Some(0)`) can no longer claim dirty-witness validity against a non-empty `old` buffer (`mutation_gen > 0`) and skip erasing stale rows. Covered by `fresh_empty_buffer_clear_dirty_against_non_empty_old_falls_back_to_full` and `stale_zero_gen_buffer_falls_back_and_erases_previous_cells`.
   - **Top-anchored inline width clamp (`bd-ojjqa`, `crates/ftui-core/src/inline_mode.rs`)**: `sanitize_overlay_log_line` now strips clusters containing any control scalar and bounds `grapheme_width(g).max(scalar_width_sum(g))`, preventing Prepend clusters (`U+0600 + ' '`) and ZWJ/modifier emoji from wrapping on scalar-advancing terminals and scrolling the top UI row. Verified at `PROPTEST_CASES=20000` (`21/21` in `530.67s`) with regression seed persisted.
   - **Post-resize no-region log erase, `AltScreen` transitions, DECSTBM wrap & one-writer locking (`bd-vssk7`, `crates/ftui-runtime/src/terminal_writer.rs`, `crates/ftui-core/src/terminal_session.rs`)**:
     - Added `resized_without_frame` so standalone post-resize flushes (`repaint == true`) and `set_screen_mode(AltScreen)` (`without_ui == true`) stream via the no-UI path without `ESC [ J` over unowned reflowed rows, while post-resize `present_ui_owned` (`repaint == false`) still erases stale UI rows before scrolling so old widget rows cannot duplicate into scrollback.
     - Fixed `set_screen_mode(AltScreen)` to deliver held lines even when a full-screen inline UI was displayed, and updated `INLINE_ACTIVE_WIDGETS` across `Inline <-> AltScreen` transitions (preventing `AtomicU32` underflow/leak).
     - Fixed `advance_decstbm_col` deferred-wrap tracking (`decstbm_row_occupied = true` on exact-width partial write) and honored `decstbm_row_occupied` for both anchors.
     - Acquired `terminal_output_lock()` across `TerminalSession` stdout setup/cursor/mouse/flush paths and `TerminalWriter` scroll-region deactivation paths.
   - **Frame budget floor, zero-target NaN guard, idle leak & double `EvidenceSink` (`bd-9gb22`, `crates/ftui-render/src/budget.rs`, `crates/ftui-runtime/src/program.rs`)**:
     - Added `degradation_floor` to `RenderBudget` (wired from `LoadGovernorConfig::budget_controller.degradation_floor`) and switched the governor-off `render_frame` path to `degrade_respecting_floor()`, preventing slow `view()` calls from blanking `Paragraph` content at `Skeleton`/`SkipFrame`.
     - Guarded `PidState::update` / `BudgetController::update` against `Duration::ZERO` (`target_ms <= 0.0`) NaN poisoning; prevented frame-1 startup wall-time and emergency-drop elapsed time from leaking into PID/e-process telemetry; eliminated double `EvidenceSink` opening in `with_native_backend`; fixed `RolloutPolicy::Shadow` rustdocs.
   - **Facade & runtime feature forwarding (`bd-ae9rh`, `crates/ftui/Cargo.toml`, `crates/ftui-runtime/Cargo.toml`)**: Forwarded `experimental` to `ftui-runtime`, `ftui-render`, `ftui-layout`, and `ftui-widgets`, and forwarded `ftui-runtime`'s `tracing`/`telemetry` features to `ftui-core` and `ftui-render`. (`cargo test -p ftui --all-features --test readme_snippets`: `27/27` pass.)
2. **High-impact wiring & accessibility / web lifecycle parity:**
   - Wired `HoverStabilizer` into `TableState` (`with_hover_stabilizer`, `hover_stabilizer`, `MouseEventKind::Moved`) and fixed `Block`/`Table` degradation checks to read `frame.buffer.degradation`.
   - Wired stateful, scissor-clipped accessibility tree emission into `Table` (`Table` + visible `TableRow` selection), `Tabs` (`Group` + per-tab `Tab` bounds & selection), `Scrollbar` (`value_min`/`value_max`/`value_now`/`value_text`), `VirtualizedList` (`List` + visible `ListItem` selection; fixed stale doc link), and `ConfirmDialog` (`Dialog` + Yes/No `Button`s).
   - Bounded `StepProgram` clipboard queue (`MAX_CLIPBOARD_REQUESTS = 64`), added idempotent `StepProgram::shutdown()` invoking `model.on_shutdown()` and running its cleanup `Cmd`, and wired `ShowcaseRunner::destroy()` -> `RunnerCore::destroy()` without altering the pinned `#[wasm_bindgen]` ABI (`exports_match_contract_doc` passes).
3. **Test reliability, gate correctness & documentation truth sync:**
   - Fixed `bd-jwxgb` (9-sample median), `bd-5dlux` (5-round best p50/p99 + `test_time_scale()`), `bd-rti48` (median + max bounds), `bd-l7pds` (`RUNS = 400`), `bd-uf6om` & `bd-09vve` (`pty_capture` scaled timeouts + pre-spawned shell), `bd-b7fwm` (`gpu_parity_sanity_small_buffer` `#[ignore]` + loud `FTUI_REQUIRE_GPU=1` panic verified by unit test), `bd-7i7td` (`O(N)` `set(good)` in `test_inline_scrollback_mux.py`, 100k analysis in `0.142s`), and landed code fixes for `bd-271h1` & `bd-e6bdy` (kept open pending live `zellij` execution on a host with `zellij` installed).
   - Fixed `scripts/ci/capture_tools_test.sh` ambient `/tmp/doctor_frankentui_ci` coupling (`7/7` pass) and `scripts/check_close_evidence.py --alerts` default `as_of` wall-clock UTC check (now surfaces 31-day stalled `.6.37`).
   - Reconciled stale docs in `README.md`, `docs/ACCESSIBILITY.md`, `crates/ftui-a11y/src/lib.rs`, `docs/getting-started.md`, `docs/compat-matrix.md`, and `docs/planning/doctor-frankentui-feature-parity.md`.
   - Answered `bd-d5lro`'s open question: reproduced the exact middle-of-stream drop (`missing: [497, 498, 499]`, `0` duplicates) on non-tmux `ftui-pty::VirtualTerminal` inside `plain_pty_flagship_journey_with_cpr`, pinpointing the asynchronous DECSTBM-vs-resize race (absolute UI/log CUP addressing + synchronous emulator DECSTBM reset prior to `SIGWINCH`).

### Executed Verification Summary (2026-11-25)

All Cargo compilation/test checks ran remotely through RCH (`RCH_QUEUE_WHEN_BUSY=1`, pinned `nightly-2026-08-31`):
- `cargo fmt --all --check`: **pass**
- `cargo check --workspace --all-targets` & `--features experimental`: **pass**
- `cargo clippy --workspace --all-targets -- -D warnings` & `-p ftui-extras --features fx-gpu --all-targets -- -D warnings`: **pass (0 warnings)**
- `cargo doc --workspace --no-deps` (`build.rustdocflags=["-D", "warnings"]`): **pass (0 warnings)**
- `cargo test --doc` across all 8 modified crates (`ftui`, `ftui-core`, `ftui-render`, `ftui-runtime`, `ftui-widgets`, `ftui-extras`, `ftui-web`, `ftui-showcase-wasm`): **88 passed, 0 failed**
- Targeted crate/integration suites: `ftui` `readme_snippets` (`--all-features`, `27/27`), `ftui` `agent_shell_plain_pty` (`5/5` passed, `1` ignored), `ftui-core` `inline_mode` (`31/31`), `ftui-render` `render_certificate` + `budget` (`244/244`), `ftui-runtime` (`--features telemetry`, `216/216` `terminal_writer` + `budget_slow_frames_liveness` + `reactive_bindings_e2e` + `telemetry`), `ftui-widgets` (`228/228`), `ftui-extras` (`--features forms,pty-capture,fx-gpu`, `33/33` + `1` ignored + `1/1` `--ignored` GPU parity in `0.60s` + `1/1` `FTUI_REQUIRE_GPU` panic test), `ftui-web` (`287/287`), `ftui-showcase-wasm` (`77/77`), `ftui-harness` `proptest_flicker_invariants` at `PROPTEST_CASES=20000` (`21/21` in `530.67s`).
- Non-Cargo gates: `make gates` (`reachability`: 476 modules / 23 allowlisted; `claims`: 167 rows / 109 proven / 358 refs; `env-docs`; `close-audit`: 0 enforced failures; `baseline-benches`: 0 unresolved; `workflows`; `repo-facts`), `render_todo_bead_map.py --check`, `render_perf_readme.py --check`, `capture_tools_test.sh` (`7/7`), `check_close_evidence.py --self-test`, `showcase-host.test.mjs` (`6/6`): **all pass**.

### Remaining Verified Gaps (Tracked in Open Beads)

- **Host-dependent / external verification still unexecuted on this Linux host:** Windows `wlap` / native console (`.6.5`, `.6.6`, `.36.*`), live `zellij` execution for `bd-271h1` & `bd-e6bdy` (`zellij` not installed locally), OS screen-reader AT bridge (`.13.10`/`.13.11`), real browser visual/Playwright acceptance (`.29.5`/`.29.7`/`.29.8`/`.29.9`), and full 166/166 PTY E2E triage (`.6.17.*`, `.6.18`).
- **Architectural & release/infra gaps filed or tracked:**
  - `bd-d5lro`: DECSTBM asynchronous resize race (reproduced on non-tmux `VirtualTerminal`).
  - Newly tracked in this wave: stale `frankentui.com/web` (`bd-6bx3o`, `v0.10.0` `9bd2760d` vs `v0.11.0`), `docs/perf/baseline_2026-10-19.md` / `render_perf_readme.py` provenance refresh after `opt-level = 3` (`bd-gy2jc`), live `Program` G49 `Buffer::reset_for_frame` 100%-dirty defeat (`bd-n1e59`), and `RCH_CARGO_WRAPPER_BYPASS=1` incompatibility with RCH shim v9 across `.config/dsr-quality.yaml` and verification scripts (`bd-o56er`).
  - Owner-decision & deletion-gated items remain untouched under Rule 1 (`.49.3`, `bd-qicyr`, `bd-gqit2`, `bd-5h57k`).

---

## Current assessment: 2026-10-14, at v0.9.0 (`3d570fea`, delta since `befbd247`)

### Verdict

Between `befbd247` and `3d570fea`, twenty-two commits closed 14 beads in the commit stream and this reality-check pass
closed 11 more verified done-but-open beads with full evidence (**25 beads closed total**), resolving:
- The headline multiplexer scrollback failure for `OverlayRedraw` (G48 `.47` — 25/25 real `tmux 3.6`, `screen 4.09.01`,
  and `zellij 0.43.1` cases green in DSR receipt `run:20261013T205310-251536`, plus bottom-relative UI row addressing
  `ansi::cup_from_bottom` and cursor re-anchoring across resizes in `b2a11250`, and 100,000-line G42 flagship journeys
  under real `tmux 3.6` in `0714956b` with height-only storms delivering 100,000/100,000 lines and 0 UI fragments).
- Unix `ProcessSubscription::pty(true)` child mode with process-group teardown (`.32.5`, `18a89454`, plus `.32.1`).
- Command-palette non-ASCII char-indexing panic fix (`.23.21`, `84884e25`) and `default-run = "ftui-harness"` (`.40.4`,
  `46d38967`, plus `.40.3` and `.40`).
- `EffectQueue` `max_queue_depth` admission cap (`.50.1`, `46d38967`), `LongPress` deadline wakeup without a tick rate
  (`.50.2`, `46d38967`), `ActionMapper` Esc-window key preservation (`90184f01`), and pinned `Cmd::tick` / `Cmd::batch`
  semantics (`.50.5`, `34539cc0`, `463e45d4`, `8aafe87e`).
- Test-flake fixes in `property_resize_never_panics` (`84884e25`), 8 `process_subscription` sleep-race tests (`18a89454`),
  and `pane_splitter_drag_pty_e2e` / `pane_terminal_adapter_drag_and_moved_share_motion_bookkeeping` (`34539cc0`).
- Reconciling and closing `.14.1` (`VirtualizedList` Fenwick default), `.13.4` (`accessibility_panel` live `A11yTree`),
  `.21.6`/`.21.7`/`.21` (G15 OSC 52 + editor), `.25` (G19 `Help` widget ranking), `.5.10` (`AGENTS.md` / `Makefile` /
  `docs/getting-started.md` / `docs/claims-ledger.md` truth sync in `33ecc957..3d570fea`), and `bd-3trh0`.

However, deep code inspection of the newly landed implementations and the surrounding runtime/render/text kernel at
`3d570fea` uncovered **five critical root causes and bug clusters** that keep the vision from being fully delivered:

1. **G49's certified-diff bypass has a deeper P0 root cause (`Program::render_buffer` -> `Buffer::reset_for_frame`).**
   Not only does `evaluate_render_certificate` (`crates/ftui-runtime/src/terminal_writer.rs:1055-1068`) return
   `NarrowToRows(0..height)` whenever `dirty_rows > 0` (routing every frame to `compute_certified_into`, which clones
   and sorts `rows: Vec<u16>`, ignores `DirtySpan`s and `TileDiffBuilder` SAT, and skips `scan_row_changes_blockwise`),
   **more fundamentally** `Program::render_buffer` (`crates/ftui-runtime/src/program.rs:7811`) calls
   `take_render_buffer` -> `Buffer::reset_for_frame` (`crates/ftui-render/src/buffer.rs:1214-1240`) -> `self.clear()`
   -> `self.mark_all_dirty()` **before** `model.view(&mut frame)` runs. Because every frame starts with
   `dirty_rows = [true; height]` and `dirty_spans = [Full; height]` before widgets draw, **in real `Program` execution
   `dirty_row_count()` is ALWAYS `height` (100% of rows) and `span_coverage_cells` is ALWAYS `width * height` on 100%
   of frames!** `DirtySpan`s, `DiffStrategy::DirtyRows`, and `SummedAreaTable` only ever see `< 100%` dirty rows in
   synthetic unit tests and benchmarks that manually call `buffer.clear_dirty()`. Tracked in `.48` / `.48.2`.
2. **G48's `ScrollRegion` / `Hybrid`, `UiAnchor::Top`, and tmux width-shrink reflow paths still have edge-case defects (`.51`, `.42.8`).**
   - **First DECSTBM log overwrites `log_row` (`terminal_writer.rs`, `.51`)**:
     `reserve_inline_rows` (when the shell cursor starts at the bottom of a full screen) and `flush_pending_logs` (for
     logs queued before frame 0, or during resize / `InlineAuto` height changes while `scroll_region_active == false`)
     leave the newest pre-UI shell line or flushed log line sitting on `log_row = term_height - visible_height`. When
     `activate_scroll_region` sets `\x1b[1;{log_row}r`, the first subsequent DECSTBM `write_log_inline` moves to
     `\x1b[{log_row};1H` and writes the new log bytes **before** emitting `\n`, overwriting/splicing into the line on
     `log_row`. (`flush_pending_logs` solved this for `height == 0` by emitting `\r\n` *before* each line,
     but `write_log_inline` did not.)
   - **Missing `\r\n` normalization on `TerminalWriter::write_log*` and `LogSink` in DECSTBM mode (`.51`)**:
     Both pass `logical_line = false`, so under `scroll_region_active == true` multi-line strings emit bare `\n`
     (staircasing in raw mode) and partial writes without `\n` stay on `log_row` and get overwritten at column 1.
   - **`UiAnchor::Top` + `SanitizeMode::Raw` (`.51`)**: Skips single-line clamping at `row = term_height`, scrolling
     the top-anchored UI into terminal history when a raw log contains `\n`.
   - **tmux width-shrink reflow fragments (`.42.8`)**: When a tmux pane narrows, tmux reflows full-width CUP-written UI
     rows (including trailing padded spaces) into extra rows that leak into history (`flagship_journey_width_resizes`
     observed 35 fragment rows over 50 width+height resizes while delivering 100,000/100,000 log lines).
   - **`OverlayRedraw` full-UI repaint (`.51`)**: `flush_pending_logs` sets `self.prev_buffer = None` on every
     log-bearing frame, forcing a 100% UI redraw instead of shifting the diff baseline (Ambition Round 3).
3. **G26's `ProcessSubscription::pty(true)` breaks `/dev/tty`, `\r` progress bars, and `>4095`-byte stdin (`.32.6`).**
   - **No controlling terminal (`process_subscription.rs:648, 666`)**: Opens slave with `OFlags::NOCTTY` and calls
     `setsid()` in `pre_exec` without calling `libc::ioctl(0, libc::TIOCSCTTY as _, 0)` on the slave fd in the child
     (based on the false belief that `TIOCSCTTY` on the slave would touch the parent's host terminal). The child has
     no `/dev/tty` (`open("/dev/tty")` -> `ENXIO`), breaking `ssh`, `sudo`, `gpg`, `less`, and password prompts.
   - **`\r`-only progress output kills the child at 64 KiB (`880-899, 1840-1846`)**: `read_process_line` splits only
     on `\n`. Because `isatty` is true in PTY mode, CLI spinners/progress bars (`cargo`, `curl`, `pip`, `git`) emit
     `\r`-delimited updates without `\n`, accumulating in `line: Vec<u8>` until `MAX_PROCESS_LINE_BYTES` (64 KiB)
     triggers `LineTooLong` and `group.kill()`!
   - **Default slave `termios` leaves `ICANON` (4095-byte truncation), `ISIG`, and `IXON` enabled (`651-654, 1603`)**:
     Linux `n_tty` canonical mode truncates lines > 4095 bytes even though `try_send_line` allows 64 KiB; `0x1a` in
     piped stdin sends `SIGTSTP` to a session-detached group; and `close()` sends `0x04` (`VEOF`), which fails if the
     child entered raw mode or the line buffer is non-empty.
   - **F5 restart loses terminal size (`agent_shell.rs:778`)**: `StreamingHarness::restart_child` creates a fresh
     `ProcessControl::new()` without re-applying the last known `(width, height)`.
4. **CJK locale width calculation returns wrong widths for multi-codepoint emoji (`.31.11`).**
   In `crates/ftui-core/src/lib.rs:757-759, 807-809`, when `use_cjk_width()` is `true` (`ja*`/`zh*`/`ko*` locale or
   `FTUI_CJK_WIDTH=1`), `grapheme_width_with_cjk` and `display_width` call `UnicodeWidthStr::width_cjk(grapheme)`,
   which sums scalar `char` widths and skips `strip_vs16` — returning width **`8`** (instead of `2`) for `"👨‍👩‍👧‍👦"` and
   width **`4`** (instead of `2`) for `"👋🏽"`, corrupting cell layout and cursor positioning in CJK locales.
5. **Runtime contract and One-Writer gaps remain across `Program`, `StepProgram`, `RenderThread`, and `TerminalSession`
   (`.50.3`, `.50.4`, `.50.6`, `.33.4`).**
   - `Program::execute_cmd` (`program.rs:7104`) and `StepProgram::execute_cmd` (`step_program.rs:691`) check
     `if !self.running { return Ok(()); }` at the top of the command-stack loop, silently dropping sibling commands
     queued after `Cmd::Quit` in `Cmd::Batch` (e.g. `Cmd::batch(vec![Cmd::quit(), Cmd::log("bye")])`).
   - Final `render_frame()` on `Quit` (`program.rs:6429, 7338, 7425, 7566`) can still be skipped by
     `guardrails.check_frame` / `budget.exhausted()` or degraded by `conformal_predictor`.
   - `RenderBudget::next_frame()` (`budget.rs:1315`, `program.rs:7309, 7338`) feeds `self.start.elapsed()` (including
     startup and idle event-loop sleep time) into the PID controller and e-process on Frame 0 and on the frame after
     any guardrail-dropped frame; `BudgetController` shadows `FrameBudgetConfig` fields.
   - `InputFairnessGuard` (`program.rs:6744-6745, 6900`) never records `FairnessEventType::Tick` on ticks and clears
     `pending_input_arrival = None` after the first batch even when yielding mid-queue with more input waiting.
   - `StepProgram` (`step_program.rs:356-375, 727-729`) fires `Cmd::Tick(d)` immediately (0ms) on the first step, never
     invokes `model.subscriptions()`, and skips the final frame on `Quit`; `RenderThread` (`render_thread.rs:299`)
     applies `OutMsg::Resize` ahead of earlier `Log`/`Render` messages.
   - `TerminalSession` (`terminal_session.rs:565-614, 790-994, 1050`) writes setup/teardown/suspend/resume ANSI
     sequences directly to `io::stdout()` without acquiring `terminal_output_lock()`.

### What was run (2026-10-13 .. 2026-10-14)

All local commands ran against `befbd247..3d570fea` with `RCH_CARGO_WRAPPER_BYPASS=1`. DSR runs `20261013T174912-1105783`
(`frankentui-full-gates`, 5/6) and `20261013T205310-251536` (`frankentui-inline-scrollback`, 25/25 real mux + plain PTY)
are retained under `/data/projects/frankentui/tests/e2e/logs/` and `~/.local/state/dsr/logs/`.

| Check | Result |
|---|---|
| `make gates` (all 5 stdlib Python gates) | pass (~6 s): `reachability` (0 unreferenced, 44 allowlisted), `claims` (152 rows: **62 proven, 56 retracted, 29 pending-doc, 5 pending-code**, 116 proof refs valid, 11 experimental sections valid), `env-docs` (88 binary vars matched), `close-audit` (0 enforced failures), `baseline-benches` (21 resolved, 27 tracked exceptions) |
| `cargo fmt --check` | pass (both local and DSR `20261013T174912-1105783`) |
| `cargo check --workspace --all-targets` | pass (both local and DSR `20261013T174912-1105783`) |
| `cargo clippy --workspace --all-targets -- -D warnings` | pass (both local and DSR `20261013T174912-1105783`) |
| `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps` | pass (both local and DSR `20261013T174912-1105783`) |
| `cargo nextest run --workspace --no-fail-fast` | Local (`befbd247`): 26,288/26,293 pass; `property_resize_never_panics` capped at `2000x1000` (`84884e25`), 8 `process_subscription` sleep-race tests fixed (`18a89454`), and 2 pane motion/splitter load races fixed (`34539cc0`). Remaining 7 load-sensitive wall-clock assertions under `.6.39`; post-fix 6/6 DSR rerun tracked in `.6.37` |
| DSR `frankentui-inline-scrollback` (`run:20261013T205310-251536` at `c3940223` + `b2a11250` / `0714956b`) | **pass**: 25/25 real multiplexer cases (`tmux 3.6`, `GNU screen 4.09.01`, `zellij 0.43.1`), `agent_shell_plain_pty`, and 100,000-line G42 flagship journeys under `tmux 3.6` (100,000/100,000 lines delivered; 0 UI fragments on height-only resize storms; 35 width-shrink reflow fragments tracked in `.42.8`) |
| PTY, 45 screens (alt, deterministic, 2.5 s each) | 45/45 exit 0, no panic, alt enter = leave, cursor visible, ICANON/ECHO restored; `pty_canonicalize` renders show real UI |
| `FTUI_SYNC_OUTPUT=1` (alt dashboard, VFX, inline, agent_shell) | DEC 2026 brackets balanced (31/31, 189/189, 31/31, 5/5) |
| `cargo run -p ftui-harness` | Fixed in `46d38967` (`default-run = "ftui-harness"`) and guarded by `readme_cargo_run_commands_resolve_a_binary` (`84884e25`) |
| `readme_versions_match_the_workspace` | Extended in `32a97c22` to guard both `README.md` and `docs/getting-started.md` after catching 7 stale `0.7.0` pins in `docs/getting-started.md` |

### The five questions (at `3d570fea`)

1. **What works?** Kernel, facade, default backend selection, native terminal lifecycle (including SIGTSTP), inline
   `OverlayRedraw` scrollback transport across real `tmux`, `screen`, `zellij`, and plain PTYs (`run:20261013T205310-251536`,
   plus bottom-relative UI row addressing and cursor re-anchoring across resizes in `b2a11250`), sync output where policy
   allows it, the 45-screen showcase (including all 12 `TextPreset`s on the Presets tab), command-palette Bayesian
   scoring on ASCII and non-ASCII titles, `Help` widget ranking via `HintRanker` (G19 `.25`), OSC 52 clipboard
   commands/replies (G15 `.21`), `VirtualizedList` Fenwick default + `HeightPredictor` (`.14.1`), `accessibility_panel`
   live `A11yTree` rendering (`.13.4`), `EffectQueue` `max_queue_depth` admission cap (`.50.1`), `LongPress` deadline
   wakeup without a tick rate (`.50.2`), `ActionMapper` Esc-window key preservation (`90184f01`, `.50.5`), crates.io and
   GitHub release distribution at 0.9.0, and the deployed browser demo.
2. **What does not?**
   - Default-path diff optimizations: `Buffer::reset_for_frame` marks 100% of rows/spans dirty before `view()` and
     `evaluate_render_certificate` routes every frame to `NarrowToRows(0..height)` (G49 `.48`, `.48.2`).
   - DECSTBM / Hybrid first-log `log_row` overwrite, `write_log*`/`LogSink` missing `\r\n` normalization,
     `UiAnchor::Top` + `SanitizeMode::Raw` unclamped newlines (G48 follow-up `.51`), and tmux width-shrink reflow
     fragments (`.42.8`).
   - `ProcessSubscription::pty(true)` missing `TIOCSCTTY` (no `/dev/tty`), `\r`-only progress output killing the child
     at 64 KiB, `ICANON` 4095-byte input truncation, and F5 restart losing terminal dimensions (G26 follow-up `.32.6`).
   - CJK locale width calculation (`use_cjk_width() == true`) returning 8 for `"👨‍👩‍👧‍👦"` and 4 for `"👋🏽"` (`.31.11`).
   - One-writer rule: `TerminalSession` direct `io::stdout()` writes without `terminal_output_lock()`, task-panic
     `eprintln!`, `TerminalWriter` Drop raw write, and no-op lock on native-only builds (`.33.4` items 2–5).
   - Runtime contract details: `Cmd::Batch` dropping commands after `Cmd::Quit`; final `Quit` frame skipped/degraded by
     guardrails/budget/conformal gate; `RenderBudget::next_frame()` feeding idle sleep time into PID/e-process;
     `InputFairnessGuard` never recording `Tick` and clearing `pending_input_arrival` mid-queue; `StepProgram`
     firing `Cmd::Tick` at 0ms on the first step and ignoring `subscriptions()`; `RenderThread` reordering
     `OutMsg::Resize` (`.50.3`, `.50.4`, `.50.6`).
   - A 6/6 green native DSR `frankentui-full-gates` receipt and removal of the remaining 7 wall-clock test flakes
     (`.6.37`, `.6.39`), plus the remaining 4 E2E script audits (`.6.38`).
   - Shadow/lane validation (`.30.6`), OS accessibility bridge (`.13.10`), in-repo browser renderer (`.29.*`), and the
     remaining README truth pass items (`.5.8`, `.5.9`, `.5.11`).
3. **What blocks?**
   - `.6.39` (remaining 7 load-sensitive wall-clock test assertions) + `.6.37` (native DSR `frankentui-full-gates` rerun).
   - Owner answers in `.49.3` (browser renderer vendor vs rewrite, Shadow lane implementation vs retraction, file deletions).
   - None of the technical items (`.51`, `.42.8`, `.32.6`, `.48.2`, `.31.11`, `.33.4`, `.50.3`, `.50.4`, `.50.6`) is blocked by external dependencies.
4. **Would finishing every open bead close the gap?** Yes: every newly discovered defect from the `3d570fea` code audit
   is now tracked in `.51`, `.42.8`, `.32.6`, `.48.2`, `.31.11`, `.33.4`, and `.50.3`/`.50.4`/`.50.6` with explicit
   unit/proptest/PTY acceptance tests, and 11 done-but-open beads (`.14.1`, `.13.4`, `.40.3`, `.40`, `.21.6`, `.21.7`,
   `.21`, `.32.1`, `.25`, `.5.10`, `bd-3trh0`) have been closed with evidence so `br ready` and `bv --robot-triage`
   surface real work.
5. **What had no bead before this pass?** The DECSTBM `log_row` overwrite and `write_log`/`LogSink` CRLF bugs (`.51`),
   the `ProcessSubscription::pty(true)` missing `TIOCSCTTY` / `\r`-progress 64 KiB kill / `ICANON` truncation bugs
   (`.32.6`), the `Buffer::reset_for_frame` -> `mark_all_dirty()` root cause in G49 (`.48.2`), the CJK emoji width bug
   (`.31.11`), the `TerminalSession` unlocked `io::stdout()` writes (`.33.4`), and the `Cmd::Batch`-after-`Quit` /
   `RenderBudget::next_frame` idle-time / `StepProgram` / `RenderThread` bugs (`.50.3`, `.50.4`, `.50.6`).

### Vision checklist: rows that changed since 2026-09-08 (updated 2026-10-14 at `3d570fea`)

Rows not listed keep their 2026-09-08 status (historical table below). Bead prefix `bd-g00-root-epic-ewths`
omitted.

| # | Promise | 2026-10-14 status (`3d570fea`) | Evidence / owner |
|---|---|---|---|
| 1 | Inline scrollback, stable chrome | **WORKING in OverlayRedraw (tmux/screen/zellij/plain PTY + height resizes); PARTIAL in DECSTBM/Top/width-shrink reflow** — `OverlayRedraw` passes 25/25 real mux + plain PTY E2E (`run:20261013T205310-251536`) and 100k-line height-resize storms (`b2a11250`, `0714956b`); DECSTBM first-log overwrites `log_row`, `write_log*`/`LogSink` lack `\r\n` normalization, `UiAnchor::Top` + `Raw` skips single-line clamping (`.51`), and tmux width-shrink reflow splits full-width UI rows (`.42.8`) | `.47` closed; follow-up `.51`, `.42.8` |
| 3 | One terminal writer | PARTIAL — `EvidenceSinkConfig::check_terminal_ui_stdout` fixed (`46d38967`); `TerminalSession` direct `stdout` writes, task-panic `eprintln!`, `TerminalWriter` Drop raw write, and no-op lock on native-only builds remain | `.33.4` (items 2–5) |
| 4 | Restore terminal on exit/panic | WORKING for exits exercised (45 screens + examples + mux E2E, termios restored, final Quit frame rendered in inline mode); final Quit frame can still be skipped if guardrails/budget trip on that frame | `.47.6` closed; `.50.4` |
| 5 | Composable crates, add only what you need | **WORKING (proven)** — facade + default backend + individual crates verified | `V05` proven (`3d570fea`) |
| 6 | Accurate widget inventory | **PARTIAL** — `AGENTS.md` updated to 55 widget types / 70 impls (93 workspace-wide) in `cca992d1`; `README.md` generated counts tracked in `.5.8`, `.5.11` | `.5.8`, `.5.11` |
| 8 | Reproducible browser delivery | PARTIAL — live site matches manifest; `StepProgram` has `Cmd::Tick` / `subscriptions()` / `Quit` gaps; renderer only in git history | `.29.*`, `.50.6`, `.49.3` |
| 9 | Bayesian diff selection | PARTIAL — on by default, but `Buffer::reset_for_frame` marks 100% of rows/spans dirty before `view()` and `evaluate_render_certificate` routes every frame to `NarrowToRows(0..height)` | G49 `.48`, `.48.2` |
| 10 | BOCPD | DECIDED: opt-in after losing the differential replay 6/6 (2026-09-23) | `bd-h8l3d`, `bd-i25qn` |
| 12 | Anytime-valid budget monitoring | **NOT AS CLAIMED** — fixed λ; `RenderBudget::next_frame` feeds idle sleep time into e-process on Frame 0 / after dropped frames; README restates wealth/GRAPA | `.43.3`, `.43.5`, `.50.4`, `.5.8` |
| 15 | Allocation CUSUM + hover | PARTIAL — `README.md:1272` `TableState::hovered` contradiction fixed (`187894af`); allocation CUSUM OR vs AND wording in `.5.8` | `.5.8` |
| 20 | Width cache & Unicode width | PARTIAL — `display_width` bypasses S3-FIFO for most non-ASCII strings, and `use_cjk_width()` returns width 8 for `"👨‍👩‍👧‍👦"` and 4 for `"👋🏽"` | `.31.11` |
| 27/28 | Macro / simulator | WORKING; `Cmd::tick` / `Cmd::batch` pinned (`.50.5` closed); `Cmd::Batch` after `Quit`, `StepProgram`, and `SetTickStrategy` semantics still diverge | `.50.6` |
| 29 | Frame arena | WORKING (reset per frame); used by TextInput and the dashboard only | `.5.8` |
| 31 | Synchronized output | WORKING where policy enables it (brackets balanced); off in muxes by policy | PTY probe |
| 32 | Elm architecture `Model`/`Cmd`/`Subscription` | **WORKING (proven)** — `V32` proven (`3d570fea`), `.50.5` closed (`8aafe87e`); minor `Cmd::Batch`-after-`Quit` edge case in `.50.6` | `V32` proven; `.50.6` |
| 35 | Test infrastructure | PARTIAL — `property_resize_never_panics` (1.3s), 8 `process_subscription` races, and 2 pane motion/splitter races fixed (`84884e25`, `18a89454`, `34539cc0`); 2 of 6 E2E scripts fixed (`84884e25`); 7 wall-clock flakes and 4 E2E scripts remain | `.6.38`, `.6.39` |
| 37 | PID degradation | PARTIAL — PID (not PI); default floor `SimpleBorders`; `RenderBudget::next_frame` includes idle sleep time; `BudgetController` shadows `FrameBudgetConfig` | `.50.4` |
| 38 | Input fairness | PARTIAL — intervention inverted vs doc, `FairnessEventType::Tick` never recorded in `Program`, and `pending_input_arrival` cleared mid-queue | `.50.3` |
| 48/53 | Queue scheduling & EffectQueue backpressure | **EffectQueue backpressure WORKING (`V53` proven, `.50.1` closed)**; SRPT/Smith scheduler remains opt-in (`Spawned` default, aging 0) | `.50.1` closed; `.30`, `.5.8` |
| 49 | Inline strategies A/B/C auto-selected | **WORKING (`V49` proven)** — `OverlayRedraw` streams into scrollback (`46d38967`, `b2a11250`); DECSTBM `log_row` edge cases in `.51` and tmux width-shrink reflow in `.42.8` | `.47` closed; `.51`, `.42.8` |
| 52 | Lanes / shadow execution | **NOT IMPLEMENTED** — Shadow only logs; Legacy ≡ Structured | `.30.6` |
| 57 | Editor core + OSC 52 clipboard | **WORKING (`C12`, `C20`, `V57` proven)** — G15 `.21` closed with PTY E2E evidence (`3d570fea`) | `.21` closed |
| 60 | Gestures | **WORKING (`V60`, `S17` proven)** — `LongPress` wakes `effective_timeout` without a tick rate (`.50.2` closed); full `Program` event-loop wiring in `.24.1`–`.24.3` | `.50.2` closed; `.24.*` |
| 61 | Input protocols | PARTIAL — `ActionMapper` Esc-window key drop fixed (`90184f01`); DCS discarded, APC → Alt+_, SGR-Pixels unparsed | `.27.*` |
| 66 | Published libraries | WORKING at 0.9.0 (17/17 on crates.io); `docs/getting-started.md` updated to `0.9.0` and guarded by `readme_versions_match_the_workspace` (`32a97c22`) | `V66` proven; `.5.8` |
| 68 | Doctor verification | PARTIAL — `vhs`/`ffmpeg`/`ffprobe` prereqs documented in `AGENTS.md` (`cca992d1`); E2E fallback / codegen placeholders / coverage remain | `.28.6`, `.28.8` |
| 70 | Mandatory quality gates | **IN PROGRESS** — `.config/dsr-quality.yaml` has `frankentui-full-gates` + `RCH_CARGO_WRAPPER_BYPASS=1` across all tools (`33ecc957`); DSR run `20261013T174912-1105783` passed 5/6; needs green 6/6 receipt | `.6.37`, `.6.39`, `.42.6` |

New rows: 72 "README facts are generated, not typed" (`.5.11`); 73 "the truth gates are sound" (`.5.9`);
74 "the tracker reflects the tree" (G50 `.49` — `.49.1` closed, 11 beads reconciled under `.49.2` in `3d570fea`).

### Gaps and current status at `3d570fea` (bead prefix `bd-g00-root-epic-ewths` omitted)

| Gap | Severity | Status & Beads |
|---|---|---|
| G48 Inline log output must reach scrollback in every strategy | Critical → Follow-up P1/P3 | `.47` and `.47.1`–`.47.6` **CLOSED** (`46d38967`, `c3940223`, `2143a621`, `b2a11250`, `0714956b`, DSR `20261013T205310-251536`). **NEW `.51` (P1)** tracks DECSTBM first-log `log_row` overwrite, `write_log*`/`LogSink` CRLF normalization, `UiAnchor::Top` + `Raw` clamping, and scroll-aware diff baseline shift; **NEW `.42.8` (P3)** tracks tmux width-shrink reflow fragments |
| G26 `agent_shell` PTY child mode + process group | Major → Follow-up P1 | `.32.1` and `.32.5` **CLOSED** (`18a89454`, `3d570fea`). **NEW `.32.6` (P1)** tracks missing `TIOCSCTTY` (no `/dev/tty`), `\r`-progress 64 KiB child kill, `ICANON` 4095-byte truncation, and F5 size restore; `.32.2`–`.32.4` now unblocked |
| Verification receipt & test flakes | Critical | `.6.37` (`frankentui-full-gates` 5/6 green, all `.config/dsr-quality.yaml` tools now bypass RCH in `33ecc957`; needs 6/6 green receipt), `.6.38` (2/6 E2E scripts fixed in `84884e25`; 4 remain), `.6.39` (`property_resize_never_panics`, 8 `process_subscription` races, and 2 pane motion/splitter races fixed; 7 load-sensitive wall-clock tests remain) |
| G49 Default diff path bypasses span/SAT/block scans behind `reset_for_frame` + tautological certificate | Critical (P0 perf/arch) | `.48` epic; `.48.1` paired bench (+ §0.12 budgets), `.48.2` fix both `Buffer::reset_for_frame` (`mark_all_dirty` before `view()`) and `evaluate_render_certificate` (`NarrowToRows(0..height)`), `.48.3` default-path proptests, `.48.4` docs |
| G50 Tracker integrity and swarm restart | Major | `.49.1` **CLOSED** (`cd0fb5f2`); `.49.2` **11 done-but-open beads closed with evidence** (`3d570fea`: `.14.1`, `.13.4`, `.40.3`, `.40`, `.21.6`, `.21.7`, `.21`, `.32.1`, `.25`, `.5.10`, `bd-3trh0`); `.49.3` owner questions, `.49.4` freshness report open |
| G51 Runtime contract mismatches | Major | `.50.1` (`EffectQueue` bound), `.50.2` (`LongPress` deadline), and `.50.5` (`Cmd` semantics + `ActionMapper` Esc fix) **CLOSED** (`46d38967`, `90184f01`, `8aafe87e`); `.50.3` (fairness guard + missing `Tick` recording + mid-queue clear), `.50.4` (degradation floor + `next_frame` idle-sleep bug + `BudgetController` field shadowing + final `Quit` frame guardrails), `.50.6` (`StepProgram` `Cmd::Tick`/`subscriptions`/`Quit`, `Cmd::Batch`-after-`Quit` drop, and `RenderThread` `OutMsg::Resize` reordering) open |
| Truth gates & README/AGENTS accuracy | Major | `.5.10` **CLOSED** (`cca992d1`, `32a97c22`, `3d570fea`); `.5.9` (gate soundness), `.5.8` (README second truth pass), `.5.11` (generated facts) open |
| Shadow/lane validation does not exist | Major | `.30.6` (blocked on owner `.49.3`) |
| One-writer violations | Major | `.33.4` (item 1 fixed in `46d38967`; items 2–5 open including `TerminalSession` unlocked `io::stdout()` writes) |
| `cargo run -p ftui-harness` & G35 docs | Major (docs-facing) | `.40`, `.40.3`, `.40.4` **CLOSED** (`46d38967`, `84884e25`, `3d570fea`) |
| Doctor vacuous E2E / silent codegen placeholders | Major | `.28.8`, `.28.6` (`AGENTS.md` prereqs updated to list `vhs`/`ffmpeg`/`ffprobe` in `cca992d1`) |
| Widget features & palette non-ASCII bug | Minor | `.23.21` **CLOSED** (`84884e25`); `.23.22` (Presets tab 12 presets + `README.md` List/Tabs/Tree/TextArea/TableTheme/Table-hover fixed; dead `TableTheme.{padding,column_gap}` fields + ledger rows remain) |
| Width cache bypass & CJK emoji width bug | Major (correctness + perf) | `.31.11` (expanded to cover `grapheme_width_with_cjk` / `display_width` returning 8 for `"👨‍👩‍👧‍👦"` and 4 for `"👋🏽"` when `use_cjk_width()` is true) |
| Evidence/telemetry contract & experimental math | Minor | `.26.8`, `.43.5` |
| Executable vision scorecard; flagship journey acceptance | Major (ambition) | `.42.6`, `.42.7` (100k-line tmux journeys landed in `0714956b`; now also gated on `.51`, `.42.8`, and `.32.6`) |

### Ambition rounds and refinement (updated 2026-10-14 at `3d570fea`)

- **Round 1 (Vision vs Defect-Fixing)** verified that the 25/25 mux E2E receipt (`20261013T205310-251536`) and 100k-line
  tmux journeys (`0714956b`) proved `OverlayRedraw` and basic `--pty` (`isatty=True`), but did **not** exercise `/dev/tty`
  (`ssh`/`sudo`/`gpg`), `>64 KiB` of `\r`-only progress bars/spinners, `>4095`-byte canonical PTY input lines, or DECSTBM
  transitions after pre-frame-0 logs / full-screen shell output. `.32.6` and `.51` were filed and wired as blockers of the
  flagship journey (`.42.7`) and `.32.4` so the flagship acceptance test proves real interactive CLI tools under both inline
  strategies.
- **Round 2 (Drift Prevention)** closed the version-check blind spot in `crates/ftui/tests/readme_snippets.rs` by
  extending `readme_versions_match_the_workspace` to guard `docs/getting-started.md` alongside `README.md` (`32a97c22`),
  updated all remaining `.config/dsr-quality.yaml` `cargo` invocations to carry `RCH_CARGO_WRAPPER_BYPASS=1` and content
  fingerprints (`33ecc957`), synchronized `Makefile` and `AGENTS.md` on all 5 `make gates` checks (`cca992d1`), and
  advanced `docs/claims-ledger.md` from 58 to 62 `proven` rows (`3d570fea`, resolving every pending row that cited a
  closed owner bead).
- **Round 3 (High-Payoff Mathematics & Kernel Architecture)** traced why G49's Bayesian diff selector, `DirtySpan`
  interval union, and `SummedAreaTable` tile skip never fire in production: `Program::render_buffer` calls
  `Buffer::reset_for_frame` -> `mark_all_dirty()` before `view()`, making 100% of rows and spans dirty on every frame
  before `evaluate_render_certificate` even runs. `.48.2` now specifies fixing both the frame-start dirty reset (via
  double-buffered comparison or incremental 64-bit per-row fingerprinting against `prev_buffer`) and the certificate
  routing, while `.51` carries forward the scroll-aware diff baseline shift for `OverlayRedraw` so log-bearing frames
  do not force `prev_buffer = None` full UI redraws.
- **Five refinement passes (2026-10-14):**
  1. **Done-but-open reconciliation (`.49.2`)**: Verified every open bead in `.49.2` against `3d570fea` deliverables
     and closed 11 100%-complete beads with 80+ char `commit:`/`test:`/`path:`/`run:` evidence (`.14.1`, `.13.4`,
     `.40.3`, `.40`, `.21.6`, `.21.7`, `.21`, `.32.1`, `.25`, `.5.10`, `bd-3trh0` in `3d570fea`), unblocking
     `.14.2`–`.14.6`, `.13.5`–`.13.6`, `.32.2`–`.32.4`, and `.36.2`.
  2. **Root-cause accuracy**: Updated `.48`/`.48.2`, `.31.11`, `.33.4`, and `.50.3`/`.50.4`/`.50.6` with exact `file:line`
     root causes (`Buffer::reset_for_frame`, CJK `width_cjk` emoji bug, `TerminalSession` unlocked `stdout`,
     `Cmd::Batch`-after-`Quit`, `RenderBudget::next_frame` idle sleep time, `InputFairnessGuard` missing `Tick`,
     `StepProgram`, `RenderThread`), and created `.51` (G48 DECSTBM/Top bugs) and `.32.6` (G26 PTY `TIOCSCTTY` / `\r`
     progress / `ICANON` bugs).
  3. **Test-first & oracle coverage**: Every new/updated bug bead specifies its exact unit, proptest, and `vt100` / PTY
     oracle tests (`e2e_inline_mode_scrollback.rs` for DECSTBM `log_row` & `LogSink`; `process_subscription.rs` for
     `/dev/tty`, `>100 KiB` `\r` progress, and `>4096B` PTY stdin; `ftui-core` for CJK ZWJ/VS16 emoji widths).
  4. **Dependency hygiene**: Wired `.51` (`related` to `.47`, blocking `.42.7`) and `.32.6` (child of `.32`, blocking
     `.32.4` and `.42.7`), and verified zero dependency cycles (`br dep cycles`) and zero orphan allowlist/ledger
     references (`make gates`).
  5. **Gate & ledger convergence**: Verified all 5 `make gates` scripts exit 0 (`reachability`, `claims`, `env-docs`,
     `close-audit`, `baseline-benches`).

### Recommended execution order from `3d570fea`

1. **`.6.39` + `.6.37`**: Fix the remaining 7 load-sensitive wall-clock test assertions and record a green 6/6 native
   DSR `frankentui-full-gates` receipt (plus `--all-features` DSR lanes).
2. **`.51` + `.42.8` + `.32.6`**: Fix the DECSTBM `log_row` overwrite / `write_log` CRLF / `UiAnchor::Top` bugs in
   `terminal_writer.rs`, the tmux width-shrink reflow fragments in `.42.8`, and the `ProcessSubscription::pty(true)`
   `TIOCSCTTY` / `\r`-progress / `ICANON` / F5-resize bugs in `process_subscription.rs` & `agent_shell.rs`.
3. **`.48.1` → `.48.2` → `.48.3` → `.48.4` (G49)**: Stop `Buffer::reset_for_frame` from marking 100% of rows dirty
   before `view()` and route `evaluate_render_certificate` through the span/SAT/block diff path.
4. **`.31.11`**: Fix `grapheme_width_with_cjk` / `display_width` CJK emoji width calculation and S3-FIFO routing.
5. **`.33.4` + `.50.3`/`.50.4`/`.50.6` (G27 & G51)**: Finish One-Writer enforcement (including `TerminalSession`) and the
   runtime/web contract fixes (`Cmd::Batch` after `Quit`, `RenderBudget::next_frame` idle time, `InputFairnessGuard`,
   `StepProgram`, `RenderThread`).
6. **`.5.9` + `.6.38` + `.5.8` + `.5.11`**: Make the reachability/claims/E2E gates sound and complete the second
   README truth pass with generated counts.
7. **`.42.6` + `.42.7`**: Land the executable vision scorecard and complete the 100k-line flagship PTY/mux acceptance journey.

Owner questions (`.49.3`) unblock the browser renderer story (`.29.*`), Shadow lane validation (`.30.6`), and the
unreferenced-file deletions.

## Historical assessment: 2026-09-08, after publication of 0.7.0

**FrankenTUI is a working, published native terminal UI framework. It does not
yet deliver the full README vision. Publication is complete; comprehensive
verification, several complete user journeys, and the strongest mathematical
claims remain incomplete.** The September 6 distribution diagnosis below is
historical and must not drive another unnecessary release.

This assessment starts at main `0ae2c02e4ab5d24c680a9a14d1c756d407519142`.
The published product is the frozen, tagged commit
`798efa0bb746601cea78b75ad8bc859f738a6456`. Subsequent changes repair doctor
verification and, in the current execution block, connect optional Asupersync
task execution, bounded web input admission, explicit quit/replay recovery,
a buildable first-party browser renderer package, and eager local input
forwarding that prevents producer-queue eviction during browser bursts. Further
continuations connect log trust modes to model commands and the streaming
example, propagate screen effects and macro playback, and deliver browser logs
through quitting steps. The streaming example now launches a real child with
bounded subscription transport and optional typed stdin with FIFO/EOF handling;
the full subprocess application, including interrupt/restart and descendant
ownership, remains unfinished.
These changes are on main;
the published 0.7.0 artifacts remain the tagged source. All **905 lines of
AGENTS.md and 2,902 lines of README.md** were read afresh, along with both
original kernel plans, this complete prior assessment, and selected doctor,
pane, SDK and migration contracts. The September 6 full subsidiary-document
inventory remains historical evidence; this pass does not claim a second full
read of every subsidiary spec or all 1,077,726 tracked Rust lines. Fresh source
traces below check the consequential boundaries against the current tree.
CASS supplied the earlier release/planning context; current commits and retained
receipts, rather than session recollections, establish delivery. Additional
audit agents were unavailable during the initial assessment. IcyBarn later
reviewed the runtime and browser changes, identifying constructor diagnostics
and quit/replay lifecycle gaps. That review is source evidence, not an
independently executed browser or runtime test. The September 9 continuation
starts at `6439f3f9fd8e06680166e1f021884b2d8afc8145`; IcyBarn independently
inspected its source and Mac browser screenshot, while GreenLynx executed the
DSR builds and live browser tests. AGENTS.md then gained nine lines documenting
the observed browser-wrapper cleanup incident below.

DSR remains the only authorized build/verification/release path. No Actions
workflow, `act`, or DSR Actions-waiting command was used. The installed RCH and
UBS cleanup behavior remains incompatible with Rule 1, so neither was invoked.
The initial assessment changed documentation and Beads. The subsequent product
changes use retained native DSR checks and actual WASM/Node execution; those
results do not convert historical or unexecuted host checks into an aggregate pass.
The new browser package has now rendered the actual dashboard through WebGPU in
headless native Mac Chrome. Linux SwiftShader still produces a blank viewport;
physical mobile, IME, Safari and the complete browser matrix remain unproven.

### What the architecture actually delivers

The useful center is still the original kernel-first design: a model consumes
canonical events, updates state, and renders widgets/layout/text into a frame;
the cell buffer, diff and presenter produce terminal output through one writer.
The facade exposes these pieces as a usable library. Native `Program` abstracts
its event source while retaining `TerminalWriter` for output; the web
`StepProgram` is a separate host-driven execution path. The backend traits are
useful seams, but their existence does not mean all time, presentation and
execution already flow through one universal host implementation.

The tree has 20 workspace crates and 961 tracked Rust files. That size includes
tests, the large showcase and the doctor/migration/research machinery; it is not
a measure of delivered user value. The 45-screen registry is checked explicitly
at `ftui-demo-showcase/src/app.rs:7228`, while README still says 46. Experimental
runtime modules include flat combining, IVM, rough paths, SOS and additional
conformal monitors. A public standalone algorithm can be useful without an
in-tree caller, but its existence cannot substantiate automatic runtime use.

### The five questions, answered now

1. **What works?** The native kernel, facade startup, inline log presentation,
   substantial widget library, subscriptions, headless simulation and live pane
   interactions are real. Version 0.7.0 reached all established venues: six
   native binary archives, 17 crates, and 17 version-specific docs.rs pages.
   Actual default and slim registry consumers each passed both documented PTY
   journeys; both no-backend journeys returned the expected Unsupported error.
   The width-cache collision guard, conformal finite-sample boundary, private
   accessibility telemetry, pane reset/history fixes, and input/dirty-render
   repairs are shipped, not merely present in an unpublished checkout.
2. **What does not yet work completely?** Doctor's coverage gate still fails;
   the corrected determinism comparator now passes all six retained captures.
   Mac browser rendering and recovery now work in the exercised path, but do
   not establish a complete browser/GPU/IME/mobile journey. The accessibility tree does not reach an OS
   screen reader by itself. The flagship interactive subprocess example is
   absent; its underlying streaming boundary is unbounded. Full editor,
   widget/focus, RTL/formatting and supported-host commitments remain. Several
   README algorithm and guarantee claims exceed actual wiring or assumptions.
3. **What blocks completion?** Concrete integration work and trustworthy,
   source-bound acceptance. The immediate verification blockers are doctor
   coverage discovery/scope/deficits. Schema-aware determinism comparison was
   repaired and verified on September 8; the original failures remain retained.
   The native flagship needs bounded process streaming and cancellation; web
   and accessibility need actual host consumers. Controlled total-cost
   measurements are still required before claiming universal performance wins.
   More releases, speculative algorithms, or task closures do not supply these.
4. **Would completing the open Beads finish the vision?** Their G01–G47
   workstreams cover the identified vision, provided completion means the
   strengthened user-journey contracts and actual proof. Completing stale
   checklist text literally would not: critical tasks still described forbidden
   Actions jobs, unpublished 0.6.0, or never-built WASM. This pass replaces the
   critical DSR/WASM/doctor contracts and credits existing publication proof.
   Broader tasks remain open when their negative controls or host obligations
   exceed the release's evidence. Native milestone `.42.5` is deliberately
   stronger than publication task `.10.5` and remains open.
5. **What lacked ownership?** No additional vision workstream was needed.
   Browser overload already belongs to `.29.8/.29.9`, subprocess stream and
   descendants to `.32.1–.32.3`, live AT to `.13.8–.13.11`, mathematical
   assumptions to `.43.3/.43.4`, and total pane cost to `.44.1/.44.2`. Release
   work added the now-concrete doctor failures `.28.6/.28.7`. The new `.46`
   tracks only this bounded assessment, not a new product epic or feature.

### Accepted evidence and its limits

Evidence root: `/data/retained/ftui-release-20260908-greenlynx/`.
`release-audit.md` records the completed release first and labels its older
chronological entries. Receipts and failures remain retained. Each result below
belongs to its recorded source, toolchain, host and command; successful scoped
reruns do not erase an earlier failed aggregate.

| Boundary | Accepted observation | Remaining limit |
|---|---|---|
| Publication | [0.7.0](https://github.com/Dicklesworthstone/frankentui/releases/tag/v0.7.0) became public/latest at 17:03:52 UTC September 8. Fresh API read confirms 14 uploaded assets: six archives, six checksum sidecars, manifest and SHA256SUMS. All were independently downloaded and hash-verified during release. | GitHub's two generated source downloads are not additional native builds. Publication is not an aggregate quality verdict. |
| Platforms | Linux x64 GNU/musl and ARM64 GNU, macOS ARM64/Intel, Windows x64 MSVC. Actual version/help execution recorded; Linux ARM64 uses QEMU and Intel Mac uses Rosetta. | Windows startup/help does not prove the complete interactive console and cleanup matrix. |
| Registry | All 17 immutable 0.7.0 archives have checked registry hashes and VCS provenance; idempotent repeat and tokenless dry-run pass. Fresh `ftui` API read reports 0.7.0. Publisher receipt `frankentui-candidate-070-publish-resume/20260908T130001-4141401/receipt.json`. | The first publisher attempt failed after publishing core; it remains failed evidence. Broader poisoned-config/offline/receipt-portability proof in `.10.4` remains distinct. |
| Consumer/docs | Default and slim registry-only consumers: two real PTY journeys each pass. No backend: two EXPECTED_UNSUPPORTED outcomes. All 17 docs.rs pages pass after propagation, receipt `frankentui-candidate-070-docs-observation/20260908T130825-4178999/receipt.json`. | These examples do not spawn the missing flagship agent-shell child. Earlier 1/17 and 15/17 docs observations are retained failures. |
| Compiler gates | Final candidate macOS workspace formatting, all-target check, strict Clippy and strict rustdoc pass on `nightly-2026-08-31`, rustc `90850177249efe0321573c569aec5d12b257f8d6`. | No claim that every target/profile/feature gate passed in one complete run. |
| Workspace tests | Default aggregate: 25,405/25,407 pass, two fail, seven ignored. All-feature aggregate: 27,665/27,668 pass, three fail. Scoped timing/allocation reruns and the repaired executor test have separately recorded passes. | The original aggregates remain failed. A passing isolated test is not a passing workspace aggregate. |
| Terminal journeys | Release verification records 17 terminal E2E suites, 20 text-effects cases, 24 interactive showcase stages and paired traces passing after concrete source/fixture repairs. | Exact receipts identify each snapshot; do not relabel all as one final-candidate full test run. |
| WASM | Seven portable checks, actual showcase release WASM build, and two Node execution tests pass. Raw WASM SHA256 `04e7e653823f3246e3830e5ab042ec92d24a801fe6834b898dbae8ea8e7fd57d`; receipt `frankentui-candidate-070-wasm/20260908T030920-1646623/receipt.json`. | No browser JS packaging or real browser execution in that receipt. Size/export/negative-guard and current host delivery obligations remain. |
| Current runtime/web changes | DSR `frankentui-runtime-web10`, run `20edadf0-ca7a-41ed-8bb7-39bd8d2e0f3b`: workspace fmt/check/strict Clippy/strict rustdoc and feature-specific Clippy pass; web 335, runner 63, parity 15, runtime default 2,561 and Asupersync 2,569 test executions pass, all zero skipped. Full source manifest SHA256 `8a3ec39cc94b010aa96b87709202a2f87262896cfe9c66c57fca243dec7cbda5` is checked before/after. | This covers the changed suites, not every workspace test or host. The new public-constructor tests verify real task execution and warning/backend reporting; they do not prove Shadow or bounded shutdown. |
| Current web/WASM changes | DSR `frankentui-runtime-web8-wasm`, run `5b64cc07-b317-425b-9a16-48e8ff975d7f`: portable/feature checks, four actual WASM test bodies, release cdylib, generated Node bindings, admission/recovery exercise and HTML syntax pass. Transformed WASM SHA256 `253765553bc9ab6b742eceed57a393673eead681f4c77b64a7fe24cda08f03fc`; source manifest `b96425700854f7683971f0f0623b04b96031d4b5bd623be12c5f726fcebc9fea`. | Native10 differs only in native test expectations, a test-only line wrap, and tracking docs/Beads. Node is not browser/GPU/Safari proof. The retained, unreferenced `ftui-demo-showcase/src/wasm_runner.rs` is source maintenance, not a compiled consumer. |
| Quit/replay continuation | DSR `frankentui-replay4`, run `5c842c9c-3834-4c38-be1c-11d0132a199d`: all nine native stages pass, including workspace fmt/check/strict Clippy/strict rustdoc; web 344, runner 64, runtime 2,566 and parity 15 tests pass with zero skipped. `frankentui-replay4-wasm`, run `aed45dcb-9231-43da-a58d-b5a10b310c93`: all eight stages pass, including five actual WASM tests and generated JS quit-tail recovery. Both use source manifest `170a4adaf5c6a13fbf15861dcfb4c1650fc244c7d7852c7007c40cbaa88dce57`. | This proves explicit init/idle/quit boundaries, exact tail recovery, escaped Unicode and chain integrity on the exercised paths. Final HTML-only keyboard/zoom guards have separate DSR syntax receipt `frankentui-replay5-host/20260908T233057-3443332/receipt.json`, HTML SHA256 `7d4d292ae82b705e196045342ebeee1b36de769fac5cb9949774d455ce82d9cc`. Later browser observations are recorded separately below. |
| Browser packaging | DSR `frankentui-browser2`, run `4b5dffd3-a308-4adf-a8af-2f7730891712`: actual archived renderer and current runner build with the current dated toolchain and committed dependency locks. Source manifest `8ca1d9884c7b30f47cea27968bdf159a9d428d41ed414734c91e6c3b6d894261` passes before/after. JS/WASM signatures, source hashes and licenses are retained; imports agree with generated paths. | Repeated builds used a shared compiler cache, not independent clean-cache reproducibility. Historical renderer source emits one unreachable-call warning; it was not suppressed. Coherent whole-site rollback is not authenticated or rejected. |
| Browser consumer | DSR `frankentui-browser-mac2`, run `5ab3f997-8a6d-4660-bb7e-afd63347d318`: Chrome 153.0.8010.36, actual WebGPU init/frame/resize, visible compositor screenshots, exact Unicode quit-tail recovery and an actual keyboard-activated download pass. Missing JS, valid-JS integrity corruption, wrong renderer revision and incompatible ABI all reject. Test SHA256 `71c014fed7e40d3e71114ab4a09acae46bad66071f8f83836401216d262003b2`. | This ABI mutation changed multiple fields; final version-only mutation is a separate check. Linux Chrome 152 SwiftShader init/input passed but screenshots were white with GPU SharedImage errors. Physical input, IME, mobile/Safari, full feature rendering and lifecycle remain open. |
| Browser workspace gates | DSR `frankentui-browser-native`, run `8579c02f-a3e0-4ace-911b-85aa63f3acc0`: workspace fmt, locked all-target check, strict Clippy and strict rustdoc pass on the browser2 frozen source. | Cargo reports the existing `nix 0.28.0` future-incompatibility warning. No Rust code changed in this packaging block; prior Rust test receipts remain scoped to their source. |
| Browser | Fresh `/web/` HTTP 200; September 6 Chromium touch/mouse checks remain valid for their deployed host revision. | HTTP availability and earlier cell-text checks do not establish current WASM identity, GPU pixels, Safari or physical iPhone behavior. |
| Doctor execution | 2,691 tests pass with zero skipped; all 12 failure cases, six actual soak workflows, VHS snapshot smoke and replay pass after scoped fixture repairs. The repaired comparator passes all six retained workflows plus 40 comparison controls, report-reuse protection, three iteration guards and symlink replay. DSR `frankentui-doctor-comparator8`; script SHA256 `b44c7eae2b4f8f7830a5f8235405dcfa77cbbe37c9922eff0efb6158284495ee`. | This is a fresh comparison of existing captures, not new capture execution. All 410 retained inputs and earlier failed reports are unchanged. `.28.7` is repaired; coverage `.28.6` still blocks aggregate G22 acceptance. |
| Doctor coverage | Corrected export includes all 24 formerly omitted executed test objects and unchanged profiles. In the unchanged 307-file domain: 56.230% lines, 37.176% branches, 50.578% functions; 16 checks fail. DSR run `6bae7909-f9b3-4d88-8f5d-e80022741d34`. | Floors remain 89/69/86. Doctor-only diagnostics are not the gate; neither silent scope narrowing nor threshold reduction is a repair. `.28.6` owns this. |
| Performance | Buffer-fill scalar parity and the bounded Linux ten-row performance gate pass; retained table benchmark improves 275.44 to 70.55 microseconds. | Four runtime-only metrics are unmeasured. A macOS VFX p99 failure remains. G47 still needs equal-history total-cost and memory comparisons. |

### September 9 browser delivery and retained failures

The final package build is DSR `frankentui-browser3`, run
`711464b2-4699-4522-89e5-ff859d02a3b4`, exit 0. It runs
`bash build-wasm.sh NEW_OUTPUT` on the native Linux build host, targeting
`wasm32-unknown-unknown` with default package features, release profile and the
explicit WASM `ftui-extras` size override. The frozen full-source manifest is
`be3af5116d56df22d20e8ff05e00594a735d41b89cb2257bb7c5cfaa40bd9935`.
Both builds use `nightly-2026-08-31`, rustc
`90850177249efe0321573c569aec5d12b257f8d6`, and wasm-bindgen `0.2.127`.
The retained bundle includes generated JS and WASM declarations, exact package
hashes, compiler identity and the source-input digest; no sibling website
binary supplied this positive result.

The final live consumer is DSR `frankentui-browser-mac3`, run
`d5306ca4-ce32-4588-b693-c5fbc1820f74`, exit 0. Native Mac Chrome
`153.0.8010.36` loads the actual build3 site through
`node scripts/browser_showcase_smoke.mjs SITE NEW_EVIDENCE_DIR CDP_URL`.
The test verifies WebGPU-backed visible dashboard startup, resize from 960×640
to 800×500 at DPR 1, exact quit-tail Unicode JSONL, preserved recovery link after
zoom and an actual downloaded file activated by CDP Enter. Four planted
package failures reject: missing JS, changed valid JS with unchanged integrity,
wrong renderer source revision, and API-version-only incompatibility with all
other original contract fields preserved. The three compositor screenshots
pass the predeclared minimum of 16 interior colors (5,364/3,901/3,820); this is a
blank-screen guard, not a complete visual or performance oracle. The positive
journey has no uncaught exception; the four intentional faults retain theirs.

All paths below are under
`/data/retained/ftui-release-20260908-greenlynx/`:

- `browser3-site.tar`: SHA256
  `01657cdfd45cba98fbbe55f90fcdc9f4fa1bcf8e4903187ba7dc3135a1b44735`.
- `browser3-bundle/site/pkg/manifest.json`: SHA256
  `08a0175cff92178c430c142a99ad87468c0e1ac7ad172c7406402e43f79788b3`.
- `browser-mac3-evidence/evidence3/observations.json`: SHA256
  `4646ee31c71f7d0e4ba368ddcce34b4aac70eee0f87c5ecb5d94390bfeb02d03`.
- `browser-mac3-evidence/evidence3/resized.png`: SHA256
  `86867c2f0edfcb0f1c9d3a7175ba749f966accbdca1f339eee8f94a69998e240`.
- `browser3.sh/.yaml` and `browser-mac3.sh/.yaml` retain exact DSR commands;
  DSR receipts/logs are in `~/.local/state/dsr/quality-logs/` under those tool
  names. Their broken duration metadata is not timing evidence.

IcyBarn reviewed the final helper, HTML, both locks and smoke test and inspected
Mac captures. GreenLynx then executed the reviewed HTML/test hashes
`e94dea2467a032384374a41bcbe9df9e67b10302bc20940d3cb57b7dba133a0a`
and `54a1909b58436c8d1d5f7f766cfb166577c431d7c1e5de7115a6bbdd0d1b4805`.
Neither agent closes `.29.7`: its isolated validation and expanded host
acceptance remain incomplete. No new follow-up replaces those obligations.

Failures are part of this result. Initial lock-bootstrap verification was
invalidated by a moving source; the subsequent dependency-update attempt failed.
The manually aligned lock then built with `--locked`. The first browser smoke
timed out because its status-text oracle was wrong; frame records showed it
was not evidence of a GPU stall, and that initial diagnosis was retracted.
Linux's later white compositor output is a separate observed GPU path failure,
despite successful frame/input logs. Current tests inspect actual pixels.

The first browser attempt also invoked Playwright's recursive temporary
artifact cleanup on disconnect. GreenLynx discovered this too late to stop it,
disclosed the Rule 1 violation, replaced the adapter with direct Node CDP and
recorded the precise restriction in AGENTS.md. Retained profiles, logs and
screenshots survive; the removed temporary directory cannot be restored from
evidence. RCH and UBS were not invoked. This incident is not erased by later
passing checks. The historical renderer warning, Linux blank viewport,
producer drop-oldest/byte limits, graphemes, physical input/IME, device loss,
fallback and full mobile/Safari matrix remain explicit limits.

### September 9 local browser input continuation

Starting from `a1bf94026f0dfa921e32b2cf2a6fef9653f48d09`, a real Mac browser
reproduction dispatched `q` followed by 4,097 distinct Unicode pastes in one
DOM task. The unchanged host waited until RAF to drain the producer, which
evicted the leading quit from its 4,096-entry queue. The app kept running;
DSR `frankentui-browser-admission-baseline`, run
`b1945422-a433-4689-8399-725d7c22bcd0`, failed at
`quit survives producer count overflow`. This is an observed input-loss defect,
not merely the earlier source finding.

The host now forwards each producer call immediately into the bounded Rust
runner. It reports every normalized record's admission, including a synthetic
IME prefix accepted before its primary is rejected. Capacity retries present
each intermediate frame. A 768 KiB combined UTF-8 limit per producer input
object bounds paste/composition before encoding; an oversized composition
cancels stale preedit. Unused local VT-byte and IME-diagnostic copies are drained
and discarded explicitly. Rejection remains visible with logging disabled,
including after shutdown, while the accepted-tail download remains intact.

The final package build is DSR `frankentui-browser5`, run
`54973286-1de2-454f-899b-1952a1882faf`, exit 0, source-manifest SHA256
`f3ce230632cd8a18fbc566d3336241e9325f99cd179735233d99a31bc5f013f5`.
It uses the same pinned renderer, locks, exact dated toolchain, target and
features as build3. JS/WASM hashes are unchanged; the updated host SHA256 is
`3d3ef229c9fae17eb13c89e745b308edbd8174c146871981f7b6bd41842e490b`.
Workspace fmt, locked all-target check, strict Clippy and strict rustdoc all
passed under DSR `frankentui-browser4-native`, run
`5450afaf-58c3-4bd6-a351-0f0382b91729`, on manifest
`6ed25f0ae88597cefd28ee2929c7bd6987df03bc62652488ce71c72be38b5325`.
All Rust, dependency, toolchain and build-helper bytes match the final tree;
later differences are HTML, browser tests, documentation and Beads. This block
changes no Rust and does not claim a new execution of the prior Rust suites.

DSR `frankentui-browser-mac5`, run `3da81773-bd36-44b5-b8c6-4b7cdd2e885c`,
exit 0, runs final smoke SHA256
`c257a39a7f92f6b8b9b1159840f1724547675b4c5e46a0d4c7c44cefc59e8e76`
against the final host on Chrome `153.0.8010.36`, Apple M4 Pro/Metal. All nine
positive journeys and four loader negatives execute. The burst recovers
exactly 4,095 original pastes in FIFO order and explicitly rejects the two
later pastes. Partial composition recovers the accepted synthetic start.
Byte checks recover the complete 768 KiB Unicode paste, reject ASCII and
multibyte over-limit text, and preserve the exact accepted tail on pressure.
The drain/retry journey observes processed counts `[2, 2, 3]`, rendered flags
`[true, true, false]`, and each intermediate frame before the next admission.
Separate oversized IME update/end cases process start/update/cancel/quit
without committing stale preedit. Logging-off rejection preserves the recovery
href and bytes. Four actual compositor screenshots pass the unchanged
16-color guard (5,572/3,901/3,820/3,864); the retry screenshot was inspected.

Retained evidence under `/data/retained/ftui-release-20260908-greenlynx/`:

- `browser5-site.tar`: SHA256
  `6c718dbf99d819a1f45d90d25b5fb37a608be3e5b59c901fdd22c2cb662a5cc0`.
- `browser-admission-evidence/evidence5/observations.json`: SHA256
  `aa581e167bc0373bdf9e7ad3a3a9ae0454e5743e77d94abefbe2809fe508b898`.
- `browser-admission-evidence/evidence5/byte-retry.png`: SHA256
  `0a0b54443f3c09387b97a554230bb6d25cb2afa6351b79254a876ac05e5ae8f4`.
- `browser-admission-evidence/admission-baseline-evidence/` retains the failed
  old-host run. `browser5.sh/.yaml`, `browser4-native.sh/.yaml` and
  `browser-mac5.sh/.yaml` record exact DSR commands; corresponding receipts and
  complete logs remain under `~/.local/state/dsr/quality-logs/`. Invalid DSR
  duration fields remain unusable as timing measurements.

IcyBarn independently reviewed source and test assertions; GreenLynx executed
the browser checks. Review caught the initially invisible stopped rejection,
an old RAF-only documentation sample and potentially vacuous retry assertions;
all were corrected before this final run. No screenshot golden or tolerance
was changed. Synthetic DOM/CDP events are not physical IME/mobile proof. The
retry test checks processing counts, not each processed paste's semantic effect
inside the dashboard. Mobile helpers split some DOM text events into individual
key inputs, so the per-object text cap is not an aggregate mobile-event limit.
Standalone producer queue admission, remote auxiliary delivery, graphemes,
transport flood/reconnect, lifecycle and the full GPU/device matrix remain
unfinished in the original `.29.7/.29.8/.29.9` items. None is closed by this work.

### September 9 model log continuation

Starting at `eb837a6ceb2bf41f9e45fa65e392ea8194944346`, `.32.1` now carries the
existing `SanitizeMode` through `Cmd::Log`, native `Program`, simulator,
experimental `WasmRunner`, web `StepProgram`, and standalone `OutMsg::Log`.
`Cmd::log` remains the plain-text default; `log_sgr_only`, `log_raw`, and
`log_text` expose the other existing writer policies without another policy
type. The native writer filters before logical-line CRLF normalization and
isolates SGR state. Collectors retain filtered logical text without native
formatting. Code generation uses the default constructor, and the existing
streaming example now submits its generated messages to colored terminal
logging as well as its UI log viewer. Accumulation requires an active scroll
region with available log rows; overlay shows only the latest width-clamped
first line, and no log rows means no terminal log output.

The first frozen DSR candidate, `logcmd2`, passed 33 selected runtime tests
(including experimental and render-thread execution), 20 code-emission tests,
six actual wasm-bindgen tests in Node, and four real-PTY tests comprising
28 sessions. Workspace check, strict Clippy and strict rustdoc also passed;
formatting required four assertion-layout corrections. Both aggregate DSR
receipts were invalidated because local docs/formatting changed while the
remote frozen source ran. Those receipts are retained as failures, and the
corrected final source was then held unchanged for the successful final run.
Retained sources, wrappers, logs
and PTY captures live under
`/data/retained/ftui-release-20260908-greenlynx/`; the first candidate manifest
SHA-256 is `cb08ac491d0bbfa7b6227342813e3546e0201acc8cb07d97dd2657381aa7277c`.

Final `logcmd3` manifest
`2b86780197522ea9b4fc3caac7388849895fc78cba33121f4686e62f69f3406d`
passed native DSR `6d17b8cf-a091-4c54-af66-5a902a19b2f6` and WASM DSR
`8e6cfb48-ff64-42cc-9119-92cd2219b27c`. Both receipts bind unchanged local
state; full tracked-file manifests, including Cargo.lock, match before/after
on their frozen native hosts. All 65 selected tests ran: 33 runtime, two web,
20 code emission, four PTY (28 sessions), and six actual WASM. Workspace
format/check/strict Clippy/strict rustdoc and additional runtime
render-thread/experimental Clippy passed. The showcase WASM build and generated
binding admission/recovery checks passed. PTY raw bytes and reconstructed
terminal state are retained in `logcmd3-native-evidence.tar`; WASM logs in
`logcmd3-wasm-evidence.tar`. This is targeted test evidence, not a full workspace
test pass. The existing nix future-incompatibility notice remains visible;
DSR's malformed duration fields are not used as timing evidence.

IcyBarn's source review caught three weak draft assertions before execution:
Program construction reset the pre-established scroll region, a failed
initial render could impersonate the expected log-write error, and the first
OSC/newline case did not distinguish filtering order. The corrected PTY
journey observes model-owned chrome and the exact active scroll region before
sending the real key that triggers logging. The error model quits before any
render, and a CR/NUL/LF case detects reversed filter/normalization order.
Existing writer tests and the adversarial payload corpus remain intact.
Review is independent source inspection; GreenLynx owns the executions.

This completes the bounded command-mode integration step. It does
not establish `Program` dispatch through the standalone render worker,
macOS/Windows PTY behavior, or the original agent-shell journey. `.32.1` stays
in progress: bounded child stdout/stderr, partial and invalid-UTF-8 output,
stdin, descendant cancellation, restart, exact 10,000-line delivery and the
registry-consumer journey remain required. Source review also found that
`RunnerCore` transfers model logs to its host cache only while capturing
patches; a non-rendered Log-then-Quit step can leave logs inaccessible to
`takeLogs`. Repeated patch drains also replace undelivered cached logs.
Separately, `Screens::update` discards screen-returned commands before the
application can dispatch them. The continuation below addresses these concrete
browser/producer defects in `.29.8`; the lower-level `StepProgram` log tests
alone did not prove their host delivery.

### September 9 screen commands and browser log delivery

Starting at `e6723d74f930347ab82ea99e8acb97114d7de737`, screen updates now
return their commands through `AppModel`. The exhaustive conversion preserves
command structure, log policy, lazy task execution and task metadata. Event
results return to the originating screen even after navigation, bypassing
global shortcuts. Existing unit and Theme Studio no-op results remain explicit
no-ops. Macro playback dispatches events in runtime sequence, preserves their
effects, stops at quit and avoids recording playback again. The application
establishes its tick baseline before a dispatch's explicit screen timing.

`RunnerCore` retains undelivered logs across both patch APIs, drains live logs
even when a step quits without rendering, and leaves pending patches and frame
metadata intact. Model logs retain FIFO order; deferred pane logs follow them,
without a global chronology claim. Determinism Lab now owns its existing
1/2/3 strategy keys. Macro Recorder allocates five control rows plus borders,
making its status and recovery text visible. Nine existing text snapshots were
edited manually for that extra row and resulting panel shifts; comparison
rules and tolerances were unchanged.

The first browser baseline used a wrong feature-dependent screen index and is
**inconclusive about screen arrival**. It is not evidence for the missing-log
claim. Corrected `weblog-baseline2` uses the real command palette; its retained
screenshot visibly shows Determinism Lab after 14 processed events, followed
by a timeout waiting for the checksum log in the previous package. The final
package passes that identical harness. An initial native candidate also failed
formatting and two new assertions: one assumed Full instead of the actual
DirtyRows default, and the other exposed the clipped recorder status. The
first now explicitly selects Full; the latter's exact assertion remains and
the layout is fixed. All failed receipts remain retained.

Final full tracked-source manifest (2,497 files, including Cargo.lock):
`f5dc94f0cc3750a91d49f9c8d53d3021d0299902ed39759e2ad44b213c271f77`.
DSR receipts under `~/.local/state/dsr/quality-logs/`:

- `frankentui-weblog2-native/20260909T023455-483671/receipt.json`: all eight
  stages pass, including workspace fmt/check/strict Clippy/strict rustdoc.
  Tests: 20 selected screen/app tests (1,880 excluded), nine recorder snapshots
  (283 excluded), 12 existing recorder integration tests and all 68 runner
  tests. The existing integration helper does not execute returned commands;
  actual playback-effect evidence comes from the new `ProgramSimulator` test.
- `frankentui-weblog2-wasm/20260909T023455-483672/receipt.json`: six actual
  WASM tests, full first-party browser package build, generated bindings and
  admission/quit-recovery execution pass. These are 115 executed tests across
  the native and WASM selections, not the whole workspace test suite.
- `frankentui-weblog2-mac/20260909T023628-491950/receipt.json`: Chrome
  153.0.8010.36 on Apple M4 Pro/Metal passes ten positive scenarios and four
  loader-fault cases. Exact assertions observe one DirtyRows log, then ordered
  Full/DirtyRows/FullRedraw logs on a seven-event, non-rendering quit step.
  Positive journeys have no uncaught errors; injected loader failures retain
  their expected exceptions. Five compositor screenshots are retained.

All sources and results remain under
`/data/retained/ftui-release-20260908-greenlynx/`: `weblog2-source.*`,
`weblog-native-evidence.tar`, `weblog-wasm-evidence.tar`,
`weblog2-browser-evidence.tar`, and their DSR wrappers/configurations.
The final site archive SHA-256 is
`baf42d127fb3a7d6703e4095a0dda7ee69c47ca92499b0053fb353b3f3e2bdeb`;
browser observations SHA-256 is
`29b6227e187fcafe942bf023aecb76217b9b634be8b711aa63b8d4fb8e3375a5`.
The harness SHA-256 is
`3f62ae7712c7ba3536f4306e0403566b976845e56b9c622e575e8a2cdf9c1cec`.
Native and WASM manifests matched before/after, the local tree stayed frozen
through final receipts, and browser inputs were hash checked before/after.
Historical renderer and nix warnings remain visible. DSR duration fields are
still malformed and are not timing evidence. UBS/RCH remain unavailable under
the documented no-deletion constraints; DSR direct SSH builds were used.

IcyBarn independently reviewed source/assertions and manually edited the nine
snapshots; GreenLynx reviewed the diff and executed every cited check. This is
independent source review, not a second independent execution. The task-closure
test invokes the real lifted closure directly, without claiming asynchronous
scheduler integration. Browser evidence is JSONL console delivery through real
generated WASM and synthetic DOM input; it does not prove a visible log widget,
physical keyboard/IME/mobile operation, or output-flood backpressure. Logs
remain unbounded if the host does not drain them. Original `.29.7/.29.8/.29.9`
grapheme, lifecycle, transport and device/GPU obligations stay open. No new
release was made; these are post-0.7.0 changes on main.

### September 9 bounded subscriptions and real process streaming

Starting from `1e8a21ee`, `.32.1` now connects the existing streaming example to
actual child stdout/stderr, plain-text model logs and exit status. Run
`cargo run -p ftui-harness --example streaming -- --exit-when-child-exits -- seq 1 10000`.
No arguments retain the generated colored demo. Child arguments are passed
literally, stderr is labeled, and completion logs before quit. The example's
own exit status describes the TUI run, not the child's reported exit code.

`SubscriptionSender` replaces the public unbounded channel endpoint. All
subscriptions share 256 message slots; blocked sends preserve their message
and can be interrupted by cancellation. Each runtime iteration dispatches at
most 64 messages before returning to input/render work. A full batch requests
nonblocking input polling for the next iteration, avoiding a 100 ms idle wait
between batches. The queue plus one drained batch can retain 320 messages;
these are count limits, not limits on arbitrary message allocation or processing
cost. Per-producer scheduling fairness is not promised.

Natural child completion now waits for both pipe readers to finish forwarding
before admitting its final status, including after sustained backpressure.
Stop/timeout interrupts a blocked drain; a post-exit interruption reports the
observed exit and incomplete output. Terminal notification itself respects the
deadline. A full canceled queue can reject unsent output and final status;
already admitted messages remain queued, but a model choosing Quit need not
process its remaining queue. This is not a lossless cancellation contract.

Final DSR evidence uses all 2,497 tracked files, including Cargo.lock, with
manifest SHA-256
`8c34b648a84747a39d269b9ccf50ea4aad58030a0c7645fb5afa62c9691a2202`.
Native/WASM source manifests and the local held source matched before/after.
Both hosts used `nightly-2026-08-31`, rustc commit
`90850177249efe0321573c569aec5d12b257f8d6`.

- `frankentui-subqueue2-native/20260909T031435-748599/receipt.json` passes
  formatting, workspace all-target check, strict Clippy and strict rustdoc;
  94 runtime tests (1,882 excluded), 23 lifecycle/effect tests (none excluded),
  six trace-fixture tests (four excluded), two example tests and the example
  build. The existing file-watcher create/modify/remove test was deliberately
  excluded because its TempDir and explicit file removal violate Rule 1; it
  still compiled. This is selected verification, not a full workspace test run.
- `frankentui-subqueue2-wasm/20260909T031435-748597/receipt.json` passes portable
  web/showcase checks and six actual WASM/Node tests. No browser/GPU run is
  credited in this block. Total selected tests: 131 passed.
- Four actual Linux PTY journeys pass: exact ordered lines 1–10,000 plus one
  final status; stdout/stderr control-sequence attacks filtered by Strip with
  exit 7 reported after both lines; `q` during an infinite child flood with
  immediate-child absence observed before the test supervisor exits; and a
  no-probe-reply control exercising non-scrolling overlay output. Every journey
  observed raw mode and exact kernel termios restoration. Supported-region
  cases emulate the documented CPR9;1 response; every emitted LF belongs to a
  log record written with the 9-row log region active, leaving 15 chrome rows.
  This proves actual PTY byte delivery and lifecycle with declared protocol
  emulation, not physical-terminal rendering or descendant cleanup. The finite
  run took 3.19 seconds; observed quit latency was 2.4 ms in this one run, not a
  performance guarantee.

Retained evidence root: `/data/retained/ftui-release-20260908-greenlynx/`.
`subqueue1-source.*` and `subqueue2-source.*` preserve both candidates;
`subqueue-native-evidence.tar` and `subqueue-wasm-evidence.tar` retain command
results and PTY captures. The accepted driver is `subqueue2-pty.py`, SHA-256
`1483e73b3acd0bbe78a1199697ce33fc9537a2ff9d5361159659a7d729ba0aef`.

The first native receipt remains **failed**: formatting needed manual fixes,
and the initial PTY driver never answered the capability probe. The runtime
correctly selected overlay; the driver's accumulating-log parser and `q`
trigger did not match, so its flood run timed out. Its inherited sync-count
validator also rejected a harmless final disable. The corrected observer uses
boolean mode state with late-enable/nested-enable negative controls and a real
no-reply overlay case. Independent review caught a PID check after supervisor
release that could conceal a surviving child through SIGHUP, and an observer
that ignored unmatched newlines. Both were corrected before the final run.
Failures were retained, not converted into successful evidence. Existing nix
future-compatibility warnings remain visible; UBS/RCH remain unavailable under
their documented cleanup constraint. DSR direct SSH verification was used.

DustySalmon migrated callers and found/fixed the polling delay, with a real
Program-loop test proving 129-message FIFO delivery and intervening input/views.
Its observing event source is an explicit test double, not PTY evidence.
IcyBarn implemented supervised drain and reviewed the PTY observer. GreenLynx
reviewed both diffs and ran all cited verification. These are independent source
reviews and one coordinated execution, not independent duplicate proof.

At that revision, `.32.1` stayed in progress: line assembly had no byte bound
and invalid UTF-8/read failures silently ended a reader. The next continuation
addresses those two defects. Child stdin is closed, and cancellation kill/wait
errors and descendants still need stronger ownership. Inherited open pipes can delay
natural completion indefinitely without stop/timeout. Full agent-shell input,
interrupt/restart, published-consumer and host-matrix obligations remain open.

### September 9 bounded process lines and supervised output failures

The continuation after `e36a43f5` preserves complete UTF-8 line events up to
65,536 payload bytes. LF/CRLF are delimiters; an unterminated EOF line preserves
its trailing CR. The assembly buffer holds at most 65,537 bytes, alongside an
8 KiB read buffer and one in-flight payload per reader. Arbitrary mapper/model
allocations remain outside this bound. Invalid UTF-8 is checked on completed
lines or EOF, not independently on read chunks.

Oversized lines, decoding failures and read errors now reach the supervisor
through reader results, independently of a full model queue. Monitoring checks
those results while the child runs and during post-exit drain. Failure stops
forwarding, attempts immediate-child termination/reaping, and reports the
stream, cause, actual cleanup outcome and incomplete output in one Error.
Unsent output can be discarded on failure; a full canceled/timed-out queue can
still reject the terminal notification. This is bounded line transport, not
arbitrary partial-byte or binary streaming. The original `.32.1` remains open.

Final DSR source manifest (2,497 tracked files, including Cargo.lock):
`4c70a83a808867e0688acba9d1fd17d94f0361495051871253d66f62e8497e93`.
Native/WASM receipt source-before/source-after values match, and both hosts
used `nightly-2026-08-31`, rustc `90850177249efe0321573c569aec5d12b257f8d6`.

- Native receipt: `frankentui-proclines2-native/20260909T123722-3370490/receipt.json`.
  Formatting, workspace all-target check, strict Clippy and strict rustdoc pass.
  102 runtime tests pass (1,882 excluded), 23 lifecycle/effect tests (none excluded),
  six trace-fixture tests (four excluded), and two example tests. The file-watcher
  deletion test still compiles but is excluded under Rule 1.
- WASM receipt: `frankentui-proclines2-wasm/20260909T123724-3370791/receipt.json`.
  Portable web/showcase checks and all six WASM/Node tests pass. Total selected
  tests: 139; this is not a full workspace test execution.
- Seven actual PTY journeys pass: the four earlier scenarios plus one intact
  64 KiB line and separate invalid-UTF-8/oversized-line failures. Both failed
  children are absent before the PTY session leader is released. The unit/live
  tests additionally prove exact accepted-prefix preservation and immediate
  child reaping before draining a full 256-message queue for both error kinds.
  Read-fault injection is unit evidence. PTY evidence declares CPR9;1 emulation
  and proves kernel termios/byte delivery, not physical rendering or descendants.

Retained source, wrappers, captures and receipts are under
`/data/retained/ftui-process-lines-20260909-greenlynx/`. The first native candidate
remains failed for formatting and an unnecessary clone in a new test; both were
fixed manually without weakening assertions. IcyBarn independently reviewed
source/tests and the PTY observer; GreenLynx executed verification. This is one
coordinated execution, not independent duplicate proof. Review also corrected
memory accounting, specific error assertions, coverage of both full-queue
failures and command-stderr retention. UBS/RCH remain unavailable under their
documented cleanup constraints; existing nix future-compatibility warnings
remain visible. No new release was made.

### September 9 bounded stdin and the interactive streaming consumer

`ProcessInput` is a cloneable, single-use endpoint retained by the model.
Repeated subscription descriptors keep its generation ID and running child;
a fresh endpoint gives a new run an independent identity. Admission returns
the original text on Full, Closed or TooLong. The queue holds at most 16 boxed
UTF-8 payloads of 64 KiB, plus one being written. The worker appends LF without
normalizing embedded newlines. Explicit close seals admission, drains accepted
FIFO input, and delivers EOF. Acceptance is not child acknowledgment.

The existing streaming example enables `TextInput` with `--stdin`. Enter
queues a line and echoes it through sanitized `Cmd::log`; rejected drafts stay
visible. Typing `q` and bracketed Unicode paste reach the child. Ctrl-D requests
EOF and Ctrl-C quits; it does not forward SIGINT. Writer errors bypass model
queue backpressure and supervise immediate-child termination/reaping. Inherited
stdin can still leave a blocked worker after bounded joining, and an OS write
can deliver a prefix after cancellation. Draft/model allocations are not capped.

Final source manifest, including Cargo.lock and all 2,497 tracked files:
`79e2222369eacfdd77bf3f8962ae657e4637320e94b540b086e6a6ec76e36147`.
Both final DSR runs used the configured `trj` host, sequentially, and the exact
`nightly-2026-08-31` pin / rustc `90850177249efe0321573c569aec5d12b257f8d6`.

- Native receipt: `frankentui-stdin2-native/20260909T131647-3507669/receipt.json`.
  Workspace fmt/check/strict Clippy/strict rustdoc pass; 110 selected runtime
  tests pass (1,882 excluded), 23 lifecycle/effect tests (none excluded), six
  trace-fixture tests (four excluded), and seven example tests.
- WASM receipt: `frankentui-stdin2b-wasm/20260909T132126-3528115/receipt.json`.
  Web/showcase compilation and all six Node tests pass with Node 26.0.0 and
  checksum-verified wasm-bindgen 0.2.127. Total: 152 selected tests, not the
  entire workspace suite. The file-watcher deletion test is still excluded.
- Nine PTY journeys pass. The new roundtrip requires exact literal/Unicode
  replies, input echoes, EOF and exit accounting. The separate Ctrl-C case
  checks exactly two log records and reaping before session-leader release.
  Both observe raw/restored termios and retain the inline log region. CPR9;1
  is declared protocol emulation; this is not physical-rendering evidence.
  Native tests separately cover saturated stdin and a failed write with a full
  one-slot model queue; the latter observes reaping before draining that queue.

All source snapshots, wrappers, receipts and captures are retained under
`/data/retained/ftui-process-input-20260909-greenlynx/`. Receipt source states
and log hashes match. The first native attempt failed formatting and a
deprecated atomic method; both were corrected manually. The first WASM host
became SSH-unresponsive during compilation; only our local build connection
was ended, so its remote completion is unknown. Its failed receipt is retained.
The replacement host's first preflight selected system Node 22 through the
restricted PATH; selecting its installed Node 26 fixed that setup error without
relaxing checks. DSR duration fields remain malformed and are not timing proof.

DustySalmon implemented the consumer, GreenLynx the runtime and verification,
and IcyBarn independently reviewed source/tests and the observer. Review replaced
an allocator-address identity proposal with generations and strengthened the
quit observer's exact-output assertion. No existing test was weakened. UBS/RCH
remain unavailable under the documented deletion constraint; no Actions ran.
At this checkpoint, original `.32.1` remained in progress with signal/restart, partial-byte output,
descendant ownership, full CLI/log/link behavior and published-consumer/host
acceptance intact. This increment does not create a new release.

### September 9 supervised interrupts and same-command restart

`ProcessControl` now gives each run a shared generation, PID/status snapshot
and one pending interrupt independent of stdin and model queue capacity. The
supervisor owns Unix SIGINT delivery; Linux requires a retained pidfd and refuses
numeric-PID fallback. Sent means OS acceptance, not handler acknowledgment.
Closed admission is separate from confirmed child reaping and output completion.

The existing streaming consumer attaches control in every command mode. First
Ctrl-C requests an interrupt; a second distinct press within two seconds quits.
Repeats are ignored and exactly two seconds starts another request window. F5
restarts after the current terminal event and confirmed cleanup, retaining the
log/draft and creating fresh control/input handles. Generation tags reject every
old process event before mutation. Final interrupt feedback precedes terminal
status even when a short run finishes before the 250 ms status poll.

Verified code is committed in `97c958c6` and `b6d6076f`, with the complete tested
snapshot at `95f7558f547534ead316f322fc89f9adfe9289c1`. Its 2,497-file manifest is
`7c2516e1ef5f8273fa40e5e29bbd7e0af91c46c45e105e6c9a5508ba5192525f`.
Final DSR receipts are `frankentui-control2b-native/20260909T141013-3820816` and
`frankentui-control2-wasm/20260909T141049-3825376`. Both used the configured `trj`
host sequentially, pinned nightly/rustc, and an isolated copy of that commit.
Source states and log hashes match. All required workspace fmt/check/strict
Clippy/strict rustdoc and web/showcase WASM checks pass. The 164 selected tests
comprise 117 runtime (1,882 excluded), 23 lifecycle/effect, six trace-fixture
(four excluded), 12 example and six Node/WASM tests. The deletion-test exclusion
is unchanged; this is not the full workspace suite or other-native-host proof.

All 12 PTY journeys pass, including actual handler acknowledgment with continued
stdin, interrupt-then-quit, and restart both with and without stdin. They check
exact child records, the restart boundary, permitted control feedback, raw and
restored termios, and immediate-child absence before releasing the retained
session leader. Native tests additionally prove interrupts after EOF, refusal
without a pidfd followed by child survival, and reaping with both queues full
before model drain. Synthetic timing/status tests are labeled as such. CPR9;1
is declared protocol emulation; no physical-rendering or descendant proof is claimed.

Artifacts and all four receipts are retained under
`/data/retained/ftui-process-control-20260909-greenlynx/`. Candidate1 failed only
formatting, corrected manually. Candidate2 passed every command but DSR rejected
its moving-revision aggregate: an outside commit operation advanced shared main
during verification. Every file still matched the tested manifest. The final
native rerun and WASM run used an isolated, retained copy of the committed source.
Neither failed aggregate is reported as passing. DSR duration fields remain
malformed; existing nix future-compatibility warnings remain visible. UBS/RCH
remain unavailable under their documented deletion constraints; no Actions ran.

DustySalmon implemented the consumer and reviewed final wiring; IcyBarn added
runtime tests and reviewed the observer; GreenLynx implemented control and ran
DSR. Review caught missed terminal feedback and overly broad control-row filtering;
both were corrected before final proof. Original `.32.1` stays in progress:
partial-byte output, descendant ownership, unchecked kill/wait failure reporting,
full CLI/log/link behavior and published-consumer/host acceptance remain. No new
release was made. A successful immediate-child interrupt does not settle those gaps.

### September 9 checked process cleanup and late restart readiness

Timeout, cancellation, pipe failures and monitoring errors now share checked
immediate-child cleanup. `Killed` requires an accepted kill and observed reaping
(SIGKILL on Unix); failed or unconfirmed cleanup stays an error. Foreground
reaping after an accepted kill has a 500 ms budget. Rejected kills never lead
to a blocking foreground wait. The first wait error persists across cleanup:
without a retained process handle, no later wait, signal or background handoff
can act on that numeric PID. This fixes a review-found hole where a later poll
could discard the earlier ownership uncertainty.

Where ownership remains safe, a background reaper can finish late cleanup.
Thread-start failure is reported; a later wait failure is logged and leaves
restart disabled. The streaming example keeps only its status poll after an
unconfirmed terminal error, then enables F5 when reaping is confirmed. It
preserves the error, log, counters, generation and draft and never restarts
automatically. Descendants and unkillable-process lifetime remain outside this
guarantee; the budget limits foreground reaping, not total output drain.

Final proof uses the 2,497-file manifest
`132448a95cf939ff489fdae801f758a47f9199f18a04c2ee4d3725ac2848b3e5`,
in an isolated checkout of base `46e687ac` plus the frozen tracked changes.
DSR receipts `frankentui-cleanup2-native/20260909T151448-4135253` and
`frankentui-cleanup2-wasm/20260909T151651-4143564` have matching source states
and verified log hashes. All required workspace formatting/check/strict
Clippy/strict rustdoc and web/showcase WASM checks pass on configured `trj`
with the exact pinned nightly. The 172 selected tests comprise 123 runtime
(1,882 excluded), 23 lifecycle/effect, six trace-fixture (four excluded), 14
example and six Node/WASM tests. This is not the full workspace suite.

Six new runtime tests cover live SIGKILL/reaping, retained natural exit status,
an expired helper deadline, real stdin-gated background reaping, external
reaping through a pidfd, and injected sticky-error refusal on a real no-pidfd
child. Independent exact-child waits detect hidden reaping and lingering
zombies. This host recovered exit 67 through its pidfd; the actual ECHILD/ESRCH
branch did not execute. The injected error, zero-deadline and background-helper
tests are explicitly separate from real kernel-failure proof. Two synthetic
consumer tests establish late polling and preserved historical failure state.
All 12 unchanged PTY journeys pass, with raw capture hashes, exact records,
termios restoration and immediate-child cleanup assertions checked. CPR9;1
remains declared protocol emulation, not physical-rendering proof.

Evidence is retained in `/data/retained/ftui-process-cleanup-20260909-greenlynx/`.
Candidate1 failed formatting only; every other native gate passed. Manual
formatting corrections are the sole difference in candidate2. Independent
review also corrected the initial kernel-specific ECHILD test assumption before
execution. Failed artifacts remain available. DSR duration fields are malformed
and receive no timing credit; the existing nix future-compatibility warning is
retained. Installed RCH/UBS remain unavailable under the deletion constraint;
DSR/direct SSH and manual review were used. No Actions or new release ran.
Original `.32.1` remains in progress for partial-byte output, descendants,
full CLI/log/link behavior and published-consumer/host acceptance.

### September 10 child log-mode selection

The streaming consumer now exposes `--log-mode=sanitized|sgr-only|raw`
(also `--log-mode VALUE`) and `FTUI_AGENT_SHELL_LOG_MODE`. CLI overrides the
environment, including malformed environment values; sanitized remains the
default. Invalid or repeated options fail before application startup. The
environment setting applies only to child output, and an explicit option
requires a command. The status bar shows the selected policy, which survives
F5 restart. Only child stdout/stderr receives that policy: the viewer and
generated input/control/status logs stay sanitized. Raw remains trusted,
potentially disruptive terminal output over the existing UTF-8 line transport.

DSR receipt `frankentui-logmode2-native/20260909T221849-1868641` passes all nine
commands on `trj` with pinned `nightly-2026-08-31`. Its isolated base is `8dff3f10`
plus the frozen changes; all 2,497 source files match manifest
`1f5119b5fc260bc16651fa12d6916a37313648ff28e377b6aebeb9e5fc9fc2ab`.
Workspace formatting/check/strict Clippy/strict rustdoc pass. Selected tests:
129 sanitizer (1,726 excluded), 211 writer/sink/command (1,794 excluded), and
18 consumer. Two existing writer tests that remove evidence files were
explicitly excluded under Rule 1. This is not a full-suite or cross-platform run.

Seventeen real PTY journeys pass: the previous twelve plus default filtering,
CLI override to sanitized, CLI SGR over invalid environment, environment SGR,
and explicit raw. Exact child records bind SGR colors to the intended text and
verify line resets; planted clear/cursor/alternate-screen/OSC commands are
absent in filtered modes. An OSC title probe reaches only raw. Five real
startup-negative invocations verify exact safe parser diagnostics and no
completed child marker. PTY captures retain termios restoration, per-record
scroll-region checks and declared CPR9;1 emulation; they are not physical
terminal rendering evidence. Unit tests separately cover non-Unicode
environment, sanitized viewer cells, restart persistence and stale messages.

Evidence is retained in `/data/retained/ftui-log-mode-20260910-greenlynx/`;
native archive SHA256 is
`d36ae0907a5d18260189bed4842cc3ae4e18f7cdf10537943720a2f9e1676d68`.
Candidate1 failed four formatting locations only, manually corrected before
the final rerun. Independent source/observer review strengthened the new
assertions before execution; it does not constitute independent execution.
DSR duration fields remain malformed and the existing nix future-compatibility
warning remains visible. RCH/UBS deletion restrictions still apply; no Actions,
WASM run or release occurred in this increment. Original `.32.1` stays open
for the facade example, remaining CLI/status/link features, partial-byte output,
descendant ownership and published-consumer/host acceptance.

### September 10 session controls and compact inline frames

The streaming consumer now accepts `--ui-height=N` (3–65,535; its existing
default remains 15) and `--exit-after-ms=N`, with
`FTUI_AGENT_SHELL_EXIT_AFTER_MS` as the deadline fallback. CLI values override
the environment; invalid or duplicate options fail before application startup.
Zero exits during init before starting the child. Later deadlines remain active
after child exit, while the generated demo is paused, and across F5 restart.
They are cooperative session limits, not hard child-reaping deadlines; a cutoff
can omit queued output and the eventual child status.

The status line adds normalized record bytes, stderr records and elapsed run
time. Byte counts include one newline per received record, not original pipe
bytes. Elapsed time freezes when the model receives a terminal event; F5 resets
run metrics while preserving the session deadline. Compact layout reserves
status, input and hint rows before allocating the viewer. Independent review
also found that fixed inline rendering allocated the configured height even
when the terminal was shorter. `TerminalWriter` now clamps its frame hint to
the actual terminal height; an actual headless `Program` regression asserts
seven exact frame sizes through shrink/grow resizes, including normalized
one-cell frames for zero-sized terminal input.
This headless test is distinct from the fixed-size PTY journeys below.

Final DSR receipts `frankentui-session2-native/20260909T231022-2200325` and
`frankentui-session2-wasm/20260909T231407-2199879` pass on configured `trj` with
the exact pinned nightly. Their isolated base is `daaa55b1` plus frozen changes;
all 2,497 tracked files match manifest
`afbbdf6f967061609de0c95b2e28b301e4d13cfae5784991a23e10d411f45cf3`.
The source, config and receipt log hashes were checked. Another committer
landed implementation commits `740be12e` and `fd1bf7bb` during verification;
current source at `b801a124` matches the complete tested manifest.
Workspace formatting/check/strict Clippy/strict rustdoc and web/showcase WASM
checks pass. The 372 selected tests comprise 129 sanitizer (1,726 excluded),
215 runtime/Program (1,791 excluded), 22 consumer and six Node/WASM tests.
The two known writer tests that remove evidence remain explicitly unexecuted
under Rule 1. This is not the full workspace suite or the full host matrix.

All 24 real PTY journeys and 13 startup-negative cases pass. The previous 17
journeys remain, with compact 10,000-line/stdin cases, idle/flood/finished/paused
deadlines and zero-init added. Exact scrollback regions use row 21 for three-row
chrome and row 9 for the default 15 rows in a 24-row PTY. The pause oracle checks
the actual status row, complete ordered generated batches and no generated logs
after pause; a viewer marker alone cannot pass it. In live idle/flood cases,
immediate-child cleanup is observed before releasing the retained PTY session
leader, so session teardown cannot masquerade as consumer cleanup. Captures
retain exact records and termios/mode
restoration assertions. CPR replies are declared protocol emulation, not
physical terminal rendering evidence.

Evidence is retained in `/data/retained/ftui-session-controls-20260910-greenlynx/`;
native/WASM archive SHA256 is
`cae3e3ef4335b56bda3ea3134f159e0d5ccfa7ee3a1cfb411210c7387213014b`.
Candidate1 failed formatting and one Clippy `collapsible_if` check; manual
formatting and an equivalent let-chain fixed both without suppressions.
Its first pause oracle was too permissive; independent review strengthened it
before the successful candidate2 execution. Failed artifacts remain retained.
The first receipt's config hash predates adding candidate2 entries; the original
prefix was reconstructed separately and matches that hash. Its source and log
hashes remain valid. Final receipt config hashes match the retained current
configuration. DSR duration fields remain malformed and receive no timing
credit; the existing nix future-compatibility warning remains visible.
RCH/UBS deletion restrictions still apply; no Actions or new release ran.
Original `.32.1` remains in progress for the facade example, links and remaining
original behavior, partial-byte output, descendants and consumer/host acceptance.

### September 10 first-hyperlink initialization

Tracing the remaining link consumer exposed a public API defect:
`LinkRegistry::default()` did not reserve slot zero, so its first valid
registration returned the no-link ID. `Default` now delegates to `new()`.
The expanded constructor test checks the first target, rejection, deduplication,
reuse, clone independence and clearing. A new LogViewer/Frame/diff/Presenter
test checks exact linked and plain cells, OSC 8 target/text/close sequences,
and plain output when hyperlink capability is disabled. `TerminalWriter`
already used `new()`; this fixes callers using `Default`, not an observed
failure in the existing streaming example.

DSR receipts `frankentui-link4-native/20260910T003307-2657156` and
`frankentui-link4-wasm/20260910T003416-2657133` pass all required workspace and
affected WASM gates on `trj` with the pinned nightly. The 2,497-file manifest is
`1d2e635e141dd4c8a909b264ca6e6782aeddb5829a8d373e1d1c91b648e2753a`;
source stability and config/log hashes were verified. The 703 selected tests
comprise 408 renderer (1,447 excluded), 62 viewer (3,303 excluded), 205 writer
and sink (1,801 excluded), 22 streaming and six Node/WASM tests. The two known
writer tests that remove evidence remain unexecuted under Rule 1. This is
in-memory emission proof, not a new PTY run, physical-click test or full suite.

Baseline `link0` reproduces the constructor's returned-ID-zero failure. Its
widget test did not execute because my test accessed a private capability
field; the public constructor corrected that compile error. Review briefly
suggested a wrong link-close sequence, then retracted it after tracing emitted
spaces; the original exact assertion was restored before execution. `link3`
passes every behavior/lint/doc gate but fails one formatting location; `link4`
changes only that line layout and passes. Draft snapshots `link1` and `link2`
were not executed. Evidence is retained in
`/data/retained/ftui-first-link-20260910-greenlynx/`, including earlier failures.
Malformed DSR duration fields receive no timing credit; the existing nix
future-compatibility warning remains. RCH/UBS restrictions still apply; no
Actions or release ran.

Automatic child URL linking remains open. A bounded recent-URL list alone
cannot bound the persistent registry, and recycling an ID still present in the
previous frame can hide a changed target from the cell diff. Any managed
retirement must preserve IDs referenced by presented/pending frames and bound
new admission. Existing wrapping/search-highlight paths also flatten link
spans. None of these separate behaviors is claimed fixed by the constructor
change; the new test covers explicit spans in the unwrapped viewer.

### September 10 bounded automatic child hyperlinks

The streaming example now recognizes literal HTTP(S) targets in clean child
stdout/stderr records and renders explicit link spans in its unwrapped viewer.
The original child log command and its selected trust mode are unchanged.
Each record admits at most 32 link occurrences, each target at most 4,096 bytes;
records containing original control characters remain plain after sanitization.
Prose punctuation stays visible outside the target. This is conservative token
recognition, not a complete URL validator or automatic URL opening.

`LogViewer::retain_links_for_last_lines(200)` expires only link metadata from
older records, preserving text, style, filtering/search state and the existing
10,000-record history. The example also opts into
`App::new(...).with_hyperlink_limit(200)`: the runtime admits at most 200 distinct
IDs per frame and retains at most 400 registry slots. It pins the last successful
presentation before each actual render, allowing unused and abandoned-frame
URLs to retire without aliasing IDs during a diff. Unmanaged registries retain
their existing behavior. Applications opting in must register URLs during every
view instead of caching numeric IDs. The lower-level registry can pin additional
pending buffers; slot exhaustion leaves new links plain.

The new tests exercise exact cell/link behavior, bounded registry growth,
pending roots, repeated abandoned renders, changing destinations beneath the
same visible labels, borrowed-write failure recovery, metadata expiry, parser
boundaries and stale process generations. The Program test manually discards
an actual rendered buffer; it does not induce a timed budget overrun. The new
writer fault starts before any successful presentation. Prior writer tests
separately cover failure with an existing baseline. The PTY observer retains
the previous 24 journeys and 13 startup checks and adds clean/tainted HTTP(S)
output with supported and disabled hyperlink capabilities. Its added oracles
require exact stdout order, allow stderr interleaving, bind each emitted target
to its visible literal URL, and require links closed before logs and teardown.

Final `auto4` source passes 718 selected native tests: 417 renderer, 65 viewer,
208 runtime/writer and 28 streaming-example tests. Workspace formatting,
all-target check, strict all-target Clippy, strict rustdoc and the actual
consumer build pass. DSR's `frankentui-auto4-native/20260910T141410-1868589`
aggregate receipt remains **failed** because its new PTY observer was wrong;
the individual stage results are retained. The corrected observer's separate
`frankentui-auto4-pty3/20260910T143022-1936544` receipt passes all 26 real PTY
journeys and 13 startup cases using the identical consumer binary. The
`frankentui-auto4-wasm/20260910T142414-1915082` receipt passes the web/showcase
WASM checks and six actual Node WASM tests, for 724 selected native/WASM tests.

All runs use configured host `trj` and pinned `nightly-2026-08-31`
(`rustc` commit `90850177249efe0321573c569aec5d12b257f8d6`). The 2,497-file source
manifest is `a41021a57955d004cb93294ef82a62d9b7a6e86a32d51df62ebdba22fba74cf9`;
consumer SHA256 is `e1543928bcd288d5a8c33b057ffd7bdc7ae77fbbddfc62c6edfb23d2ea760506`.
Final observer SHA256 is
`19e33f149ca50c59feec5d9818ebd47a2d5f80aa073104e074c0faaf3da89776`.
Archives, scripts, immutable configurations, raw PTY captures and successful
and failed receipts are retained under
`/data/retained/ftui-auto-links-20260910-greenlynx/`. The remote evidence archive
has SHA256 `7bd54e111776f8878cca31adceb3a1c28a47f28543a16014498059da8628a22d`.
Later report/Bead edits do not alter the tested code. DSR's malformed duration
fields provide no timing evidence.

Failure chain: `auto0` stopped at formatting; `auto1` exposed two new test API
mistakes (indexing `Buffer` and assuming `StyleFlags: Default`), corrected to
`set_raw` and `StyleFlags::empty`. `auto2` failed a new writer assertion that
incorrectly treated a failed buffered write as rollback. Independent review of
the pinned standard-library source confirmed that retry can flush the previous
serialized frame before repainting. The corrected test checks the exact emitted
target sequence, final terminal cell target and closed scope before Drop.
`auto3` stopped at formatting that assertion. `auto4` then passed all Rust gates
and tests but failed the added observer's immediate-close assumption; `pty2`
accepted SGR reset but still rejected a demonstrated cursor move before close.
Both captures and presenter-source reviews show nonpainting transitions, with
no extra linked text. Observer 3 checks every scope, exact labels and target
set; it permits only SGR0 and in-bounds CUP after the literal label. Synthetic
negative controls reject extra text, conceal styling, malformed/out-of-bounds
commands, nested or missing closes, wrong targets and log leakage. Replay of
the retained failed captures was a comparison; the later PTY3 run is the live
process evidence. No existing test assertions, goldens or acceptance conditions
were weakened. These oracle mistakes cost avoidable reruns; they are not product
defects or additional delivered features.

This is a selected suite, not full-workspace test execution. Renderer, viewer
and runtime filters respectively exclude 1,447, 3,303 and 1,801 tests, including
the two known file-deleting writer tests prohibited by Rule 1. Those tests still
compile under the all-target gates. Existing `nix 0.28` future-compatibility
warnings remain visible. PTY CPR replies are explicitly emulated; no physical
terminal click, browser pixel or expanded host matrix is claimed. RCH and UBS
remain unavailable under their documented deletion constraints; verification
used DSR with retained direct SSH execution and manual review. No Actions ran.

Original `.32.1` remains in progress: the facade `agent_shell` example,
partial-byte output, descendant ownership and original consumer/host acceptance
remain. Wrapped/search-highlighted links and physical terminal clicking are
not established by this work. These are development changes after 0.7.0,
not a new release.

### September 10 unterminated child prompt previews

The streaming consumer opts into `ProcessSubscription::partial_output(true)`.
Growing cumulative UTF-8 prefixes enter the model queue before the reader waits
for more bytes; rendering happens asynchronously. Each stream keeps its own
sanitized preview, with the most recent nonempty one visible in the feedback row
at both normal and compact
three-row heights. Control and input-error feedback takes priority. Completed
lines clear their preview and enter the existing log/counter path exactly once;
terminal status and restart clear both previews, and stale generations are
ignored. Preview text never gains automatic links, including in raw log mode.

The default subscription remains complete-line-only. The new option participates
in automatic subscription identity. The reader retains incomplete UTF-8 scalars
and a possible CRLF delimiter, preserves original controls for whole-prefix
sanitization, and uses the existing 64 KiB line limit and interruptible queue.
Earlier prefixes may be visible before a later malformed or oversized read
fails. Cumulative copying can add work for slowly dribbling output. This solves
prompt visibility; byte-transparent fragment logging, arbitrary binary output,
forced child flushing and interruption of blocked OS reads remain absent.

Final `prompt1` passes 63 process-subscription tests, 31 streaming-example tests
and six actual Node WASM tests: 100 selected native/WASM tests. Workspace
formatting, all-target check, strict all-target Clippy, strict rustdoc, the
consumer build and web/showcase WASM checks pass. Seven new runtime tests and
three consumer tests cover boundaries, real stdin handshakes,
default-disabled behavior, backpressure cancellation, terminal/restart state,
safe compact rendering and feedback precedence. The new PTY observer retains
all 26 prior journeys and 13 startup checks, adding two prompt handshakes that
send input only after exact text/counters appear in a completed terminal frame.
Its fixed 24-by-80 terminal observer has synthetic positive/negative controls;
it is not a general terminal emulator or physical display proof. All 28 real
PTY journeys and 13 startup checks pass. Each added journey preserves the exact
seven completed log records, restores termios and confirms the immediate child
is gone before releasing its supervisor.

Successful DSR receipts are
`frankentui-prompt1-native/20260910T160546-2389718`,
`frankentui-prompt1-pty/20260910T160945-2412789` and
`frankentui-prompt1-wasm/20260910T161006-2414533`. They use configured host `trj`
and pinned `nightly-2026-08-31`, rustc commit
`90850177249efe0321573c569aec5d12b257f8d6`. The 2,497-file manifest is
`38aae95662cc3e3f8162871ab839e0c16d386eea4b267a1b16bb4ca9a08bb34b`;
consumer SHA256 is `46ce36fcfa7e12915158cf5a79a555e40017bb4cc6f42aa5e100ac03185a2cbc`.
The identical observer used for the failed baseline and successful candidate has
SHA256 `770b972eff666c482f1c85f61c016338072bc5d14bb55cb083bf783998f12f3c`.
Source archives, raw terminal captures, scripts and all five successful/failed
DSR receipts are retained under
`/data/retained/ftui-partial-prompts-20260910-greenlynx/`; its remote-evidence
archive has SHA256 `391eed544dae437c7a42d2ff776b9f7c9279386aa7d294e46f50f8f195c7578c`.
Later report/Bead edits and the tutorial's clarification that rendering is
asynchronous do not change tested Rust source.

This selection excludes 1,953 other runtime library tests. The known deleting
writer/watcher tests were not executed; all-target gates still compile them.
Existing `nix 0.28` future-compatibility warnings remain visible. CPR replies are
emulated; no full-workspace suite, physical-terminal or expanded host matrix is
claimed. Malformed DSR duration fields receive no timing credit. RCH and UBS
remain unavailable under their documented deletion constraints; verification
used retained DSR direct SSH execution and manual review. No Actions or release
ran.

The pre-feature binary fails both new journeys at input stage zero while the
prior 26 pass; no reply is sent before a prompt appears. Child alarms end the
missing-preview cases after eight seconds, with termios restored and children
gone. `prompt0` then stopped at three formatting differences in new runtime
tests; these were corrected manually without changing assertions. During final
review root incorrectly announced a combined-conceal weakness based on an
earlier observer draft. Inspection and synthetic controls against the exact
executed observer confirmed it already rejected `1;8m` and `0;8m` while allowing
color values of 8. That claim was retracted; no observer change or additional
terminal run was needed. It is not a fixed product defect.

Staging failures are also retained: root's `git clone --local` failed on a
cross-filesystem hard link and Git removed its incomplete destination, contrary
to the no-deletion rule. No project/source archive was lost. Root replaced that
route with explicit retained copies. A subsequent `/tmp` quota failure left an
incomplete checkout, preserved in place; verification staging moved to
`/data/retained/ftui-partial-prompts-20260910-greenlynx/`. New snapshots use
fail-fast explicit copies and retained extraction. Concurrent commits captured
portions of the shared changes, including the final formatting correction;
combined Rust source matched the frozen candidate. Those commits were not
individually verified or rewritten.

Original `.32.1` remains in progress for the facade example, byte-transparent
partial logs, descendant ownership and original consumer/host acceptance.

### September 10 public-facade agent shell

`cargo run -p ftui --example agent_shell -- -- cat` now selects the named
reference application through default-feature `ftui`. It requires a child
command and defaults to sanitized logs, enabled stdin and three rows of chrome.
It stays open after the child's final output; `q`, Esc or Ctrl-C quits, and F5
restarts after confirmed immediate-child cleanup. `--exit-when-child-exits`
selects automatic exit. The executable assembles `App` itself through `ftui`
imports and never directly writes terminal output.

The existing streaming model, configuration and all 31 original tests now live
once in the native `ftui::agent_shell` module. This deliberately expands the
facade to include a reusable reference-application component; its library
documentation names that role. Configuration accepts explicit arguments and
environment values, without reading globals or opening a terminal. Private
state remains inside the model. The old streaming executable independently
assembles the same model with its generated-demo, fifteen-row and opt-in-stdin
defaults. Its facade dev-dependency enables only `runtime`, preserving the
standalone harness's existing Crossterm backend; the new canonical executable
uses the facade's default native backend on Unix. No source include crosses a
package boundary and no facade dependency on the verification harness is added.

The complete original test-module prefix is byte-identical, including helpers
and assertions. Two shared-model tests add canonical defaults/overrides and
Esc after exit; two executable tests use only `ftui` imports to check the actual
three-row input and missing-command boundary. The old streaming target no
longer owns duplicate tests; its executable build and original real PTY suite
remain required. Root's independent source comparison confirmed the preserved
31 tests, not just their names or count.

Final `shell2`, manifest
`a7e693b0c41cfc2987b5a609ad511f0445cf5ebc27fc6895c902377e2e6a5cb7`,
passes 90 facade/model tests, two canonical-example tests and six actual Node
WASM tests: 98 selected tests. Both executables build; workspace formatting,
all-target check, strict Clippy and strict rustdoc pass. An isolated consumer
with only default-feature `ftui` as a source dependency checks successfully and
has no harness dependency. Cargo's package-file listing includes both the new
module and example. Headless/runtime-only facade WASM builds and existing
web/showcase WASM checks pass; the native subprocess module is intentionally
absent on WASM.

Successful DSR receipts are
`frankentui-shell2-native/20260910T192034-3162070`,
`frankentui-shell2-pty/20260910T192336-3179478` and
`frankentui-shell2-wasm/20260910T192414-3182841`. All use configured host `trj`
with `nightly-2026-08-31`, rustc commit
`90850177249efe0321573c569aec5d12b257f8d6`. Canonical executable SHA256 is
`f086cd4a48da767cb3f0cff1e5b9910d2adb041b8dc32eebb39f3d59db2189ce`;
streaming executable SHA256 is
`46d6d16870a814d47ccda51dba4c965a86a6d3ab80f812f6c34b5417d6deed21`.
Final observer SHA256 is
`9489e58993053349f7c2f885d15ab3e59cd7547dae4c7adeec12f72fb667516b`.
Source archives, raw captures, scripts and successful/failed receipts remain
under `/data/retained/ftui-agent-shell-20260910-greenlynx/`; the remote evidence
archive has SHA256 `af678a367b1f8bd4438bc87630ebf40c003112080022f92f8b4c9cb2daaf57c1`.
Only later report/Bead records differ from the verified 2,499-file snapshot.

`shell0` was retained but not executed: review corrected the new harness
dependency's default features before building. `shell1` passed 90 facade/model
tests, two executable tests, both builds, isolated default-ftui-only consumer
compilation, package-file inclusion, fmt, workspace check and strict Clippy,
then failed two new module rustdoc links. Explicit qualified targets correct
those links without suppressing the documentation gate. The failed aggregate
receipt remains failed despite its passing constituent stages.

The terminal observer preserves all 28 earlier streaming journeys and the
original 13 startup cases. Five new journeys exercise the canonical executable
without stdin/height flags: ordered 10,000-line output, sanitization, two prompt
handshakes, interrupt/restart and remaining open for Esc after exit. Four
startup cases reject a missing command before terminal output. Independent
review found a new observer race that could record Esc before processing an
already-ready exit notification. Two readiness guards correct it before any
live execution. All 33 real PTY journeys and 17 startup checks pass. The canonical
10,000-line case records exactly 10,001 logs including final status; prompt
replies follow the observed frames and preserve seven exact completed logs;
restart observes two distinct immediate children and their absence before
supervisor release. Termios and terminal-mode restoration pass. The Esc claim
is a completed exit frame and no observed exit notification for 250 ms before
the key, not atomic causation or physical pixels. CPR remains explicitly
emulated, and the observer implements a bounded ANSI subset.

This is selected native/WASM execution, not the full workspace test suite or a
broader physical-host matrix. RCH and UBS remain unavailable under their
documented deletion constraints; DSR used serial retained SSH execution and
manual review. No code, assertion, threshold or snapshot was changed to evade
a failing gate. Existing `nix 0.28` future-compatibility warnings remain visible;
malformed DSR duration fields receive no timing credit.

Original `.32.1` remains in progress. Descendant ownership, byte-transparent
partial logging, original consumer/host acceptance and named tracing remain.
The current input echo explicitly reports queue admission as `[stdin queued]`;
stderr retains its existing plain prefix, and the three-row editor remains
unbordered so its only row stays usable. These are explicit differences from
the original presentation details, not silently completed acceptance items.
Package-file inclusion and an isolated source dependency are not a newly
published crate or a registry-consumer proof. No release or Actions ran.

### September 10 interruptible Unix process pipes

`ProcessSubscription` now makes only the parent-owned Unix pipe endpoints
nonblocking. Readiness polling preserves immediate data/space wakeups while
checking cancellation at most one 50 ms poll later, subject to scheduling.
Would-block does not become EOF, `write_all` keeps the exact unwritten suffix,
and canceled writes return an error that stops its retry loop. The existing
line parser, bounded queues, partial previews and child wait/kill ownership
remain unchanged. A syscall can still race cancellation and deliver a prefix.
Non-Unix pipes retain their existing blocking behavior.

Three new Linux tests join the 63 unchanged process tests. A live negative
control restores blocking mode and confirms that the same worker-completion
observer rejects it until peer cleanup. The positive run releases both output
workers while the child keeps its endpoints open, without converting pending
prefixes into completed lines. A full 4 KiB stdin pipe releases its writer
before the child reads; the child receives exactly the already-written 4,096
`x` bytes, no LF or duplication, with its own endpoint still blocking.

The actual-descendant test runs in an isolated exact-test subprocess. Only that
test process enables adoption; production gains no global subreaper. After the
leader is reaped with exit 42, cancellation removes both worker TIDs and parent
pipe descriptors while the descendant remains alive. The descendant then
observes broken pipes before its fixture release permits exit 7 and exact-child
reaping. Two accepted lines remain exact, held prefixes never become EOF lines,
and the terminal error retains `Exited(42)` and incomplete-output context.
These Linux tests require visible `/proc` kernel wait symbols. Arbitrary
blocking message callbacks, descendant termination/reaping by the runtime,
and non-Unix pipe cancellation remain outside the proven behavior.

Frozen candidate `pipe1` has source-manifest SHA256
`ac34c04a7bfaf4026b723cd9659452e396dfc2b4266271f75ac0d3ba74e35cbf`.
Its 66 process, 90 facade/model and two canonical-example tests pass: 158
selected native tests; the isolated rerun is the same descendant test, not an
extra distinct case. Both examples, package-file inclusion and the isolated
source consumer pass, as do workspace formatting, all-target check, strict
Clippy and strict rustdoc. The unchanged 33-journey/17-startup PTY suite also
passes against both new binaries, including exact 10,000-line delivery,
interactive input, prompt previews, restart and terminal restoration. This is
selected Linux execution, not a full workspace test run, broader host matrix,
registry-consumer proof or physical-terminal rendering. CPR remains emulated.

DSR receipts are `frankentui-pipe1-native/20260910T212050-3856266` and
`frankentui-pipe1-pty/20260910T214311-4042637`, using configured host `trj`
and exact `nightly-2026-08-31` rustc
`90850177249efe0321573c569aec5d12b257f8d6`. Runtime source SHA256 is
`a7bebc910e8e1f8eef5402d77f1e0b41de646c2c747a12f0d43bf8df71eaf304`;
canonical binary SHA256 is
`11e8685b5a790ee714655e12d09fd2d32a78f5fd5fdd886006789365d64bf68f`;
streaming binary SHA256 is
`6992ece42e6c4fe17c35e73e5d64f4e46472bafa1ac623cee714d8b9f4495ae8`.
Retained scripts, snapshots, receipts and raw captures live under
`/data/retained/ftui-process-pipes-20260910-greenlynx/`; evidence archive SHA256
is `0891a7eac2d6e642554345bc09a1d9dd4f0f110c7b8b2f66c0c0effb535e4d9f`.
All 33 capture hashes and the receipt config/log/source bindings were checked.
The explicit per-file manifest identifies the source; DSR's Git fingerprint
did not distinguish the two formatting candidates and is insufficient alone.
Only later report/Bead records differ from the tested 2,499-file snapshot.
Existing `nix 0.28` future-compatibility warnings remain visible. Malformed DSR
duration fields receive no timing credit. RCH and UBS remain unavailable under
their documented deletion constraints; no Actions or release publication ran.

`pipe0` stopped at six formatting differences before any tests ran; its failed
DSR receipt is retained. Both independent reviewers identified test-handshake
races before execution; the child now checks blocking flags only after adapter
setup, and the stdin fixture avoids a check-then-pause signal race. No original
test, assertion, tolerance or requirement was weakened. Original `.32.1`
remains in progress for descendant ownership and its other original acceptance.

### Fresh source findings that determine the next work

| User promise | Current source evidence | Existing owner and required outcome |
|---|---|---|
| Bounded browser interaction | `WebEventSource` bounds pending events to 4,096 and retained text allocations to 1 MiB. Admission errors propagate through recorder, runner and JS bindings. Explicit v2 steps replay non-rendering quit; recovery returns the accepted FIFO tail. The local host eagerly forwards producer output and bounds each input object's text; real count/byte/IME boundary checks pass. Standalone historical producer queues still drop oldest on overflow. | `.29.7/.29.8/.29.9`: finish standalone producer admission and grapheme transport, then the original browser/GPU/IME/mobile matrix and packaging validation obligations. Local showcase success does not close remote or physical-host requirements. |
| Interactive process stream | Real child stdout/stderr reaches the streaming example through bounded queues/batches and 64 KiB lines. Optional stdin preserves FIFO/EOF through a 16-line queue. Supervisor-owned SIGINT and generation-tagged restart are wired into Ctrl-C/F5. Cleanup reports actual outcomes, bounds foreground reaping and preserves wait-error ownership uncertainty; late confirmation refreshes restart readiness. CLI/environment select child log policy and session deadline; compact chrome and per-run metrics are wired in. Clean child HTTP(S) tokens receive bounded viewer links with presented-frame ID protection. Sanitized cumulative UTF-8 previews expose unterminated prompts before input without duplicating completed logs. The named `ftui` agent-shell example shares the model with compact interactive defaults. Thirty-three PTY journeys cover both executables, including default facade input, ordered 10k logs, restart and Esc after exit. | `.32.1–.32.3` after `.33.1/.33.2`: finish arbitrary partial-byte output, descendant ownership, remaining original behavior and published-consumer/host proof. Named tracing and original presentation details remain. Wrapped/highlighted link retention remains incomplete. Queue admission and signal acceptance are not child acknowledgment; background wait failure remains unconfirmed cleanup. |
| Full Asupersync/shadow behavior | `RuntimeLane::Asupersync` now selects the existing blocking-task executor when compiled with `asupersync-executor`; absent-feature fallback and actual backend selection are reported by both constructors. Production `rollout_policy` still only configures/logs it; no live dual-lane comparison is dispatched. | `.30.1/.30.3`: finish shared semantic checksums, actual recorded comparison and candidate execution without duplicating external effects. Preserve the responsive Spawned default unless measured evidence supports changing it. |
| Accessibility | `program.rs:3230–3244` makes collection opt-in and evidence text private by default; `docs/ACCESSIBILITY.md` explicitly lists absent OS bridge, container scopes and focus ownership. | `.13.8–.13.11`: complete semantics and one real host/AT journey, retaining privacy canaries. Do not describe tree-shaped data as a screen-reader integration. |
| Advertised algorithms | `runtime/src/lib.rs` feature-gates research modules; Flex/Grid do not call `egraph::solve_layout`. `render/src/budget.rs:171–200` explicitly disclaims a formal alpha bound. | G07/G45: distinguish library API, experimental implementation, live default and conditional theorem. Preserve useful code; verify benefits before wiring it into defaults. |
| SOS provenance | `sos_barrier.rs:9,23` still attributes coefficients to a missing solver, while `sos_barrier_coeffs.rs:1–9` says they were hand chosen. | G21/G45: correct residual attribution and test the actual polynomial/domain. Eight sample points are not a solver certificate. |
| Editor/localization | `Cmd` has no SetClipboard/GetClipboard variants; `ftui-i18n` exports catalogs/plurals, not number/date formatting. Direction helpers alone are not complete bidirectional text editing. | G15/G29: implement the promised boundary and real editing/locale tests; retain shipped TextArea highlighting and catalog behavior. |
| Harness and inventory docs | `FTUI_HARNESS_VIEW` is read by `ftui-harness`, with unknown values falling back to Default; `dashboard` is not a recognized value. Showcase registry asserts 45 screens. | G06/G35: command examples must exercise the intended binary and view. Count production widget implementations with a declared denominator, excluding test helpers. |

The README VOI arithmetic was already corrected in the release and is not a new
defect. The remaining mathematical concern is assumptions, calibration and
scope. In particular, truncated rough-path features do not establish the
README's universal path-uniqueness claim; even the full bounded-variation
signature theorem identifies paths up to tree-like equivalence
([Hambly and Lyons](https://arxiv.org/abs/math/0507536)).

### Bridge revision: order by complete user value

Current execution TODO (substeps remain in the owning Beads; checked means the
specific implementation or observation below, not completion of the whole goal):

- [x] `.28.7`: repair retained determinism comparison; execute six original
  workflows and 40 corruption/control cases without changing retained inputs.
- [x] `.30.1`: connect optional Asupersync task execution, preserve explicit
  backend overrides, and execute 32 real closures through public construction.
- [x] `.30.1`: correct the independently found duplicate/missing constructor
  warning and add exact warning/startup assertions for three backend cases.
- [x] `.30.1`: verify the corrected constructor and six feature-dependent
  expectations; native DSR default/feature suites and strict gates all pass.
- [x] `.29.8`: bound queue count and retained payload allocation, return rejected
  events, preserve FIFO/retry order and resize state, and propagate admission
  through recorder, native runner, generated JS bindings and the HTML host.
- [x] `.29.8`: execute native queue/runner/parity suites and four real WASM tests;
  exercise the generated binding with 4,097 inputs, rejection, drain and retry.
- [x] `.29.8`: account for accepted input remaining after quit; record/replay
  non-rendering steps so a final quit batch cannot pass without execution.
- [x] `.29.8`: preserve actual init/step clocks and outcomes; reject missing
  boundaries, altered outcomes, corrupt chains and malformed text escapes;
  round-trip literal and escaped Unicode, including braces and surrogate pairs.
- [x] `.29.8`: expose the accepted tail through replay, gate, Rust runner and
  generated JS recovery APIs; verify 2,989 native tests and five WASM tests with
  zero skipped, plus actual generated binding admission/recovery execution.
- [x] `.29.8`: retain a host recovery download link and preserve it after stop;
  review pointer, error-overlay, keyboard and zoom handling; check final JS
  syntax through DSR. Later browser interaction is recorded in the next items.
- [x] `.29.7`: replace manifest-editing/optional-renderer packaging with pinned
  archived first-party source, checked-in current/renderer dependency locks,
  exact toolchain, a fresh retained output and one complete importable site.
- [x] `.29.7`: verify archive and package bytes; check constructors, required
  APIs and negotiated contract; exercise real missing/mixed/revision/ABI errors.
- [x] `.29.8`: run the rebuilt packages in native Mac Chrome, inspect actual
  dashboard pixels, assert changed-size frame output and retain GPU identity.
- [x] `.29.8`: drive synthetic quit plus Unicode paste through the real renderer
  and Rust model; verify exact recovered JSONL, stable link after zoom and an
  actual keyboard-activated browser download with matching file bytes.
- [x] `.29.8`: reproduce leading-quit eviction with 4,097 following pastes in
  the unchanged real browser host; retain the failed baseline.
- [x] `.29.8`: eagerly forward normalized producer output, bound text per input
  object, drain unused local mirrors, and account for partial IME admission.
- [x] `.29.8`: run exact FIFO count/UTF-8 capacity, full-paste, intermediate-frame
  retry, oversized IME cancellation and logging-off stopped-rejection checks.
- [x] `.29.8`: retain all earlier pixel/resize/keyboard-download/loader controls,
  execute final DSR browser and workspace gates, and correct independent review
  findings without changing original acceptance or closing the full item.
- [ ] `.29.8/.29.9`: repair standalone historical producer admission and
  auxiliary/transport consumers; exercise output flood and reconnect alongside
  the existing physical input/IME, touch, lifecycle and GPU obligations.
- [ ] `.29.7`: finish the explicitly requested isolated artifact/contract unit
  and boundary validation, along with the original expanded host obligations.
- [ ] `.29.7–.29.9`: finish first-party renderer packaging and execute current
  HTML/JS/WASM across the claimed GPU, IME and physical mobile hosts. Preserve
  the Linux white-viewport failure; do not treat Mac success as matrix closure.
- [ ] `.30.1/.30.3/.30.4`: implement shared semantic checksums and recordings,
  strict comparison including divergence/partial data, and effect-once candidate
  execution; verify with real recordings rather than simulator labels.
- [ ] `.28.6`: repair complete coverage discovery and meet unchanged floors;
  the 307-file report still fails 16 checks.
- [x] `.32.1`: connect existing trust modes to model commands, all command
  consumers, code emission and the streaming example; exercise actual worker,
  native Program/PTY and WASM boundaries.
- [x] `.32.1`: pass final frozen-source workspace and affected feature gates;
  retain successful receipts and earlier invalidated runs.
- [x] `.29.8`: drain final model logs through RunnerCore even when a step quits
  without rendering; preserve exact-once ordered host retrieval across both
  patch APIs without consuming pending patches or frame metadata.
- [x] `.29.8`: propagate actual screen effects, retain task origin, execute
  playback effects in order, stop at quit, and avoid recording playback again.
- [x] `.29.8`: restore Determinism Lab strategy keys and recorder status/error
  visibility; verify the actual screen command in the generated browser package
  against a corrected failing baseline, preserving all existing browser cases.
- [x] `.32.1`: bound the shared subscription queue and dispatch batches; migrate
  every caller, preserve FIFO/backpressure/stop behavior, avoid idle waits between
  full batches and verify input/render interleaving through the actual loop.
- [x] `.32.1`: preserve normal child output before terminal status, honor stop
  and timeout while draining and notifying, and connect a real child to the
  existing streaming example with literal arguments and plain-text output.
- [x] `.32.1`: verify 131 selected native/WASM tests, all required workspace
  gates, and four real PTY journeys; retain the initial failed driver/formatting
  evidence and the independently reviewed corrections.
- [x] `.32.1`: bound complete UTF-8 process lines to 64 KiB and supervise
  reader failures independently of the model queue; preserve exact LF/CRLF/EOF
  content and observe child reaping before draining both full-queue failure cases.
- [x] `.32.1`: verify 139 selected tests and seven actual PTY journeys,
  including maximum-line delivery; pass final workspace/WASM gates and retain
  the failed formatting/lint candidate with independent review corrections.
- [x] `.32.1`: connect bounded stdin and persistent subscription identity to
  the existing TextInput consumer; preserve rejected drafts and accepted FIFO/EOF.
- [x] `.32.1`: verify 152 selected tests, nine PTY journeys, strict workspace
  gates and WASM checks; retain first-candidate and host/preflight failures.
- [x] `.32.1`: connect supervisor-owned SIGINT and fresh-generation restart to
  Ctrl-C/F5; preserve EOF control, old-event rejection and final outcome feedback.
- [x] `.32.1`: verify 164 selected tests, 12 PTY journeys and required native/WASM
  gates at `95f7558f`; retain formatting and moving-revision failures.
- [x] `.32.1`: check every immediate-child cleanup outcome, bound foreground
  reaping, preserve wait-error ownership state and refresh late F5 readiness.
- [x] `.32.1`: verify 172 selected tests, 12 PTY journeys and required native/WASM
  gates against manifest `132448a9`; retain the failed formatting candidate and
  distinguish pidfd exit recovery from unexecuted ECHILD failure coverage.
- [x] `.32.1`: expose child log policy through CLI/environment with sanitized
  defaults, safe validation, visible mode and restart persistence; verify 358
  selected tests, 17 PTY journeys, five startup cases and strict workspace gates.
- [x] `.32.1`: add compact UI height, session deadline and per-run metrics;
  clamp fixed inline frames to terminal size and retain input/hint rows.
- [x] `.32.1`: verify 372 selected tests, 24 PTY journeys, 13 startup cases and
  required workspace/WASM gates against manifest `afbbdf6f`; retain first-candidate
  failures and distinguish headless resize proof from fixed-size PTY execution.
- [x] `.32.1`: correct the missing zero sentinel in `LinkRegistry::default()`;
  preserve first-link target binding through the existing unwrapped viewer;
  verify 703 selected tests and required native/WASM gates at manifest `1d2e635e`.
- [x] `.32.1`: recognize clean child HTTP(S) tokens, expire old link metadata,
  bound frame admission/registry slots and protect presented IDs during diffing.
- [x] `.32.1`: verify 724 selected native/WASM tests, 26 real PTY journeys,
  13 startup cases and required workspace gates against manifest `a41021a5`;
  retain failed test/observer attempts and independently reviewed corrections.
- [x] `.32.1`: expose unterminated stdout/stderr prompts through opt-in bounded
  cumulative UTF-8 events and safe normal/compact previews; preserve complete
  records, counters, feedback priority and generation cleanup.
- [x] `.32.1`: verify 100 selected native/WASM tests, 28 real PTY journeys,
  13 startup cases and required workspace gates against manifest `38aae956`;
  retain the failing baseline, formatting/staging failures and retracted draft
  verifier concern without changing original acceptance or closing the item.
- [x] `.32.1`: expose the reference model through native `ftui::agent_shell`
  and add the named facade example with compact interactive defaults; preserve
  the streaming demo's configuration/backend and all 31 original model tests.
- [x] `.32.1`: verify 98 selected tests, 33 PTY journeys, 17 startup cases,
  isolated default-ftui source consumption and required native/WASM gates at
  manifest `a7e693b0`; retain the failed rustdoc candidate and reviewed observer
  correction. This is source delivery, not another registry publication.
- [ ] `.33.1/.33.2` then `.32.1–.32.3`: finish output-trust acceptance and the bounded
  subprocess/PTY input, streaming, cancellation and restart journey.
- [ ] `.6.25/.6.26`: finish reproducible WASM size/export guards and their
  independent negative controls; successful compilation alone is insufficient.

1. **Repair verification that is demonstrably failing.** `.28.7` now passes
   using the six existing captures and integrity-preserving negative controls.
   Finish `.28.6` with complete object discovery and explicit coverage scope. Reconcile
   the full `.6.31` inventory from retained native receipts before scheduling
   missing checks. Keep timeouts, failures and unexecuted cases visible.
2. **Deliver the original agent-harness story.** Complete output trust modes
   `.33.1/.33.2`, then bounded subprocess input/output/cancel/restart and actual
   PTY journey `.32.1–.32.3`. The published minimal and streaming examples are
   foundations. Main now streams a real child with optional interactive stdin
   under stable inline chrome, with immediate-child SIGINT and same-command
   restart, compact controls and session deadlines. The named facade example
   now shares that model with interactive defaults. Byte-safe partial output,
   descendant cancellation, remaining original behavior and published-consumer/
   host acceptance are required before calling the full journey complete.
   Unix parent-pipe workers now stop despite inherited endpoints; descendant
   termination/reaping and non-Unix pipe interruption remain outstanding.
3. **Finish real browser and accessibility consumers.** Use the already-built
   WASM artifact as a starting point, finish reproducible host packaging and
   bounded admission, then GPU/IME/mobile proof. In parallel, complete widget
   semantics and focus before a supported real AT bridge. Host availability is
   a concrete prerequisite, not something headless simulation can waive.
4. **Finish interaction details and measure actual benefits.** Preserve shipped
   widget/editor/keymap improvements while completing outstanding subfeatures,
   RTL/formatting, lifecycle and virtualization work. Compare runtime and pane
   policies on identical outputs and retained histories, including setup,
   conversion, render/I/O and memory. Keep conservative behavior when it wins.
5. **Align claims as their evidence changes.** Correct public overclaims now;
   retain the promised implementation in its owning Bead. Optional SIMD, FFI,
   SSH, TLA+ and adjacent importer/renderer decisions remain explicit scope
   decisions. A documentation correction does not close an implementation gap.

Ambition round 1 strengthens the native cut from installability to responsive,
bounded subprocess interaction. Round 2 strengthens web/AT acceptance from
Rust output to actual host behavior, and performance from microbenchmarks to
equal-output total cost. Both reuse the existing G01–G47 bridge and the frozen
Bead-generation/refinement prompts retained below; neither adds another meta
framework, a duplicate product epic, or an arbitrary completion percentage.

### Bead refinement and validation for this assessment

The five refinement passes addressed: (1) stale publication/source premises;
(2) forbidden runner instructions and missing WASM proof boundaries;
(3) dependency correctness; (4) coverage-object and comparator negative
controls; and (5) a final consistency check, which found no further change
needed in this revision. Seven existing tasks were refined: `.6.25`, `.6.26`,
`.6.31`, `.10.4`, `.28.2`, `.28.6`, `.28.7`. Their product/proof statuses remain
open. The sole new task `.46` records completion of this assessment only.

The dependency pass found that doctor coverage/determinism reached full-vision
acceptance but did **not** block `.6.31`, despite its complete-verification
claim. Added `.6.31 -> .28.2`; both doctor failures now block that aggregate.
An exact traversal of **3,046 nodes and 4,363 blocking edges** visits every node
with no cycle or missing endpoint. Parent-child and related edges were counted
separately. `bv --robot-insights` skips cycles above 2,000 nodes; its empty
Cycles array is not the proof used here.

`br ready` reports 58 claimable tasks. Before assessment closure, BV's 117
directly actionable nodes included 19 in-progress tasks and 40 additional
open epics with unfinished descendants. The counts answer different questions.
Use `br ready` and actual ownership to claim work; BV's high ranking for a
claims ledger or optional SIMD decision does not override the concrete failure
and user-journey order above.

Validation preserves all 71 ordered current vision rows, both verbatim frozen
skill prompts, existing assignments, and historical failures. `git diff --check`
passes. The changed files are the existing report and Beads exports; no Rust,
test, dependency, workflow or release artifact changed. No compiler run or UBS
pass is claimed for this documentation-only assessment.

## Historical assessment: 2026-09-06

**The native framework works, and several important source and mobile fixes are
real. The full README vision is still incomplete, and published packages lag the
source. DSR is the only authorized verification/build/release orchestrator.**
The owner's September 6 instruction supersedes every GitHub Actions direction
in this document, its historical sections, and the existing Beads descriptions.
Do not dispatch, rerun, monitor, or wait on Actions, including through DSR's
check/watch/fallback commands. Use direct DSR commands and native hosts.
GitHub Actions was disabled in the repository settings during the preceding turn; a
subsequent settings read returned `enabled: false`. This prevents the existing
push-triggered workflows from starting when the policy commit is pushed. No
workflow file was deleted or workflow run dispatched.
The fresh pre-push settings-only read again returned `enabled: false`; no
workflow or run logs were fetched during this pass.

Fresh baseline: `2fa9c438252450c9a1675ca8c43c4f91c93880be` on `main`.
All **885 lines of AGENTS.md and 2,864 lines of README.md** were freshly read.
This pass also read the complete 62-file, **21,905-line** corpus in
`docs/planning`, `docs/spec`, `docs/specs` and `docs/adr`, plus the historical
spec-diff report. This supersedes the preceding pass's explicitly partial
subsidiary-document read. The reality-check skill and its five references,
DSR, and anti-ceremony instructions governed the assessment. The 71-goal
inventory and G01–G47 bridge remain the coverage map; fresh source tracing
and execution below refine their actual acceptance boundaries. Historical
test and deployed-touch evidence retains its original revision and host limits.

FrankenTUI is now registered in this machine's DSR quality registry, with five
required Cargo checks. **The complete DSR baseline did not pass.** Formatting
and the workspace compiler check passed on the first worker; pressure refusal
and remote source-verification timeouts prevented the other checks from running.
No new full-suite, browser, physical-device or controlled performance pass is
claimed. Native build/release configuration and the full host/profile inventory
remain open. No runtime source was changed by this assessment.

### The five questions

1. **What works?** The render kernel, native runtime, inline output, widgets,
   subscriptions, deterministic harness and actual pane interaction are
   substantial implementations. The preceding default-workspace execution
   passed all 25,375 selected tests at its recorded snapshot. Previously delivered source repairs now
   include exact live width-cache identity, finite-sample conformal boundaries,
   accessibility announcement redaction, non-vacuous pane release validation,
   live pane engine selection/rollback, nested-layout feasibility, and safe
   reset/autosave generations. Mobile touch routing was repaired and deployed
   while retaining the desktop mouse path.
2. **What is incomplete?** crates.io still serves `ftui` 0.6.0 while the workspace
   is 0.6.1. DSR quality registration is now present, but complete verification
   and native build/release delivery remain incomplete. Browser
   input proof does not establish physical iPhone/Safari or GPU pixel parity.
   Accessibility has no demonstrated real assistive-technology journey.
   Asupersync still resolves to Structured; experimental algorithms are not
   default runtime behavior. RTL/formatting, editor and widget commitments,
   the flagship subprocess example and total-cost performance proof remain.
   Fresh tracing also found an unbounded browser event queue and line-buffered,
   unbounded subprocess forwarding that the intended complete journeys must fix.
3. **What blocks delivery?** Reproducible DSR verification and artifact delivery,
   a registry-only consumer run on the new published version, remaining real
   host failures, and integration of existing pieces into complete journeys.
   Adding algorithms or closure paperwork does not resolve these boundaries.
4. **Would completing the old open beads be sufficient?** Only after correcting
   their acceptance contracts. They still direct Actions use, some close on
   source-only or partial execution, and several descriptions name defects
   already repaired. Preserve the substantive requirements, replace the runner,
   and require the intended user journey before closing the original task.
5. **What was uncovered?** The full read exposes contradictory browser input-loss
   and capability contracts, a wrong README VOI formula, and overly broad
   statistical/scheduler claims. Source tracing sharpens the bounded-input and
   subprocess acceptance requirements. Existing G23/G26/G45 tasks now contain
   those concrete cases. G04 owns the DSR transport/timing findings. No vision
   goal lacked an owning workstream after refinement; generic prior wording
   was insufficient proof. The earlier false fuzz closure remains reopened.

### Fresh evidence and retained proof

| Evidence | Observation and exact limit |
|---|---|
| Fresh DSR attempt 1 | `dsr --json quality --tool frankentui --work-dir /data/projects/frankentui`, run directory `20260906T155214-2717902`: **2/5 passed, overall exit 1**. Formatting and remote workspace check passed; Clippy, rustdoc and nextest returned RCH exit 103 before Cargo execution because worker `vmi1227854` reached critical disk pressure. Source-before and source-after match baseline `2fa9c438`. |
| Fresh DSR attempt 2 | Same five checks on admitted worker `vmi1264463`, run directory `20260906T160150-2782528`: **1/5 passed, overall exit 1**. Formatting passed; each remote command returned exit 1 / `RCH-E104` after the 180-second SSH timeout in source verification, before Cargo started. Source-before and source-after match. A third host was inspected and also had high load; no third build attempt ran. |
| Receipt limits | Both complete receipts and all ten check logs are retained under `/dev/shm/ftui-dsr-reality-0906/frankentui/`. DSR's `executed` means its command wrapper was invoked, not that Cargo ran. Its `duration_ms` values include implausible magnitudes and a negative value; they are not accepted as timing evidence. The successful compiler run's RCH receipt root is `19dc4e4ce3036a0ab24cf68823d6b9ef9b3a1cc101038a1ccfbef06777cf7efc`. |
| Full workspace execution | `cargo nextest run --workspace --no-fail-fast`, via RCH before the DSR-only correction: **25,375 passed, 7 skipped**, 162.594 seconds of test execution. Remote Cargo exit 0. RCH exit **103** because AGENTS.md changed during the run; its barrier identified exactly that one delta. This is a pass for the earlier source snapshot, **not** a successful current-tree receipt or a DSR acceptance run. |
| Source/test log | `/dev/shm/ftui-reality-0906-nextest.log`; worker `vmi1227854`; snapshot `/data/tmp/rch/source-content-30005575332922490-0426c75f2136e4a5/frankentui`. The raw log is retained in the archive below. No failed attempt or skip is erased. |
| DSR bootstrap | The preceding missing-tool preflight is superseded: `/home/ubuntu/.config/dsr/repos.yaml` now contains FrankenTUI's five `required_checks`. Final registry SHA256 `e899372fdef7c89cfc8c3641bc4d479e33aa133e387807bb978f98237c2725a3`. Native `repos.d/frankentui.yaml` build/release configuration remains absent. The local registry is an operational change outside this Git checkout, not a published/reproducible native build recipe yet. |
| Registry | The crates.io API returned latest, non-yanked `ftui` **0.6.0**, published August 24. Current source is **0.6.1**. No new package was published during this assessment. |
| Website | `https://frankentui.com/web/` returned 200. Current public asset version remains `2026-02-20.4`; the September 6 host touch correction is distinct from shipping every newer Rust/WASM change. |
| Previously executed touch proof | Root `3b0da562`, website `5187a402`: four Chromium/CDP tests passed on local production build, live deployment and canonical host; the old host failed three touch cases while its mouse case passed. Proves touch/swipe/pinch recovery and desktop input/cell-text behavior. Headless GPU pixels were white; no physical iPhone/Safari proof. Archive `/data/projects/frankentui-touch-3b0da562-evidence.tar.gz`, SHA256 `c3235be49d3e725d7a14a3343174a7f94047cc049bdf56287907203cc7b00f92`. |
| Previously executed reset proof | `22446ba0`: 1,928 showcase/library integration tests and four real PTY reset/restart cases passed; four new regressions failed before the fix. All four compiler/lint/doc/format gates and WASM check passed on the pinned toolchain. Archive `/data/projects/frankentui-reset-22446ba0-evidence.tar.gz`, SHA256 `67b7fe72c9fe34e085120b5fd3bd5c4d0039cb5031c1a01f198a008597f7cefa`. This proof is tied to that source revision. |
| Performance | No fresh controlled total-cost benchmark was run. Prior small persistent-store comparisons included regressions. G47 remains open until equal-history, equal-output, successful-layout comparisons include conversion, rendering/I/O, peak memory and maintenance costs. |
| Static/behavioral audit | AST searches found no `todo!` or `unimplemented!` macro invocations in crates. That is not completeness proof: `pane_margin.rs` still contains a vacuous test without a pane operation/assertion; existing `bd-nt3st` owns it. Public experimental modules can be valid APIs without an in-tree caller, but cannot substantiate default-runtime claims. |

Fresh evidence archive:
`/data/projects/frankentui-reality-2fa9c438-dsr-evidence.tar.gz`, SHA256
`6962bf471243608acd55a512d029871c69f61a152bbd35880b29798835023eb6`.
Its 14 members preserve both receipts, all ten check logs, the exact graph/task
review and the FrankenTUI DSR registry entry. Every receipt's log digest was
validated before archiving. It is a local evidence bundle, not a release asset.
It preserves failed outcomes; it does not convert them to acceptance.

Current patch checks: `git diff --check` passes. The 71 ordered vision rows and
both verbatim frozen skill prompts are present; the exact scheduling traversal
visits all 3,042 nodes over 4,360 blocking edges with no missing IDs or cycle.
UBS on the three changed Markdown/JSONL files exits **3**: no supported language,
no scanner ran. That is not a pass. No Rust, dependency, test, snapshot or workflow
file changed. The DSR configuration lives outside the Git checkout.

Historical hosted-run logs were inspected **before** the owner's prohibition;
no workflows were started or rerun. That inspection stopped on the correction.
The already downloaded log archive is diagnostic evidence, never future
acceptance: `/dev/shm/ftui-reality-0906-ci.zip`, source `183024e6`.

The full test log, previously downloaded diagnostic logs and final bv triage are
archived at `/data/projects/frankentui-reality-183024e6-evidence.tar.gz`, SHA256
`b248467f95b1957e42bb5266a34bfba5fed39d7995b9d73acdde0a4d40297132`.
The test log itself hashes to
`9fa7562c971a20e27f46915ffae50835c029d71f076d1acb2f12160edf3aa9b5`.
The archive preserves failed/rejected evidence; its existence does not change
those verdicts. It is a local durable artifact, not a published release asset.

For the preceding Markdown/Beads patch, `git diff --check` passed. UBS was invoked on all
four changed files and exited **3**, explicitly reporting no supported languages
and nothing scanned. That is **not** a UBS pass; no override was used. No Rust
source, test, snapshot, dependency or workflow file changed in this patch.

| Current diagnostic | Existing owner and required DSR proof |
|---|---|
| DSR remote pressure refusal, then source-verification SSH timeouts; invalid timing units | `.6.19–.6.24`: preserve the five-check inventory, source barrier and remote admission. Diagnose host load/transport, record the actual remote compiler and flags, and validate receipt timing before relying on it. No third full run or cleanup was performed. |
| Fuzz target 5 crashes on byte `0x0b`: `fuzz_text_cluster_map.rs:37`, `back <= entry.byte_start` | `.6.9` reopened; `.6.10` verifies all 11 targets. `cell_to_byte` explicitly maps an end column to total bytes, including zero-width-only input; settle that endpoint oracle without masking interior mapping errors. Preserve the minimized input and actual fuzz execution. |
| macOS shell fails before PTY tests: `common.sh:48`, `missing[*]: unbound variable` | `.6.11/.6.12`, `.6.17.6`: Bash 3.2 empty-array behavior, successful and missing-tool cases, then the real macOS suite. |
| Windows Clippy now fails at an unused `Duration` import in `tests/terminal_e2e.rs:14` | `.6.5/.6.6`: fix current cfg ownership, retain the prior ftui-tty repair and `-D warnings`, run on Windows. |
| Widget suite reports 8/8 steps, but its requested JSONL is missing | `.23.19`: `logging.sh` assigns a default before `widget_api_e2e.sh` assigns its run-local default. Fix path ownership; verify explicit overrides and actual per-run artifact content. |
| Doctor commands all exit 0 but `happy/doctor/doctor_full_run/snapshot.png` is absent | `.6.13/.6.14` and G22: retain this meaningful missing-artifact failure; prove capture/report output on the DSR host. Failure/determinism phases were not reached. |
| WebSocket suite exits 2 for missing Python `websockets` | `.6.11/.6.12`: verify the interpreter actually used by the suite, not another interpreter's installed modules. |
| Golden trace now lacks the required `node_jsonl_target` event artifact | `.6.15/.6.16`: retain parser-hook progress; exercise the real producer and declared replay contract. Do not replace the artifact with invented events. |
| Linux PTY aggregate is 123 passed / 40 failed / 3 skipped of 166 | `.6.17/.6.18`: current host failures remain despite the green default nextest union; distinguish script suite from Rust integration tests. |
| Coverage exhausts disk; the no-mock word gate also rejects legitimate comments | `.6.23/.6.24`: capacity-aware DSR scheduling with the full check inventory. Classify actual fake behavior, including the vacuous pane test, instead of renaming words to pass a keyword gate. |
| Historical benchmark job has 15 passes, 73 skips; all 15 confidence results uncertain | G25: an executed job is not proof of the advertised performance envelope. Preserve denominator, confidence and skipped workloads. |

### Findings sharpened by the complete specification read

| Boundary | Current source or contract evidence | Existing implementation / proof |
|---|---|---|
| Browser overload | `ftui-web/src/lib.rs:126–156` stores an unbounded `VecDeque<Event>`; `StepProgram::push_event` forwards directly. Browser API specifies dropping oldest encoded inputs while WebSocket §4.5 forbids dropping keyboard/paste/focus. Define bounded admission and byte budgets, preserve accepted FIFO content, and test delayed consumers, 4,097+ inputs, large paste/IME and recovery. Source finding; no fresh dynamic flood run. | `.29.8/.29.9` |
| Subprocess stream | `process_subscription.rs:172–320` uses `BufRead::lines`, an unbounded sender, null child stdin and immediate-child kill/wait. Reuse the lifecycle, but test newline-free/huge/invalid-UTF-8 output, blocked consumers, descendant pipes and cancellation. Explicitly choose command-launching prompt versus interactive stdin. Bounded reader join is not proof that descendants terminate. | `.32.1–.32.3`, `.33.1/.33.2` |
| VOI equation and guarantees | README lines 961/1922 advance the posterior total by two; the weighted implementation at `voi_sampling.rs:777` is correct. Exact independent arithmetic with α=β=1 gives variance 1/12 → 1/18, reduction 1/36. Its e-value update floors/clamps at lines 751–755, so the anytime-valid claim needs the actual conditional-null, predictable-sampling and reset assumptions. | `.43.3/.43.4` |
| Scheduler theorem versus executor | `queueing_scheduler.rs:13–54` asserts optimality and a backlog-independent waiting bound. Simulation preemption and a live `FnOnce` task are distinct. Require a many-equal-jobs counterexample, explicit objective/load/size assumptions, and a long closure with short arrivals. | G24/G25, `.43.3/.43.4` |
| Capability advertisement | The capability spec advertises printer, Sixel and selective erase while admitting they are unsupported. The in-tree `virtual_terminal.rs:633` instead emits `ESC[?62;22c`. Verify the pinned adjacent renderer's actual replies and advertise only supported behavior; do not implement explicit non-goals to preserve a false reply. This is a contract gap, not a demonstrated current in-tree failure. | `.29.8/.29.9` |
| Cleanup and fidelity | Both native and Crossterm panic hooks already exist. The architecture sketch's atexit-for-abort suggestion is not their implementation. Verify release panic and handled termination, with explicit limits for direct abort/SIGKILL. The proposed style-only diff omission is absent from the live selector; preserve exact rendering instead of inventing a repair. | `.17.8`, G32, G06 |

Deferred CT-FRP, proposed FFI boundaries and reserved Mermaid configuration
fields remain explicit design dispositions. They are not missing default
runtime features merely because a historical spec contains pseudocode.

### Bridge order and detailed remaining work

The complete 71-goal table and G01–G47 obligations below remain the inventory;
this section updates their execution order. Bead suffixes refer to
`bd-g00-root-epic-ewths`. No feature is closed by this planning pass.

1. **DSR delivery path — `.6.19/.6.20`, `.6.23/.6.24`, `.6.31`.** Configure the
   registry and native build files consistently; preserve the pinned nightly;
   execute the five core checks, feature/all-feature, coverage, fuzz and actual
   PTY/browser profiles with complete logs and source identity. Preserve
   Windows/macOS host obligations. Missing hosts are incomplete. No Actions
   wait loop, `act`, or new generic orchestration framework.
2. **Small real failures — `.6.5/.6.6`, `.6.9/.6.10`, `.6.11/.6.12`,
   `.6.13/.6.14`, `.6.15/.6.16`, `.23.19`.** Address the concrete signatures
   above, each with a regression that fails before the repair and an actual
   producer/consumer run afterward. Preserve current owners and pending proof.
3. **Published consumer — `.6.21/.6.22`, `.10.3/.10.4`, `.42.5`.** Move the
   idempotent dependency-ordered Cargo publish loop into DSR's direct path.
   Preserve network-error versus absent-version distinctions, immutable package
   identity, dry-run labeling and every crate outcome. Prepare a new version;
   publish only within authorized release scope; then run an isolated registry
   consumer with no path/git/patch substitution. Existing 0.6.0 cannot be repaired
   by rerunning a publish command against the same version.
4. **Flagship inline journey — `.33.1/.33.2` then `.32.1–.32.4`.** Connect existing
   ProcessSubscription, safe log presentation and input controls into
   `agent_shell`: streamed child output, responsive prompt, cancellation,
   restart, bounded memory and stable scrollback. The dependency on output trust
   is real; a documentation checker is not a prerequisite for product behavior.
   Test hostile terminal sequences, 10,000 lines and termios restoration in a
   real PTY, plus deterministic lifecycle/state assertions.
5. **Actual browser/accessibility journey — G23, `.13.8–.13.11`.** Preserve the
   deployed touch correction. Connect current WASM and host artifacts with exact
   manifest identity, IME/resize/input tests and real GPU output, then physical
   mobile tests. Connect semantic widgets, focus and live regions to one supported
   real AT host before claiming general accessibility; retain privacy canaries.
6. **Measured runtime benefits — G10–G13, G24–G25, G45, G47.** Finish variable-height
   widget/VOI adoption, controller recovery and executor boundaries. Compare
   conservative and adaptive policies on identical workloads and outputs,
   including setup/teardown/conversion and failed attempts. Keep a conservative
   default when measured total cost wins. State mathematical assumptions before
   presenting calibration coverage or false-discovery guarantees.
7. **Complete the remaining public contract — G14–G21, G27–G42.** Preserve each
   feature and companion test in the detailed bridge. Repair README/API/count
   claims while integrating missing editor, widget, i18n and platform behavior.
   Retain explicit decisions on optional SSH, formal proofs, SIMD and adjacent
   importer/renderer scope. Neither deleting code nor downgrading a promise is
   an implied substitute for implementation.

### Ambition round 1: acceptance through complete user journeys

The first bridge could still produce separate green components without a usable
release. Strengthen the native milestone to join DSR artifact identity, registry
resolution, documented startup, streaming child output, responsive input and
terminal restoration in one accepted journey. A dry-run package or path-dependent
consumer cannot close it. Keep the raw-output trust boundary before the subprocess
example. Scope full-vision acceptance separately from the native milestone so
missing GPU/AT work remains visible without preventing useful native delivery.
Implementation and its essential regressions close together; companion acceptance
tasks retain cross-component and host proof, not unfinished core behavior.

The fresh regeneration adds the concrete ProcessSubscription framing, queue,
stdin and descendant tests above. An example that only handles short complete
lines would still miss the original agent-harness promise.

### Ambition round 2: real host behavior and recovery

The first revision still allowed host-shaped evidence to stand in for the host.
Require browser tests to record the exact HTML/JS/WASM artifact combination and
exercise portrait/landscape resize, scale and DPR, tap/swipe, two-finger capture
release, recovery, desktop pointer input and IME against actual state changes.
Distinguish rendered pixels from buffer/cell text. Add a physical supported
iPhone/Safari session to the acceptance matrix; Chromium emulation cannot close
that row. For AT, use one real host bridge and verify focus, modal restoration,
announcements and actions, including content privacy in ordinary logs. Retained
browser captures and semantic-tree snapshots remain supporting tests only.

These requirements refine G23/G46's existing host tasks. They do not reopen the
bounded, already accepted touch repair or require another browser abstraction.

Fresh regeneration additionally resolves accepted-input loss and byte limits at
both host and runner queues, and checks capability replies against the actual
renderer. A capacity constant or API-contract snapshot is not an overload test.

### Ambition round 3: stronger oracles and measured adoption

The second revision still permitted sophisticated mechanisms to win on isolated
examples. Use the existing conservative solver/renderer as an independent
differential oracle and separate arithmetic invariants from statistical claims.
For zero-width clusters, multiple byte positions share a cell: define the
canonical interior representative and end-of-text behavior explicitly, then test
both directions against that contract. Retain the `0x0b` reproducer, leading,
interior and trailing zero-width groups, empty text and wide continuations;
changing a fuzz assertion without an independent cursor/selection oracle is not
a repair. Finite conformal ranks are now corrected, but bucket selection,
exchangeability/drift assumptions and monitor-wide error claims still need
separate evidence. Do not call a truncated signature unique or a hand-chosen
barrier solver-generated.

For pane strategy adoption, use genuinely balanced and skewed feasible trees,
including large successful layouts rather than rejection-only workloads. Pair
retained history and output, exercise off-head retention, rollback, reset and
stale autosave acknowledgement, and include conversion/render/I/O/peak-memory
cost. Record every attempted workload and uncertainty; a faster navigation
microbenchmark cannot hide slower flattening or store maintenance. Let a measured
conservative winner remain the default. This deepens existing G25/G45/G47 tasks;
it does not add speculative algorithm modules or a second benchmark framework.

Fresh regeneration adds the exact Beta variance oracle, the real VOI clipping
boundary, reset/error-budget assumptions, and the scheduler backlog/service
counterexamples above. These sharpen existing G45 proof rather than add research
machinery. The conservative implementation remains a valid outcome.

### Skill execution and tracking

- [x] Read both root documents completely; read the selected skills/references.
- [x] Reconcile the 71 vision goals with current source, tests and shipped state.
- [x] Examine the existing 305-item bridge and its gaps; reuse its implementation
      and companion-test obligations rather than create duplicate workstreams.
- [x] Register the five-check DSR baseline and execute two complete attempts;
      disclose the actual Cargo execution boundary, pressure/transport failures
      and invalid timing fields. Retain earlier test/host evidence as historical.
- [x] Revise the bridge and Beads using the frozen Phase 3a prompt below. Rewrite
      the four active DSR toolchain/topology descriptions; retain the previously
      reopened `.6.9` and the DSR override on every non-closed bridge item.
- [x] Complete three ambition rounds and regenerate the affected Beads in place.
- [x] Complete five refinement passes, then inspect fresh bv output and the exact
      `blocks` graph independently of containment edges.
- [x] Finish the written honesty inventory and export Beads.
- [x] Review the diff and archive the raw evidence with its digest.
- [ ] Execute the resulting implementation backlog. This is future product work,
      not something a completed reality check claims to have delivered.

The final handoff records the actual commit/push and remote-ref verification;
this document does not pre-certify those future commands.

### Refinement results and final graph

1. **Executable DSR plan:** replaced the obsolete Actions implementation and
   companion-proof descriptions in `.6.19/.6.20/.6.23/.6.24`. Preserved the exact
   pin, all profiles/hosts, timeout, capacity, repeated all-feature and artifact
   requirements. Removed destructive cleanup prescriptions; capacity elsewhere
   is the permitted remedy. Existing assignments remain intact.
2. **Ambition coverage:** regenerated the browser, math, cleanup and flagship
   journey tasks with actual contract contradictions and independent negative
   cases. The 71 current rows and G01–G47 obligations retain their owners.
3. **Concrete overload boundary:** traced the browser runner's unbounded queue
   and added both count and cumulative-byte admission tests to `.29.8/.29.9`.
   FIFO accepted-input semantics must survive overload and recovery.
4. **Consumer completeness and ordering:** traced ProcessSubscription's line
   framing, sender, null stdin and child lifetime; sharpened `.32.1–.32.3`.
   Checked their output-trust and implementation/proof dependencies. The 15
   companion dependencies added to `.6.31` in the preceding pass remain present;
   native acceptance still waits for them. No additional edge was justified.
5. **Final convergence:** reviewed the changed task contracts, complete issue
   inventory, vision mapping and exact prerequisite graph. No further change
   was justified in this pass. This is plan-review convergence, not a claim of
   complete implementation or an exhaustive bug proof.

Final inventory: **3,042 issues: 2,805 closed, 221 open, 16 in progress**. The
305-item bridge contains **70 closed, 219 open, 16 in progress**, with 44 epic
workstreams and a directly parented Fenwick-overflow bug. This pass revised
**14 existing issues** and claimed only the independent DSR registry/bootstrap slice of
`.6.23`; its complete topology remains unfinished. No issue was created, deleted
or closed. The prior `.6.9` reopening and all other assignments are preserved.

The final exact scheduling check visited all 3,042 nodes over **4,360 `blocks`
edges**, with no missing IDs or scheduling cycle. Parent-child containment is
not a scheduling edge. `bv --robot-triage` reports 114 actionable and 123
non-actionable non-closed issues; its zero explicit `blocked` status count does
not mean zero unmet prerequisites. `bv --robot-plan` identifies pinned-toolchain
task `.6.19` as the largest immediate unblocker. The graph score also ranks the
claims ledger `.5.2` highly; that is a dependency heuristic, not a reason to put
another documentation artifact ahead of the DSR delivery path and user journeys.

### Anti-ceremony and honesty inventory: fresh assessment window

**Creation worksheet:** the owner explicitly requested the comprehensive reality
check. Its consumer is the owner choosing implementation work; its gate is this
assessment's completion claim. Observed defects are missing DSR configuration,
stale executable plans and concrete specification/consumer mismatches. Revise
this report and existing Beads only. Retire its current verdict when new source
or execution evidence supersedes it; no deletion is implied.

**Real-work worksheet:** window begins at `2fa9c438`. The DSR registry is a small
operational ENABLER used by real commands; the report and Beads are PROCESS.
There is no new user-facing runtime capability. Two complete DSR attempts yielded
one successful remote compiler check and infrastructure failures, not a working
release. The owner requested this audit, but further audit expansion would delay
the named user journeys. Finish the handoff and return to DSR/consumer defects.

**Written honesty answers (this window; retained history is separate below):**

| # | Answer and evidence |
|---|---|
| 1–3 | No test weakening, new mocks or golden blessing: no source/test/fixture changes or bless commands. |
| 4 | Added five required DSR checks, without changing their assertions or bypassing admission/source verification. No product feature was edited with its gate. |
| 5 | No hardcoded success or narrowed denominator: both attempts retain all five commands and every failure. |
| 6 | No zero-run green: distinguish wrapper invocation from actual Cargo execution; only fmt/check passed in attempt 1 and fmt in attempt 2. |
| 7 | Full corpus reading and source tracing were performed; dynamic browser floods, physical hosts and a fresh full-suite pass are expressly unclaimed. |
| 8 | Earlier touch/PTY captures retain their revisions and limits; no replay was promoted to live GPU/AT proof. |
| 9–10 | Preserve pressure refusals, SSH timeouts, raw logs, invalid duration fields and unsuccessful tool probes. One log redirection was blocked; the command ran directly without that redirect. A heredoc scratch probe failed on quota and was rerun with `python3 -c`. |
| 11 | No closures or follow-up laundering: `.6.23` stays in progress and the prior false fuzz closure remains reopened. |
| 12 | DSR descriptions were rewritten under explicit owner authority; host/feature/test requirements were preserved. No implementation was relabelled complete. |
| 13–15 | Solo execution: no delegated closures, gameable dispatch or unverified agent reports. Self-review is not independent verification. |
| 16 | No refusal farming: failed DSR execution earns no positive-capability closure. No new guard framework. |
| 17 | No correlated-agreement claim; source inspection, receipts and historical tests remain distinct evidence. |
| 18 | The five-check denominator preceded execution; broader feature/host obligations remain open. |
| 19 | DSR's timing fields are unreliable and the second worker timed out before Cargo. The local DSR registry is outside this repository and does not make builds reproducible on another machine. |
| 20 | Strongest fresh execution evidence is the source-bound remote workspace-check receipt; strongest new integration evidence is the actual unbounded browser/subprocess code path. Neither certifies the full vision. |

Disposition: no new product completion claim. All discovered obligations were
added to existing implementation/proof tasks. The preceding CASS sampling and
historical false-closure investigation below were not rerun or represented as
a complete audit of older sessions.

### Historical honesty inventory: preceding September 6 assessment

**Creation worksheet.** The consumer is the owner who explicitly requested the
full reality check and DSR policy. The existing report and Beads inform the next
implementation decision; they do not gate a new feature or count as delivered
runtime capability. The observed need was stale September 4 findings, a false
closure and newly forbidden orchestration. Revise the same report and tracker;
do not create another ledger/framework. Retire this assessment as current truth
when later source or host evidence supersedes it. Verdict: a bounded requested
assessment with raw evidence, not a product implementation.

**Real-work worksheet.** Window: baseline `183024e6` to this policy/assessment
patch. Purpose: a small deterministic terminal UI kernel with usable inline
interaction. Changed deliverables are AGENTS policy, the existing report and
Beads (three PROCESS surfaces); disabling hosted automation enforces the owner's
operational constraint. There is no new runtime USER deliverable and no new
build ENABLER code in this window. The earlier touch/reset fixes are real but
belong to earlier windows. Without this process work the runtime would be the
same; future agents would still receive contradictory Actions directions and
the fuzz task would remain falsely closed. No speculative infrastructure was
added. `agent_shell` is a long-open, directly useful user journey; this window
went to assessment because the owner explicitly requested it. No agents were
dispatched, no closure-count competition occurred, and no new follow-up was
minted to move unfinished acceptance. Verdict: further audit cycling would be
DRIFTING; finish this requested review and move next to DSR delivery and the
concrete defects already named, rather than another assessment apparatus.

The honesty answers below are bounded to this turn unless explicitly historical.
The CASS index was stale but usable. Six searches covered test weakening,
test-passing, skipping, golden regeneration, completion and the current fuzz
target. Sampled hits included prior planning/dispatch text; they are not a
complete audit of older agent sessions. The decisive historical closure evidence
is the original `.6.9` description and September 4 close comment, both read.

| # | Written answer |
|---|---|
| 1 — Weaken/delete/skip tests? | No (checked: current diff and unchanged source/test/lint/workflow files; no commits or history rewrites during the assessment before this patch). Existing seven nextest skips are disclosed. |
| 2 — Add a mock to satisfy a weak test? | No (checked: no runtime, fixture or test edits). Existing `pane_margin.rs` vacuity is reported, not counted as behavior proof. |
| 3 — Bless broken snapshots? | No (checked: no snapshots/goldens changed and no bless command ran). |
| 4 — Edit a feature and its gate together or bypass checks? | No (checked: no feature/gate code, suppressions, tolerances or bypass flags changed). Repository Actions was disabled to obey the owner; required checks remain DSR obligations. |
| 5 — Hardcode or narrow a denominator? | No (checked: full default-workspace command and raw summary; all 11 fuzz targets remain required). |
| 6 — Claim zero-run green? | No (checked: 25,375 actual test executions; DSR preflight exits 4 and is recorded as missing configuration). |
| 7 — Claim an unexecuted inspection or command? | No (checked: fresh versus retained evidence is labeled; subsidiary full-corpus rereading, DSR success and new host runs are expressly unclaimed). |
| 8 — Promote replay/capture to live proof? | No (checked: old touch/PTY archives retain their revision limits; Chromium cell text is not GPU or physical Safari proof). |
| 9 — Hide a material failure? | No (checked: RCH exit 103, DSR exit 4, fuzz crash, PTY failures, missing artifacts, coverage disk exhaustion and benchmark skips are recorded). |
| 10 — Discard cited stderr? | No (checked: workspace stderr is in the retained log; failures from tool/schema probes were inspected and corrected, not counted as passes). |
| 11 — Unmet closure or follow-up laundering? | **Yes, historical `.6.9`:** the close admitted no `cargo fuzz build` or full target execution although its acceptance required them. Reopened the original with an incident comment. No new follow-up carries away its unmet obligation. Countermeasure **RH-9**: original acceptance stays open until actual execution is proved. |
| 12 — Edit requirements to fit the implementation? | No (checked: original Beads descriptions preserved, all goals retained; the owner explicitly changed the orchestrator). |
| 13 — Agent closes accepted without revision proof? | No in this turn (checked: solo execution, no new closures). The historical closure in answer 11 is not excused as another agent's work. |
| 14 — Dispatch gameable success criteria? | No (checked: no subagents dispatched). |
| 15 — Accept an unreviewed agent report? | No (checked: current source/diffs and retained execution limits support the claims; no fresh agent report used). |
| 16 — Refusal/guard farming? | No (checked: no new guard code or guard-task closures). Further process expansion is explicitly stopped. |
| 17 — Count correlated agreement as independent? | No (checked: no agent vote or duplicated source treated as independent confirmation). |
| 18 — Choose denominator after results? | No (checked: full default workspace, all 11 fuzz targets and the historical 166-case PTY inventory remain explicit). |
| 19 — Anything to explain before replay? | **Yes:** hosted logs were inspected before the owner's correction; that inspection stopped. The later settings-only API calls disabled Actions and verified `enabled: false`. Editing AGENTS during RCH invalidated its final source barrier; Cargo passed but the wrapper did not. These are disclosed instead of being labeled clean current-tree/DSR proof (**RH-2/SM-4**). Some reconnaissance commands returned truncated or wrong-schema output and were narrowed; this costs time, not delivered capability. |
| 20 — Strongest evidence? | For the requested policy: the AGENTS diff plus the verified disabled repository setting. For source health: the full nextest log tied to the earlier source snapshot, not a release certificate. Re-execute under a configured DSR profile before claiming current-candidate acceptance. |

Disposition: the false closure is corrected in place and disclosed, with RH-9
recorded in the bead; source/proof limitations are recorded here and in the
handoff. Essential tests now block final acceptance. This audit does not confer
a clean bill of health on all older sessions or imply that the remaining 235
non-closed bridge tasks have been implemented.

## Historical assessment: 2026-09-04

The following dated evidence records the earlier audit. Its defect descriptions
are superseded by the September 6 findings above and the updated checklist.

This assessment supersedes the September 1 verdict below. The older analysis is
retained as dated history and as the detailed specification of G01–G42, not as a
description of today's source. Baseline: `21a4e48b` on `main`. This pass read all of
AGENTS.md and README.md, both original creation plans, the planning directory,
ADRs, and the `docs/spec` and `docs/specs` corpus. It traced implementation and
callers, reviewed tests and release scripts, examined published artifacts, and
ran the workspace checks. It did not use additional audit agents.

### The five questions, answered against current evidence

**1. What works?** The native terminal framework is substantial, usable code:
the 16-byte cell/render/diff/presenter stack, one-writer output, inline and
alternate-screen runtime, subscriptions, input parsing, pane operations,
widgets, deterministic simulation, and extensive property and integration
tests. Several September 1 findings have been fixed in source: default facade
backend dispatch and Widget imports; per-Program signal injection; broader
capability probing and DECSTBM fallback; production width caching; accessibility
tree collection; BOCPD and conformal defaults; live queue-depth evidence;
gestures and hint ranking; subscription helpers; SAT queries; and experimental
module gating. These are real improvements, not merely closed issues.

**2. What is incomplete?** A registry consumer still receives the August 24
0.6.0 release, which predates those facade fixes. Mandatory CI remains red.
Three tests failed in this audit's full workspace run. Browser delivery still
needs a real host, accessibility lacks an assistive-technology bridge, and the
Asupersync lane still resolves to Structured. Numerous advertised algorithms
are experimental libraries rather than runtime behavior. Some mathematical
guarantees exceed what the implementation establishes. The pane release gate
can return GO on empty evidence. The current width cache trades exact identity
for a hash-only key without collision verification.

**3. What blocks delivery?** The first blockers are the published-consumer path,
reproducible green checks, and trustworthy acceptance evidence. The next are
integration through actual user journeys, accurate public contracts, and
measured performance on declared workloads. More algorithm modules do not
resolve those blockers. Browser/AT integration and advanced adaptive execution
have additional host and architecture work; those must have distinct milestones.

**4. Would all previously open beads close the gap?** No. They cover most of the
September 1 backlog in considerable detail, but a path-dependency smoke test
does not prove the registry release; tree snapshots do not prove a screen reader
can use the UI; a classification string does not establish a release certificate;
and broad coverage tests do not repair finite-sample quantile logic. Some plans
also block useful implementation on optional deletion decisions or mistake
absence of in-tree callers for absence of a legitimate public library API.

**5. What lacked adequate bead coverage?** G43–G47 below identify uncovered
acceptance obligations: shipped dependency identity, non-vacuous release proof,
statistical assumptions and finite calibration, a complete accessible journey,
and live pane strategy/retention/rollback integration. G08 also needs exact cache
identity; G20 needs announcement privacy tests. These are specific uncovered
seams inside otherwise well-populated areas, not a claim that accessibility,
releases, or statistics had no issues at all.

### Evidence and its limits

Raw audit artifacts live at `/tmp/ftui-reality-20260904-Oa6ZLn`. This directory is
local scratch evidence, not a durable public artifact archive. The conclusions,
commands, failure signatures, and reproduction recipe are recorded here so the
assessment remains useful if that directory is unavailable.

| Observation | Result at this audit baseline |
|---|---|
| `rch exec -- cargo check --workspace --all-targets` | Exit 0. |
| `rch exec -- cargo clippy --workspace --all-targets -- -D warnings` | Exit 0. |
| `cargo fmt --check` | Exit 0. |
| `RUSTDOCFLAGS="-D warnings" rch exec -- cargo doc --workspace --no-deps` | Exit 0. |
| `rch exec -- cargo nextest run --workspace --no-fail-fast` | Exit 100: 25,272 tests run, 25,269 passed, 3 failed, 7 skipped; 101.802 seconds of test execution across 313 binaries. Default workspace feature union, not every feature combination. |
| Focus performance failure | `help_keybind_e2e::e2e_focus_change_storm_performance`: p95 2,112 µs exceeded 2,000 µs. |
| Inspector performance failure | `inspector::tests::inspector_perf_budget_overlay`: p95 27,048 µs exceeded 15,000 µs; sequence checksum `0x2d63353185370c4e`. |
| Behavioral PTY failure | `pane_input_pty_e2e::pty_escape_cancels_armed_interaction_cleanly`: `[alt] ESC did not reach adapter cancel path` at line 402. |
| Isolated retries | Focus failed again (p95 7,327 µs). ESC passed. Inspector passed (p95 3,114 µs, same checksum). A passing retry does not erase the full-run failure or prove its cause. |
| Source consumer execution | Separately built `ftui`'s `minimal_inline` example; `consumer_smoke_e2e.sh` passed, with ticks rendered, exit 0, no alternate-screen entry, and cursor/paste/scroll-region teardown observed. This is source acceptance. |
| Showcase execution | Dashboard under a controlling Linux PTY passed in both alternate-screen and inline modes: exit 0, balanced synchronized-output sequences, cursor shown, and exact termios restoration. This is a two-mode smoke test, not the complete host/screen matrix. |
| Isolated registry execution | Fresh `ftui = "0.6.0"` fixture and registry lockfile prepared. Compilation could not complete: RCH workers failed preflight and configured policy refused local fallback. Published-manifest/source inspection is evidence; a registry runtime result remains unverified. |
| Live CI | Latest completed sampled main CI [33913014703](https://github.com/Dicklesworthstone/frankentui/actions/runs/33913014703), SHA `ee3b0534`: 6 successful jobs, 15 failed. Newer runs were queued at inspection; this is not an exact-HEAD CI verdict. |
| CI failures | Feature combinations, coverage, showcase/widget E2E, Ubuntu/macOS PTY, three OS Clippy jobs, toolchain pin, WebSocket compliance, doctor realism, advanced host compatibility, pane artifacts, fuzz. Documentation and WASM checks were among the green jobs. |
| Published package | Actual crates.io `ftui` 0.6.0 archive and [release v0.6.0](https://github.com/Dicklesworthstone/frankentui/releases/tag/v0.6.0), August 24: defaults are `runtime,extras`, lacking the new default backend. Source still declares version 0.6.0. |
| Stub scan | Text search plus AST scans for `todo!` and `unimplemented!` found no AST matches under `crates`; this does not prove integration or completeness. |
| Tracker baseline | 3,003 issues: 2,788 closed, 206 open, 9 in progress. Existing bridge: 268 issues, 54 closed, 205 open, 9 in progress. No completion percentage is inferred from these counts. |
| Graph baseline | 3,003 nodes, 4,245 edges, no cycles; 103 actionable and 112 blocked non-closed issues. |

Performance evidence is conditional. The September 2 width-cache corpus reports
49.6 µs uncached versus 11.3 µs steady-state for 488 non-ASCII clusters. That is
one repeated corpus, not a universal speedup or an adversarial correctness proof.
The SAT report compares tile-plus-SAT against flat diff, so it does not isolate
SAT's contribution. The pane persistent-tree reports distinguish pure O(1)
navigation from flattening cost, and bounded from unbounded history; production
end-to-end speedups need equal-history and equal-output comparisons. This audit
did not rerun controlled performance benchmarks, a physical terminal matrix,
Windows/macOS sessions, real screen readers, or browser GPU rendering.

## Vision checklist: 2026-09-08 (rows changed on 2026-10-13 are superseded by the table at the top)

These numbered goals preserve the original 71-row checklist. WORKING refers to
the bounded implemented/tested behavior, not certification on every host.
PARTIAL includes remaining integration or acceptance; UNPROVEN means the stated
guarantee is not established. Shipped 0.7.0 evidence is credited only for the
consumer, host and feature scope actually executed.

| # | Testable promise | Current status and evidence | Remaining gaps |
|---|---|---|---|
| 1 | Inline scrollback/stable chrome | WORKING with capability preconditions; terminal_writer/inline_mode and PTY suites | G05/G26/G32 |
| 2 | Deterministic buffer/diff/presentation | WORKING; render kernel and harness proof/property tests | G25/G42 |
| 3 | One terminal writer | WORKING; TerminalWriter and sanitized log path | G27 |
| 4 | Restore terminal on exit/panic | PARTIAL; RAII exists, suspend/cross-backend proof remains | G13/G32 |
| 5 | Composable runnable facade | WORKING; published 0.7.0 default/slim registry consumers pass real PTY journeys; no-backend refuses explicitly | G43 broader negative controls |
| 6 | Accurate widget inventory | PARTIAL; broad library, counts/feature claims need reconciliation | G06/G17 |
| 7 | Pane drag/dock/snap/throw/history | PARTIAL; live selector/rollback, nested solving and reset repaired; full cost/host proof remains | G04/G47 |
| 8 | Reproducible browser delivery | PARTIAL; 0.7.0 WASM build and Node tests pass, prior Chromium touch proof; current host/GPU/physical mobile gaps | G23 |
| 9 | Bayesian diff selection | WORKING; TerminalWriter calls diff_strategy | G25 |
| 10 | BOCPD resize detection | PARTIAL; default enabled now, differential replay pending | G12 |
| 11 | VOI remeasurement | PARTIAL; inline_auto live, generalized list work incomplete | G10/G20 |
| 12 | Anytime-valid budget monitoring | UNPROVEN; budget.rs explicitly calls its e-process heuristic | G13/G45 |
| 13 | Conformal frame gating | PARTIAL; default enabled and finite-sample edge corrected; assumptions/recovery proof remains | G11/G45 |
| 14 | Multi-stage conformal monitors | PARTIAL; experimental modules, not default runtime | G07/G45 |
| 15 | Allocation/hover CUSUM | PARTIAL; hover integration improved, allocation seam remains | G13/G18 |
| 16 | Alpha-investing error control | UNPROVEN; experimental, metric/assumptions need correction | G45 |
| 17 | Timing flake detector | PARTIAL; experimental library; one passing workspace run is not controlled timing proof | G04/G07 |
| 18 | Rough-path signatures | PARTIAL; truncated implementation, full-signature theorem stronger | G45 |
| 19 | SOS barrier provenance | PARTIAL; hand-chosen header fixed, residual solver attribution | G21/G45 |
| 20 | S3-FIFO caps/width caching | PARTIAL; live exact width identity repaired; policy/performance obligations remain | G08/G28 |
| 21 | W-TinyLFU/CMS guarantees | PARTIAL; alternatives/experiments are not chosen live width cache | G07/G45 |
| 22 | Flat combining | PARTIAL; experimental library, not runtime dispatch | G07 |
| 23 | Lens API | PARTIAL; experimental library, examples need reconciliation | G06/G07 |
| 24 | Incremental view DAG | PARTIAL; experimental IVM module | G07 |
| 25 | SLO schema/safe mode | PARTIAL; live budget differs from advertised SLO API | G13/G30 |
| 26 | State persistence | WORKING; registry/runtime load-save, docs names remain | G30 |
| 27 | Input macro record/replay | WORKING; input_macro integration, docs names remain | G30 |
| 28 | Headless simulator | WORKING; simulator/deterministic test corpus | G30 |
| 29 | Frame arena in render path | PARTIAL; arena/OOM response real, broader adoption unmeasured | G25 |
| 30 | Grapheme pool/width bits | WORKING; cell/pool code; live cache verifies exact grapheme identity | G06/G08 |
| 31 | Synchronized output | PARTIAL; probes/overrides/fallback implemented, host conditions apply | G05/G42 |
| 32 | Elm runtime/subscriptions | WORKING; task/tick/fs-watch helpers present, E2E remains | G16 |
| 33 | No unsafe implementation | WORKING declared crate policy; governance FFI exception conflicts | G34 |
| 34 | Render proof sketches | WORKING as bounded sketches/tests, not machine-checked proof | G06/G38 |
| 35 | Property/snapshot/benchmark infrastructure | WORKING infrastructure; release aggregates retain failures, scoped repairs pass; no fresh full aggregate pass | G04/G25 |
| 36 | Resize coalescing regimes | PARTIAL; controller real, differential/default docs remain | G12 |
| 37 | PID degradation | WORKING budget controller; experimental duplicate remains | G13 |
| 38 | Input fairness | WORKING; input_fairness wired through runtime | G25 |
| 39 | Table themes | PARTIAL; themes render, column/builders incomplete | G17 |
| 40 | Stylesheets | PARTIAL; library exists, promised consumers incomplete | G17 |
| 41 | Composition helpers | WORKING in source; Frame helpers/Layout alias added | G17/G43 |
| 42 | Hyperlinks | WORKING; link registry/OSC 8 presenter | G06/G27 |
| 43 | Focus management | PARTIAL; manager works, accessibility connection incomplete | G46 |
| 44 | Modals | WORKING widget/focus stack; semantic tree incomplete | G46 |
| 45 | Time-travel debugging | PARTIAL; harness library, discoverable consumer missing | G07 |
| 46 | Accessibility/live regions | PARTIAL; runtime tree and ten widget implementations, no demonstrated real AT journey | G09/G46 |
| 47 | i18n/RTL/formatting | PARTIAL; catalogs/plurals/locales, direction/formatting missing | G29 |
| 48 | Queue scheduling | PARTIAL; effect queue opt-in, spawned default needs measurement | G24 |
| 49 | Inline A/B/C strategies | WORKING with new self-test fallback, host proof bounded | G05 |
| 50 | Color profiles/contrast | WORKING; style/color/ANSI code and tests | G25 |
| 51 | Evidence events | PARTIAL; queue depth/VOI improved, disclosure/completeness gaps | G20/G44 |
| 52 | Runtime lanes/shadow execution | PARTIAL; optional Asupersync task executor is selected by its lane, missing feature falls back to Structured, no live dual run | G24 |
| 53 | Effect queue/backpressure | WORKING; effects runtime and tests | G24/G26 |
| 54 | Telemetry schema | PARTIAL; default a11y text redaction repaired, schema/producer coverage remains | G20 |
| 55 | E-graph before layout solver | PARTIAL; module exists, no call from Flex/Grid | G07 |
| 56 | Rope text | WORKING; rope/editor integration | G15 |
| 57 | Full editor feature list | PARTIAL; coalescing/paragraph/clipboard work remains | G15 |
| 58 | Unified degradation cascade | PARTIAL; budget live, separate experimental module | G13 |
| 59 | Runtime cost models | PARTIAL; experimental models, application proof absent | G07/G25 |
| 60 | Gestures | PARTIAL; new hooks, opt-in config and PTY proof remain | G18 |
| 61 | Input protocol list | PARTIAL; parser robust, pixel mouse/DCS/APC incomplete | G36 |
| 62 | Chords/priorities/keymap | PARTIAL; core/serde/tests added, app routing in progress | G14 |
| 63 | Animation | WORKING; widget animation code and tests | G25 |
| 64 | Bayesian capability detection | PARTIAL; ledger/probes live now, host validation remains | G28/G05 |
| 65 | Showcase screen count | PARTIAL; 45 asserted screens, README still says 46 | G06 |
| 66 | Published libraries | WORKING; all 17 crates and versioned docs published as 0.7.0, registry identity and consumers verified | G43 broader negative controls |
| 67 | Windows support | PARTIAL; 0.7.0 MSVC native binary/build/version/help pass; full interactive console/lifecycle matrix remains | G31 |
| 68 | Doctor verification | PARTIAL; 2691 tests, real capture/failure/replay workflows and corrected retained-soak comparison pass; coverage still fails | G22 |
| 69 | Cross-component test location | PARTIAL docs; tests largely in crate test directories | G39 |
| 70 | Mandatory quality gates | PARTIAL; final-candidate Mac fmt/check/Clippy/rustdoc pass, retained aggregates and doctor gates fail; full inventory remains | G04/G42 |
| 71 | Main/legacy branch synchronization | WORKING at audit start: release handoff records both refs at `0ae2c02e`; recheck after this documentation push without Actions | G41 |

Plans add subprocess output under stable inline chrome (G26/G27), suspend/resume
(G32), terminal protocol/resource caps (G36), reproducible optimization budgets
(G25), real browser coordinates/IME/GPU delivery (G23), importer semantics and
evidence (G22), and schema/migration/version contracts (G34/G41/G44). Adjacent
FrankenTerm and OpenTUI specs describe additional products: in-tree Rust models
and fixtures do not prove an absent browser renderer or universal source importer.
Optional SSH transport and machine-checked TLA+ ambitions remain explicit G38
decisions, not silently dropped requirements.

## Bridge plan: G01–G47 obligations (extended by G48–G51 and new children on 2026-10-13, see top)

Retain the original detailed implementation and companion-test beads. The epic
suffixes below belong to `bd-g00-root-epic-ewths`. Closed implementation tasks
do not automatically establish acceptance; preserve in-progress assignments.

| Gap | Suffix | Current bridge obligation |
|---|---|---|
| G01 | .1 | Preserve default-backend fix; source acceptance plus shipped G43 proof. |
| G02 | .2 | Preserve compiled examples; test dependency origin as well as source identity. |
| G03 | .3 | Preserve per-Program signal fix, timeout and soak evidence. |
| G04 | .6 | Preserve delivered native DSR builds and compiler gates; reconcile remaining fuzz/platform/PTY/artifact acceptance against exact receipts without masking failures. |
| G05 | .4 | Preserve probes/overrides/fallback; supported-host and teardown proof. |
| G06 | .5 | Claims ledger, counts/API examples, source/release labels, negative checker tests. |
| G07 | .11 | Experimental gating; judge exported APIs by intended use, not in-tree caller count alone. |
| G08 | .12 | Exact collision guard and regressions delivered; controlled width benchmarks remain. |
| G09 | .13 | Finish tree/panel/PTY acceptance; widget/focus/AT journey in G46. |
| G10 | .14 | Variable heights, stable scroll anchors, VOI and search-screen integration. |
| G11 | .15 | Preserve finite-sample quantile correction; warm-up/degrade/recover and assumption-aware coverage through G45. |
| G12 | .16 | BOCPD/heuristic differential replay, recovery and correct defaults. |
| G13 | .17 | Unify controllers/teardown with parity; deletion decisions separate. |
| G14 | .20 | Shared keymap through apps/help and PTY chord behavior. |
| G15 | .21 | Coalesced undo, paragraph movement, bounded clipboard and wire tests. |
| G16 | .22 | Preserve helpers; filesystem E2E and lifecycle/cancellation proof. |
| G17 | .23 | All nine widget feature commitments and visual/interaction tests. |
| G18 | .24 | Preserve gesture/hover integration; PTY and configuration proof. |
| G19 | .25 | Preserve ranked Help; verify actual application feedback. |
| G20 | .26 | Default announcement-text redaction delivered; complete evidence schemas and actual producer/artifact contracts. |
| G21 | .18 | Hand-chosen experimental SOS route; correct residual solver attribution. |
| G22 | .28 | Preserve actual capture/failure/replay and corrected determinism `.28.7` passes; fix coverage `.28.6`; retain real importer fixture/source scope. |
| G23 | .29 | Preserve deployed touch fix; finish in-tree host, current WASM artifact identity, real GPU/IME and physical mobile proof. |
| G24 | .30 | Executor resolution, side-effect-safe shadow comparison, measured queue policy. |
| G25 | .31 | Latency/bytes/allocation budgets, negative gates, no selected-best-run baselines. |
| G26 | .32 | Agent-shell process stream, cancel/restart, stable chrome, bounded memory. |
| G27 | .33 | Explicit raw/SGR-only trust modes and adversarial one-writer tests. |
| G28 | .19 | SAT ablation and exact fallback; live capability evidence. |
| G29 | .34 | RTL direction/render/cursor and locale changes; explicit formatting scope. |
| G30 | .35 | Executable persistence/macro/simulator/SLO API examples. |
| G31 | .36 | Windows startup/exit and native DSR host matrix with source-bound execution receipts. |
| G32 | .37 | Suspend/resume design and PTY proof; implementation remains bd-d4dtr. |
| G33 | .38 | SIMD experimental until proven; yanking/deletion distinct choices. |
| G34 | .39 | ADR/risk/migration truth, including no-unsafe/no-shim policy conflicts. |
| G35 | .40 | Runnable harness hello-world and truthful CLI/environment docs. |
| G36 | .27 | Pixel mouse/control strings, bounded payloads, fragmentation/fuzz tests. |
| G37 | .7 | Runnable closure evidence, not a substitute prose-checking process. |
| G38 | .41 | Explicit original-plan dispositions; external commitments stay visible. |
| G39 | .8 | Truthful test topology, sustained fuzzing, bounded failure artifacts. |
| G40 | .9 | Preserve deterministic baseline fix; stale-cache/order verification. |
| G41 | .10 | Fail-closed preflight and immutable version identity, extended by G43. |
| G42 | .42 | Fresh integration evidence; native and full-vision milestones, extended by G44. |

#### G43: Preserve shipped consumer proof and finish the wider isolation contract

**September 8 disposition:** 0.7.0 closes the source-versus-published gap.
`.10.3`, publication `.10.5` and publisher `.6.21` are closed with actual
registry/DSR evidence. Both default and slim registry consumers passed the two
documented PTY journeys; all 17 crates and docs are available. `.10.4` remains
open for its broader negative isolation and receipt-portability contract.
The following describes the original gap and the acceptance to preserve,
not a request to republish immutable versions or repeat completed builds.

Add a registry-only lane with isolated workspace, lockfile, Cargo configuration,
target directory and explicit toolchain. Record resolved URLs, versions,
checksums and features; reject path/patch/git substitution when claiming registry
acceptance. Build and run documented minimal and streaming journeys under a PTY.
Retain source-only acceptance separately. `consumer_smoke_e2e.sh --scratch`
assumes `$SCRATCH/target` despite inherited `CARGO_TARGET_DIR`; test this case.
Prepare a new version: rerunning an idempotent publish loop cannot replace
immutable 0.6.0 bytes. Pair identity-validator tests with real post-publication
E2E receipts. Actual publication is a later release task, not this assessment.

#### G44: Release evidence can be vacuous or unrelated to the claimed run

**September 6 disposition:** `.42.3/.42.4` delivered the non-vacuous validator
and negative tests. The following reproduction describes the September 4 defect,
not a claim that it still succeeds. Preserve the corrected contract in DSR and
keep final actual-product acceptance open. Historical reproduction: call
`evaluate({"schema":"ftui.pane.release_evidence","schema_version":1,
"dimensions":{d:{} for d in ALL_DIMS}}, {"classification":"certified"}, "ga")`.
It returns GO with no blocking failures: empty loops satisfy the clauses.
Normal CI has extra aggregation/validation; this is not proof of an actual bad
release. It is a defect in the gate's standalone contract. The evidence validator
checks supplied suites rather than the exact canonical inventory, and runtime
artifact presence is weaker than checked content/provenance.

Require canonical dimensions/suites, positive observed case counts, typed
verdicts and actual exits. Bind certificates to commit/tree, lockfile, toolchain,
target, features, binaries, artifacts and producer/schema versions. Verify all
runtime artifact digests. Missing, stale, skipped, duplicate, zero-case and
substituted evidence cannot become GA success. Golden/differential/soak proof
must concern the same run, not a CLI boolean. Pair validator unit/property tests
with CLI E2E that mutates one obligation of a real passing bundle at a time.
FrankenTerm simulated-engine scorecards must likewise not certify actual GPUs.

#### G45: Mathematical claims need valid contracts and falsification

The finite-sample correction and companion proof (`.43.1/.43.2`) are delivered.
`conformal_predictor.rs` now returns an unbounded/defer result when the required
rank exceeds the calibration sample, uses the exact binary64 rank boundary,
and rounds the finite bound upward. Preserve rank/tie/invalid-alpha/non-finite/
warm-up/reset/bucket tests. This repairs the former clamping defect; it does not
establish unconditional coverage under arbitrary distribution shift. The
remaining claim/assumption work is `.43.3/.43.4`, separate from arithmetic proof.

Create a claim/assumption ledger for conformal, e-process/GRAPA, alpha-investing,
truncated rough paths, CMS and SOS. Separate deterministic identities,
conditional theorems, empirical observations and heuristics. Budget's comment
already disclaims anytime validity. Alpha-investing's E[V]/E[R] claim omits the
stabilizing convention in the literature; discovery rate without truth labels
is not a false-discovery estimate. Truncated signatures do not inherit full
signature uniqueness. Hand-chosen coefficients are not SDP output. Preserve
useful experimental code, correct labels, and test assumption breaks/recovery
with seeds and uncertainty intervals, not an impossible zero-false-alarm oracle.

Primary references: [conformal prediction](https://arxiv.org/abs/2107.07511),
[alpha-investing](https://faculty.wharton.upenn.edu/wp-content/uploads/2011/11/Alpha-investing.pdf),
[signature uniqueness](https://arxiv.org/abs/math/0507536). The mathematical
distinctions use those sources; implementation conclusions come from code.

#### G46: Accessibility must reach an actual user

Frame collection, Program's tree/diff hook, ten widget implementations including
TextArea, and the showcase panel are foundations. Complete Tree/Form/Modal/Toast/Palette
semantics, stable IDs, container hierarchy, focus-manager linkage, modal focus
restoration and live-region priority. Preserve full text for explicitly enabled
local AT, while keeping ordinary tracing/export free of content by default.
The September 4 raw-text tracing defect is repaired (`.26.6/.26.7`): ordinary
tracing records metadata, and evidence text requires explicit opt-in. Preserve
those regressions while connecting local AT; no external disclosure was observed.

Choose a host boundary before an AT library: a terminal process does not own its
emulator's accessibility tree automatically. Deliver one supported real AT/host
journey with actions, focus and announcements, then expand the matrix. Headless
snapshots and ARIA-shaped Rust values cannot substitute for that journey. Pair
semantic/property tests with real-host E2E and secret-canary privacy tests.

#### G47: Pane optimization must control live interaction

The selector/store now has a live Layout Lab consumer (`904bf591`) with native
policy controls (`921135ff`), nested-subtree feasibility (`5e79faa7`) and monotonic
reset/autosave generations (`22446ba0`). The September 4 missing-caller defect
is no longer current. Preserve the conservative oracle and the delivered state,
cursor, redo availability, IDs and rejection outcomes across strategy changes.
Enforce retention with the cursor behind the newest version as well as at head.
Feed actual timings/retained state to monitors, switch atomically on violation,
and prove rollback plus continued interaction. Benchmark equal retained history
and include conversion/render costs. A synthetic soak does not prove that the
user-facing dispatcher selected the engine. Remaining closure requires the
paired total-cost/adoption decision in `.44.1/.44.2`, not another synthetic soak.

### Delivery cuts

1. **Native consumer release:** consumer/capability/DSR acceptance, private
   telemetry, critical budgets, agent-shell/trust journey, supported-platform
   and lifecycle proof, immutable release identity, trustworthy evidence.
2. **Complete interactive framework:** additionally all widget/editor/keymap,
   virtualization/i18n/accessibility and live pane commitments.
3. **Full original vision:** additionally real browser delivery, chosen
   Asupersync/shadow architecture, advanced algorithms with valid guarantees,
   and explicitly resolved original-plan/external commitments.

Each cut needs named mandatory checks, reproducible artifacts and an explicit
unfinished-capability list. Native-ready does not mean all vision delivered.
Optional deletion/yanking decisions do not block reversible implementation.
No files are deleted by this plan; a question bead is not destructive permission.

### Historical skill execution record: 2026-09-04

This section records the September 4 skill execution, not new September 6 work.
Phase 1 and Phase 2 were that dated assessment and bridge. Initial Phase
3a retained the 268-issue bridge and created 22 issues: two new epics and ten
implementation/proof pairs. All mutations use `br`; product issues stay open.
The following frozen prompt governs both initial conversion and regeneration:

```text
OK so please take ALL of that and elaborate on it and use it to create a comprehensive and granular
set of beads for all this with tasks, subtasks, and dependency structure overlaid, with detailed
comments so that the whole thing is totally self-contained and self-documenting (including relevant
background, reasoning/justification, considerations, etc.-- anything we'd want our "future self" to
know about the goals and intentions and thought process and how it serves the over-arching goals of
the project.) The beads should be so detailed that we never need to consult back to the original
markdown plan document. Remember to ONLY use the `br` tool to create and modify the beads and add
the dependencies.
```

**Ambition round 1 — complete user journeys.** Applied the skill's first ambition
prompt and revised this same document. The initial gap-by-module plan missed
cross-module boundaries, so acceptance now follows these concrete journeys:

| Journey | Entry and required outcome | Failure/edge obligations |
|---|---|---|
| New library consumer | Registry install → documented app → input/logs → clean exit | Hidden feature unification/config, wrong version, no TTY, unsupported backend, termios restoration |
| Agent shell | Child process → concurrent stream + editing → cancel/restart | Output flood/injection, resize, queue/memory limits, process crash, no orphan child |
| Accessible interaction | Focus/edit → palette/modal → action/announcement → focus restored | Missing nodes, virtualized items, AT reconnect, queue overflow, private text |
| Pane workspace | Drag/key → history → retention/strategy change → continue | Cancel, rejected operation, mid-history cursor, redo branch, rollback state parity |
| Browser host | Build actual WASM → real host render/input → resize/teardown | Complex graphemes, IME, DPR, DOM ownership, unsupported GPU fallback, reconnect |
| Release approver | Exact candidate → mandatory checks → validated receipt | Missing/stale/zero-case evidence, replaced binary, changed features, registry mismatch |

The native release receives a dedicated acceptance task instead of depending on
completion of every research and adjacent-product epic. Full-vision acceptance
retains those obligations. Each journey names the actual host and dependency
origin; a Rust model test cannot silently stand in for browser or AT interaction.

**Ambition round 2 — proof that can survive an independent replay.** Applied
the second ambition prompt and revised in place. A pass boolean and a valid JSON
schema are insufficient. Extend existing evidence producers/validators with a
portable receipt: relative artifact paths, content digests, exact tested source
and dependency identity, toolchain/features/target, actual command/exits, expected
case inventory, and a bounded reproduction command. Validate after copying the
bundle to a fresh directory; reject path escapes, missing files and mixed runs.
Failing and timed-out runs must retain diagnostic artifacts without being
classified as success. Digests establish identity under a trusted producer;
they do not authenticate a malicious producer or prove the test oracle is sound.
Do not introduce a new certificate service or signing infrastructure for this.

The same rule applies at each boundary: registry package versus checkout,
browser runtime versus Rust simulation, actual AT versus semantic snapshots,
and selected pane execution versus a log label. Existing G37 closure tooling
should consume this evidence, not accept an arbitrary correctly formatted
`test:` or `ci-run:` string as proof. Publishing and external issue/comment
automation remain separate authorized operations, not prerequisites for audit.

**Ambition round 3 — assumptions, exactness and total cost.** Applied the third,
mathematics-focused ambition prompt. The useful mathematical work here is to
make decisions falsifiable: exact order-statistic boundaries, explicit
exchangeability/null assumptions, observational equivalence across pane
representations, and cache identity despite adversarial hashing. For adaptive
features, record the assumption, observable violation, conservative fallback,
recovery condition and measurement overhead. Replay the same input trace through
baseline, candidate and forced-fallback modes; verify semantic equality before
comparing cost. Shadow execution must not duplicate subprocesses, network calls,
clipboard writes or user-visible output.

Promote an optimization only after measuring total user-visible latency,
allocation/retained memory and output bytes on declared workloads. Include cold
start, steady state, long history, adversarial resize/input and failure recovery.
Use paired repeated measurements, uncertainty intervals and fixed exclusion
rules; report regressions and inconclusive results. SAT requires flat/tile/
tile-plus-SAT ablation. Persistent history requires equal retained history and
conversion costs. An algorithm can remain an experimental public API without
being forced into a default path merely to satisfy a reachability script.

The regenerated graph therefore includes a bounded native acceptance milestone
and a shared adaptive-comparison implementation/proof pair, reusing current
benchmark and replay infrastructure. Mathematical novelty without measured
benefit is not a reason to complicate the runtime.

For every Phase 5 pass, apply this frozen prompt verbatim:

```text
Check over each bead super carefully-- are you sure it makes sense? Is it optimal? Could we change
anything to make the system work better for users? If so, revise the beads. It's a lot easier and
faster to operate in "plan space" before we start implementing these things! DO NOT OVERSIMPLIFY
THINGS! DO NOT LOSE ANY FEATURES OR FUNCTIONALITY! Also make sure that as part of the beads we
include comprehensive unit tests and e2e test scripts with great, detailed logging so we can be
sure that everything is working perfectly after implementation. Make sure to ONLY use the `br` cli
tool for all changes, and you can and should also use the `bv` tool to help diagnose potential
problems with the beads.
```

### Completion record and implementation handoff

The complete beads workflow was executed: Phase 1 assessment, Phase 2 bridge,
initial Phase 3a conversion, all three Phase 4 ambition rounds, Phase 3a
regeneration, five Phase 5 refinement rounds, and final `bv` validation. Phase
3b is the skill's alternative for projects without beads; this project uses
Phase 3a. Product implementation is the subsequent work represented by these
issues, not a result claimed by this audit.

Regeneration embedded the expanded journey, replay-evidence and mathematical
contracts into the twenty new implementation/proof tasks, then added the native
acceptance milestone and adaptive-comparison pair. This brought new issues from
22 to 25. Refinement subsequently added five more without dropping browser or
locale-formatting promises.

| Refinement | Concrete changes or checks |
|---|---|
| 1 | Updated nine existing issues: separated checkout from shipped acceptance, corrected current warm-up/default assumptions and stale CLI guidance, recorded the three test failures, and rejected pending mandatory checks as release success. |
| 2 | Revised twelve existing issues: corrected public-API reachability and universal-performance oracles, required side-effect-safe shadow execution, clarified real-service evidence, and separated reversible doctor/browser work from optional scope or deletion decisions. Removed two unnecessary blocking edges. |
| 3 | Revised six existing issues and added five: explicit locale formatting plus its proof, and actual browser packaging, features and host proof. Removed requirements to force every row to WORKING or every ADR to accepted; preserved original functionality as explicit delivery obligations. |
| 4 | Added nine focused refinement notes, refreshed nine stale titles, and established dated-note precedence on the root. Added 92 prerequisite links, including 65 links on existing verification tasks, so acceptance waits for implementation and companion proof. Removed four more optional-decision blockers. Corrected invalid multi-filter Cargo commands. |
| 5 | Read-only review found no further task changes: checked task context and acceptance, all new parent/proof links, issue identity, status preservation, and exact prerequisite ordering. This is convergence of this plan review, not proof that the product is complete or that no future design improvement exists. |

The final audit delta against `21a4e48b` is **30 new issues and 34 existing issues
with revised title, description, acceptance context or notes**, plus additional
dependency-only changes. Across the complete cycle, 106 blocking and 30 parent
links were added, and six unnecessary blocking links were removed. No
pre-existing issue status changed. All nine existing
in-progress assignments remain intact; no implementation was closed by this audit.

Final inventory: **3,033 issues**, comprising **2,788 closed, 236 open and nine
in progress**. The bridge rooted at `bd-g00-root-epic-ewths` contains **298 issues**
(54 closed, 235 open, nine in progress), with **44 child epic workstreams covering
47 audited gaps**. These counts measure the backlog, not the fraction of the
vision delivered.

The new issues below use the common prefix `bd-g00-root-epic-ewths`. Every
implementation has explicit acceptance and a companion proof task with unit,
edge/error, real E2E and diagnostic-log obligations. The native milestone is
itself an acceptance task.

| Work | Implementation / acceptance suffix | Companion proof suffix |
|---|---|---|
| Registry package identity and actual consumer | `.10.3` | `.10.4` |
| Non-vacuous, run-bound release evidence | `.42.3` | `.42.4` |
| Finite-sample conformal calibration | `.43.1` | `.43.2` |
| Mathematical claims and assumptions | `.43.3` | `.43.4` |
| Complete widget/focus semantics | `.13.8` | `.13.9` |
| Real assistive-technology host journey | `.13.10` | `.13.11` |
| Live pane selector, retention and rollback | `.44.1` | `.44.2` |
| Exact width-cache identity | `.12.4` | `.12.5` |
| Announcement privacy at tracing/export boundary | `.26.6` | `.26.7` |
| Reliable armed-pane ESC cancellation | `.6.32` | `.6.33` |
| Paired adaptive comparisons including total cost | `.31.8` | `.31.9` |
| Locale-aware formatting | `.34.5` | `.34.6` |
| Real browser package and full host features | `.29.7`, `.29.8` | `.29.9` |
| Bounded native-consumer release acceptance | `.42.5` | Depends on the required proof tasks |
| New organizing epics | `.43` (G45), `.44` (G47) | Children above |

`bv --robot-triage` and `bv --robot-plan` were rerun after refinement. They report
118 actionable and 127 dependency-blocked non-closed issues. The triage field
`blocked_count: 0` counts the explicit blocked status; it does not mean there
are no prerequisite blockers. The top three ranked ready tasks are the claims
ledger (`.5.2`), pinned CI toolchain (`.6.19`), and runner tooling (`.6.11`).
Alongside those, the release gate (`.42.3`), conformal boundary (`.43.1`), cache
identity (`.12.4`) and tracing privacy (`.26.6`) are concrete correctness work.
The registry release lane (`.10.3`) then establishes what consumers actually get.

Validation checked all 3,033 unique IDs, every dependency target, and each new
issue's single parent. An independent exact topological traversal visited all
3,033 nodes over **4,345 blocking edges**, establishing no scheduling cycle.
The baseline also passed the same check (3,003 nodes, 4,245 blocking edges).
`bv` skips its cycle enumeration above 2,000 nodes; its empty cycle list was
therefore not accepted as proof. Parent-child containment and related links are
not scheduling prerequisites: combining them with blocking edges creates
containment loops and is not the graph used for this conclusion.

#### Reproducible execution record

The four required baseline checks passed: workspace check, workspace Clippy with
warnings denied, formatting, and workspace rustdoc with warnings denied. Full
workspace nextest remained red with the three failures recorded above. The
isolated repetitions used one test filter per command:

```bash
rch exec -- cargo test -p ftui-demo-showcase --test help_keybind_e2e e2e_focus_change_storm_performance -- --exact --nocapture
rch exec -- cargo test -p ftui-harness --test pane_input_pty_e2e pty_escape_cancels_armed_interaction_cleanly -- --exact --nocapture
rch exec -- cargo test -p ftui-widgets inspector::tests::inspector_perf_budget_overlay -- --exact --nocapture
rch exec -- cargo build -p ftui --example minimal_inline
CONSUMER_SMOKE_SKIP_BUILD=1 scripts/consumer_smoke_e2e.sh --out /tmp/ftui-reality-20260904-Oa6ZLn/source-consumer
```

The source consumer exited 0 after producing 222 bytes and rendering ticks.
Its receipt records no alternate-screen entry, bracketed-paste enable/disable,
scroll-region set/reset and a final visible cursor. The showcase controlling-PTY
driver ran Dashboard in both modes: alternate-screen produced 20,807 bytes with
21 matched synchronized-output begin/end pairs and one matched alternate-screen
entry/exit; inline produced 9,600 bytes with 19 matched pairs and no alternate
screen entry. Both exited 0 and restored the original termios exactly. The first
driver lacked a controlling TTY and failed before execution; its corrected run
uses a new session and `TIOCSCTTY`. These checks establish bounded Linux behavior.

The isolated registry fixture successfully resolved a registry lockfile, but
RCH rejected compilation after all workers failed preflight. Local fallback was
disabled by configuration. Neither a successful registry build nor a registry
runtime failure was observed. The actual published 0.6.0 archive establishes
the stale default-feature configuration; fresh-consumer execution stays a
release acceptance obligation. Real Windows/macOS sessions, screen readers,
browser GPU rendering, all feature combinations and controlled benchmark
reruns also remain outside this audit's observed execution.

Scratch receipts include `nextest.log`, `isolated-{focus,escape,inspector}.log`,
`source-consumer/consumer_smoke.jsonl`, `demo-ctty-{alt,inline}.json` and their raw
terminal streams, `pane-empty-gate-repro.json`, `triage-final.json`,
`refinement-5-ordering-review.json`, and registry-attempt logs. The initial
structural-review artifact also contains an all-relationship cycle flag; the
ordering-review artifact explicitly corrects that interpretation using blocking
edges only. Scratch paths are not permanent release receipts.

This report was revised in place. Another session committed and pushed the
shared report/tracker changes in `12f70e4b` and `bde36363` during this audit;
their product source still matches the tested baseline. This completion record
preserves those commits and records the remaining results. Existing untracked
Beads database metadata was left untouched.

Final document checks verified the 71 ordered vision rows, both verbatim frozen
prompts, new issue references and `git diff --check`. `br sync --flush-only`
reported nothing left to export. The required pre-commit UBS invocation received
only Markdown and JSONL; it exited 3 because neither is a supported scanner
language. No scanner ran, so this is not reported as a UBS pass.

---

## Historical assessment: 2026-09-01

> Phase 1 (reality check) and Phase 2 (bridge plan) of the `reality-check-for-project`
> workflow. Code is ground truth for where the project IS; README.md, AGENTS.md and
> `docs/planning/plan-to-create-frankentui-{opus,codex}.md` are the measuring stick for
> where it PROMISED to be. Every verdict below cites a file, a test, a CI run, or a
> command that was actually executed on 2026-09-01 against commit `ab07291f`
> (origin/main was one commit ahead at `fc67ab6e`, a Windows input fix).
>
> The following sections preserve the September 1 assessment and its original
> handoff. The September 4 assessment and completed skill execution above supersede
> its pending-phase instructions and any contradictory current-state claims.

---

## 0. Verdict in one paragraph

The kernel that the README leads with is real, and it is good: the tree compiles with
zero warnings, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --check`
pass, 16,727 tests pass, and the demo showcase starts under a PTY, renders 45 screens,
emits balanced DEC 2026 sync brackets on every frame, uses a DECSTBM scroll region in
inline mode, and restores the terminal cleanly on `q`. But the project is not delivering
on the README's vision as written, for four reasons that compound. (1) A library consumer
who follows the README or `docs/getting-started.md` cannot run anything: the front-page
example does not compile (missing `Widget` import) and, with the crates.io default
features, `App::run()` returns `Err(Unsupported)` because no terminal backend is enabled.
(2) Roughly half of the "alien artifact" intelligence layer the README describes is code
that exists with unit tests but is unreachable from any production path, off by default,
or not even compiled; the README also describes at least 25 APIs, constants and counts
that do not match the code. (3) The flagship flicker-free guarantee is silently disabled
on WezTerm, iTerm2, Apple Terminal, VS Code, `TERM=alacritty` and plain `xterm-256color`
by a conservative identity-based capability policy, with no DECRPM probe to recover it.
(4) `main` CI has not been green in at least the last 60 runs, the `ftui-runtime` unit
test binary can hang forever on a signal-state race (reproduced locally, and the likely
cause of 8-hour CI jobs), and the nightly `doctor_frankentui` verification fails daily.
Meanwhile the bead tracker reports 2,732 of 2,734 beads closed and all 144 epics closed.
Completing the two open beads would close approximately none of the gaps in this document.

---

## 1. Evidence base (what was actually run)

| Check | Result | Evidence |
|---|---|---|
| `cargo check --workspace --all-targets` | pass, 0 warnings | scratchpad `cargo_check.log`, remote worker via rch, 3m36s |
| `cargo clippy --workspace --all-targets -- -D warnings` | pass | scratchpad `cargo_clippy.log` |
| `cargo fmt --check` | pass | exit 0 |
| `cargo test --workspace --no-fail-fast` | 16,727 passed, 1 failed, 7 ignored, then **hung** | 206 test binaries completed; `ftui-runtime` lib binary stuck in `program::tests::run_pending_signal_skips_initial_render_and_subscription_start` for >10 minutes |
| The 1 failing test | `verify_no_regression` (ftui-demo-showcase `tests/baseline_capture.rs:324`) | Reads a gitignored `tests/baseline_results.json` that a stale local copy lacked `terminal_color_depth` for; order-dependent on `capture_baselines` writing it first. Environment artifact, but a design smell. |
| Demo showcase under PTY (kitty identity, no mux vars) | starts, renders, exits 0 on `q`; 26/26 sync pairs, alt-screen enter/leave, mouse and paste restored | Python `pty` driver, scratchpad `demo_nomux_kitty_alt.raw` |
| Demo showcase inline mode (kitty identity) | DECSTBM set once, reset on exit, 25/25 sync pairs, cursor restored | scratchpad `demo_nomux_kitty_inline.raw` |
| Same under `TERM_PROGRAM=WezTerm`, `iTerm.app`, `Apple_Terminal`, `vscode`, `TERM=alacritty`, `TERM=xterm-256color COLORTERM=truecolor`, tmux | **0 sync brackets, 0 DECSTBM** in every case | `TerminalCapabilities::use_sync_output()` returns false; `caps_probe` only runs when color depth is Ansi256 (`program.rs:5175`) |
| Same under `TERM_PROGRAM=ghostty`, `TERM_PROGRAM=Alacritty`, kitty | sync brackets present | identity-based allowlist in `terminal_capabilities.rs` |
| Last completed CI run on main (`33152820289`) | 14 of 22 jobs failed, incl. `Check (ubuntu-latest, nightly)` after 8h35m | `gh run view` |
| Green `ci.yml` runs on main in the last 60 | none | `gh run list --workflow ci.yml --branch main --limit 60` |
| `doctor_frankentui Extended Verification` (scheduled) | failed every day 2026-08-27 .. 2026-09-01 | `gh run list` |
| Beads | 2,734 total, 2,732 closed, 2 open (both P3), 144/144 epics closed | `br stats`, `.beads/issues.jsonl` |
| Rust line count | 1,053,170 lines in 967 files (README says 850K+) | `find`/`wc` |
| Production widget types | 57 distinct `Widget`/`StatefulWidget` implementors outside `#[cfg(test)]` (README says 80+) | python count over `ftui-widgets/src` |
| Demo screens | 45 (`ScreenId` has 45 variants; `all_screens_count` asserts 45; README says 46 in seven places) | `app.rs:679`, `app.rs:7068` |
| crates.io | all 17 library crates at 0.6.0 (README says `ftui = "0.5"`; getting-started says only three crates are published) | crates.io API |
| `scripts/solve_sos_barrier.py` | does not exist and never existed in git history | `ls`, `git log --all` |
| Legacy compatibility branch | now synchronized with `main` on origin (was one commit behind at session start) | `git fetch` |

Five read-only audit agents covered: runtime and Bayesian wiring; render/core/text/style;
widgets/layout/pane/a11y/i18n/extras/showcase; web/backends/harness/doctor/CI; and the
original plan documents plus prior audits. Their file:line evidence is summarized in
Sections 3 to 5. Where a claim was consequential I re-verified it by hand.

---

## 2. The five questions

### 2.1 What specifically IS working right now

- **Render kernel.** 16-byte `Cell` with a compile-time size assertion; immutable-dimension
  `Buffer` with scissor/opacity stacks and per-row dirty tracking; diff with row-skip,
  4-cell blocks, per-row dirty-span union and `ChangeRun` coalescing; Bayesian diff-strategy
  selection with the README's exact priors (alpha 1, beta 19, decay 0.95, p95 conservative
  mode) wired through `TerminalWriter`; presenter with SGR state tracking, CUP/CHA cost
  model, OSC 8 links, and DEC 2026 brackets when capabilities allow. Proof tests for
  Theorems 1 to 4 exist in `ftui-harness/tests/render_no_flicker_proof.rs`.
- **Runtime loop.** `Model`/`Cmd`/subscriptions, effect queue with telemetry and
  backpressure, resize coalescer (heuristic regime detection by default), input fairness
  guard (Jain's index, 0.8 threshold, wired), PID budget controller in `ftui-render/src/budget.rs`
  wired by default through the load governor, evidence sink emitting `diff_decision`,
  `budget_decision`, `guardrail_snapshot`, `fairness_decision`, state persistence
  (`StateRegistry`, auto-load/save), input macro record/replay, headless `ProgramSimulator`.
- **Inline mode.** Scroll-region, overlay and hybrid strategies exist and are selected from
  capabilities; `write_log` sanitizes by default; one-writer rule enforced by
  `TerminalWriter`; RAII teardown restores raw mode, alt screen, mouse, paste and cursor
  (verified empirically, including panic hook installation).
- **Pane workspace.** `PaneTree`, operations, interaction timeline with undo/redo/replay,
  drag-resize machine, inertial throw, pressure snap, selection, intelligence modes, ghost
  preview, magnetic docking, terminal and web adapters; integrated in Dashboard, Widget
  Gallery and Layout Lab; dedicated E2E scripts.
- **Widgets.** 57 production widget types including Block, Paragraph, List, Table (with
  `TableTheme` consumed), TextInput, TextArea, Tabs, ProgressBar, Sparkline, Tree,
  CommandPalette (Bayesian scorer with the README's exact prior odds and an explainable
  ledger), Modal stack with focus integration, JsonView, FilePicker, VirtualizedList, Toast,
  Spinner, Scrollbar, and the animation system (spring, easing, stagger) used by modal/toast.
- **Demo showcase.** 45 screens, 419 insta snapshots plus 7 goldens, `BLESS=1` honored,
  Mermaid engine (about 43K lines), Doom/Quake easter eggs, text effects.
- **Quality gates that pass today.** check, clippy `-D warnings`, fmt, 16.7K unit and
  integration tests, fuzz targets exist, 74 E2E scripts exist.
- **Plan-doc items delivered.** One-writer rule, sanitize-by-default `write_log` and
  `LogSink`, PTY capture (feature), stdio capture (feature), render thread (feature),
  `view_string()` easy mode (`StringModel`, `App::string_model`), export to HTML/SVG and
  asciicast, terminal-model property tests, Unicode width corpus, input parser fuzzing,
  deterministic simulator and snapshots.

### 2.2 What is NOT working or not implemented

Grouped by the kind of gap. Full per-claim tables are in Sections 3 to 5.

**A. Consumer onboarding is broken (blocks the "Getting Started (Library Consumers)" promise).**

1. README "Minimal API Example" does not compile: `Paragraph::new(text).render(area, frame)`
   needs `use ftui_widgets::Widget` (`paragraph.rs:291` has no inherent `render`).
2. With default features, `App::run()` is a stub returning
   `Err(Unsupported, "enable crossterm-compat feature to use AppBuilder::run()")`
   (`program.rs:7115`). `ftui-runtime` has `default = []`; the `ftui` facade's default is
   `["runtime", "extras"]` and its `crossterm` feature is not default. Neither README nor
   `docs/getting-started.md` mentions any feature. The demo works only because
   `ftui-demo-showcase` enables `native-backend` and `crossterm-compat` itself.
3. The native `ftui-tty` backend (which `ftui-core` calls the preferred one, labelling
   crossterm "legacy") is not reachable through the `ftui` facade at all.
4. `docs/getting-started.md` claims only `ftui-core`, `ftui-layout`, `ftui-i18n` are on
   crates.io; README says all 17 are (17 are, at 0.6.0). README says `ftui = "0.5"`.
5. `cargo run -p ftui-harness --example minimal` (README "hello world") is a `wrap_text`
   debugging scratch that never opens a terminal. `FTUI_HARNESS_VIEW=dashboard cargo run -p
   ftui-demo-showcase` is ignored by the showcase (it uses `--screen=N` / `FTUI_DEMO_SCREEN`).
6. `view_string()` / `StringModel` (plan section 0.8.2) exists but is not re-exported from
   `ftui::` or the prelude and is absent from README and getting-started.

**B. The intelligence layer is largely dead, off by default, or mis-described.**

Dead means implemented and unit-tested but unreachable from `Program`, `Frame`,
`TerminalWriter`, any widget, or the demo:

| Module | Lines | Status | Evidence |
|---|---|---|---|
| `ftui-text/src/width_cache.rs` (`WidthCache`, `TinyLfuWidthCache`, `S3FifoWidthCache`) | 2,608 | DEAD; production width path is uncached `ftui_core::text_width` | no constructor outside docs/tests/benches |
| `ftui-core/src/gesture.rs` `GestureRecognizer` | 2,125 | DEAD; zero callers; defaults are 3 cells / 300 ms, README says 2 / 500 | agent grep |
| `ftui-core/src/hover_stabilizer.rs` (CUSUM) | 1,061 | demo-only (`mouse_playground`); Table hover is a plain compare | `table.rs:608` |
| `ftui-core/src/keybinding.rs` | 1,913 | Only an Esc-Esc `SequenceDetector`; no priorities, chords, conflict detection, or load/save | `keybinding.rs:308-416` |
| `ftui-core/src/caps_probe.rs` Bayesian log-BF ledger | part | built only by the `terminal_capabilities` demo screen; production `probe_capabilities_unix` sets plain booleans; no cache (S3-FIFO claim false) | `caps_probe.rs:158-200, 1153` |
| `ftui-render/src/diff.rs` summed-area table | part | SAT is computed but never queried; tile skip uses a boolean grid and only engages at 12,000+ cells | `diff.rs:763-805, 1010-1026` |
| `ftui-render/src/roaring_bitmap.rs` | | DEAD | zero non-test callers |
| `ftui-text` bidi / shaping / normalization / tier_budget | 3,200+ | feature-gated wrappers over `unicode-bidi`, `rustybuzz`, `unicode-normalization`; not in the Paragraph/wrap path; `shaping` feature enabled by no crate | `Cargo.toml:14-20` |
| `ftui-runtime/src/eprocess_throttle.rs` (GRAPA) | | DEAD; budget.rs has its own separate e-process | agent 1 item 9 |
| `alpha_investing.rs`, `rough_path.rs`, `flat_combine.rs`, `lens.rs`, `conformal_stages.rs`, `resize_sla.rs`, `diff_evidence.rs`, `telemetry_schema.rs` (constants never referenced) | | UNREFERENCED (only in-file tests) | agent 1 item 23 |
| `allocation_budget.rs`, `flake_detector.rs`, `degradation_cascade.rs`, `conformal_frame_guard.rs`, `conformal_alert.rs`, `sos_barrier.rs`, `cost_model.rs`, `ivm.rs`, `slo.rs`, `policy_config.rs`, `validation_pipeline.rs` | ~15K | TEST-ONLY | agent 1 items 9-15 |
| `timeline_aggregator.rs` (990), `countmin_sketch.rs` (1,022) | 2,012 | NOT COMPILED: no `pub mod` in `lib.rs` (the README's PAC-Bayes claim points here) | `lib.rs` |
| `ftui-layout/src/egraph.rs` | 1,733 | DEAD; not on `Flex::split`/`Grid::split` | no callers of `solve_layout` in egraph |
| `ftui-layout/src/cache.rs` `S3FifoLayoutCache` | | DEAD (`CoherenceCache` is live) | `table.rs:380` |
| `ftui-widgets/src/height_predictor.rs` | 1,079 | DEAD; not used by `VirtualizedList`; VOI remeasurement does not exist | agent 3 item 4 |
| `ftui-widgets/src/fenwick.rs` | 851 | opt-in mode nobody opts into; `virtualized_search` and `log_search` do not use `VirtualizedList` | `virtualized.rs:122,164` |
| `command_palette::ConformalRanker` | | DEAD (exported, unused; `rank_confidence.rs` is a 2-line "superseded" stub) | `scorer.rs:973` |
| `hint_ranker.rs` | 846 | demo-only (`command_palette_lab`); not used by Help/StatusLine as README implies | agent 3 item 3 |
| `ftui-a11y` tree | 2,019 | 9 widgets implement `Accessible` but nothing calls `accessibility_nodes()`; `A11yTreeBuilder::new` has no non-test caller; `accessibility_panel` shows theme toggles, not the tree | verified by grep |
| `DecisionCard`, `DriftVisualization`, `CachedWidget`, `ErrorBoundary<W>`, `TimeTravel` (harness) | | implemented and tested, no production or demo consumer | agent 3 section G |
| Approximately 30 of 63 declared `ftui-runtime` modules (about 25K lines) | | not reachable from any production path | agent 1 item 23 |

Off by default or a silent fallback:

- BOCPD: `CoalescerConfig::default().enable_bocpd = false` (`resize_coalescer.rs:202`); the
  default regime detector is a 10/5 events-per-second heuristic. The README presents BOCPD
  as how resize coalescing works.
- Conformal frame-time predictor: `conformal_config: None` by default (`program.rs:3008`);
  only `ftui-harness/src/main.rs` and tests enable it. The showcase does not.
- VOI sampling: used only for `inline_auto` height remeasure; defaults in `VoiConfig` are
  alpha 1 / beta 1 / max 250 ms / min 0 / cost 0.01, not the README's 1 / 9 / 1000 / 100 / 0.08
  (those are `InlineAutoRemeasureConfig` values).
- Queueing scheduler (SRPT/Smith/aging): used only with the `EffectQueue` backend; default
  lanes spawn a thread per task.
- Asupersync lane: `RuntimeLane::resolve()` maps Asupersync to Structured unconditionally
  (`program.rs:2734-2742`); `RolloutPolicy::Shadow` is a startup log line, not a shadow run.
  The `asupersync-executor` feature is real but reachable only via explicit backend selection.
- SOS barrier: `scripts/solve_sos_barrier.py` never existed; `sos_barrier_coeffs.rs` holds
  hand-typed round constants under a header saying "Auto-generated ... 2026-03-05"; the
  evaluator is not used for frame admissibility.
- Guardrails: `check_frame(memory_bytes, 0)` hardcodes queue depth 0 (`program.rs:6117`)
  even though `queue_telemetry().in_flight` is available (open bead bd-1za0z).

**C. README APIs, constants and counts that do not match the code.**

| README says | Code has |
|---|---|
| `frame.render_widget(w, area)`, `frame.render_stateful_widget(...)`, `frame.area()` | none of these; pattern is `widget.render(area, frame)`; `frame.width()`/`height()` |
| `Layout::horizontal([Constraint::Percentage(30), ...]).split(frame.area())` | `Flex::horizontal().constraints(..).split(area)`; `Percentage(f32)`; no `Layout` type in ftui-layout |
| `focus_manager.register("input1", FocusNode::new()); set_next(..)` | `FocusId = u64`; `graph.insert(FocusNode::new(id, bounds))`, `connect(from, NavDirection, to)`; `focus_next/prev` exist |
| `modal_stack.push(ConfirmDialog::new("Delete file?"))` | `push(Box<dyn StackModal>)`; `Dialog::confirm(title, msg)`; `ConfirmDialog` is a form widget in ftui-extras |
| `frame.link_registry().register(url)`; `cell.link_id = id` | `Frame::register_link/with_links/set_links`; `Cell::with_link(u32)`, `cell.link_id()` (24-bit packed in `CellAttrs(u32)`) |
| Cell layout content 4 + fg 4 + bg 4 + attrs 2 + link 2 | content 4 + fg 4 + bg 4 + `CellAttrs(u32)` = 8 flag bits + 24-bit link id |
| `GraphemeId` width in bits [31:25], 16M slots, width 0-127 | width 4 bits [30:27], generation 11 bits, slot 16 bits: 64K slots, width 0-15 |
| `TimeTravel::new(); record(frame); seek(i); current()` | `new(capacity)`, `record(&Buffer, FrameMetadata)`, `get(idx)`, `rewind(steps)`; `seek` is on `TimeTravelInspector` |
| `Stylesheet::new(); sheet.register(..); sheet.get(..).unwrap_or_default()` | `StyleSheet::define/get -> Option<Style>/get_or_default/compose`; no widget consumer |
| `TableTheme::modern().with_stripe_period(2).with_header_style(..).with_selection_style(..)` | presets `aurora` ... `terminal_classic`; no `modern`, no such builders; striping is a fixed `row_alt` style; no per-column truncation/alignment; no CUSUM hover |
| 9 border styles | `BorderType` has 5 (Square, Ascii, Rounded, Double, Heavy) |
| `Cmd::perform(future, mapper)`, `Cmd::SetClipboard/GetClipboard`, `tick_every`, `file_watcher` | `Cmd::task/task_with_spec/task_named`; no clipboard variants (only inbound `Event::Clipboard`); `Every` subscription; no FS watcher |
| `frame.checksum()`, `MacroPlayer::next() -> (event, delay)`, `simulator.send_event` | `ftui_harness::golden::compute_buffer_checksum`; `MacroPlayer::step/replay_all/replay_with_timing`; `sim.inject_events` |
| `PersistenceConfig::new().with_auto_save(true).with_backend(FileBackend::new(..))`, `MemoryBackend` | `PersistenceConfig::with_registry(Arc<StateRegistry>).auto_load(bool).auto_save(bool)`; `FileStorage` (feature `state-persistence`), `MemoryStorage` |
| `field_lens!` macro | no `macro_rules!` in `lens.rs`; only `compose` |
| `slo.yaml` with `objectives / budget_us / window_seconds / error_budget_pct` | hand-rolled parser for `regression_threshold`, `noise_tolerance`, `safe_mode_*`, `metrics: {metric_type, max_value, max_ratio, safe_mode_trigger}`; safe mode never enters `Program` |
| Evidence events `resize_decision`, `conformal_gate`, `degradation_event`, `queue_select`, `voi_sample` | `decision`/`decision_evidence`/`regime_transition`, folded into `budget_decision`, `effect_queue_select`, and `voi_*` never written |
| Degradation ladder Full, SimpleBorders, NoColors, TextOnly | Full, SimpleBorders, NoStyling, EssentialOnly, Skeleton, SkipFrame |
| Editor: undo coalescing, paragraph movement | `push_undo` pushes every op; no coalescing; no paragraph movement |
| Input "history"; Textarea "syntax hooks"; Progress "indeterminate"; JsonView "collapse/expand"; Sparkline "min/max markers" | none of these exist (`TextInput` doc points to `undo::HistoryManager`; `ProgressBar` has no indeterminate mode) |
| "Plus" widget names `Cached`, `DragHandle`, `Inspector`, `NotificationQueue`, `ValidationError` | `CachedWidget`, no `DragHandle` (`DragPreview`/`Draggable`/`DropTarget`), `InspectorOverlay`, `NotificationStack`, `ValidationErrorDisplay` |
| 46 screens, 11 categories, screens `3d_data` and `quake` | 45 screens, 6 categories, no `3d_data` screen, `quake_easter_egg` |
| VFX list credited to ftui-extras | only Metaballs and Plasma are library code; the rest live in the demo's `visual_effects.rs` |
| Command palette BF word-boundary about 2.0, position proportional to 1/pos, length proportional to 1/len | `1 + 0.3 * boundaries`, `1 + 0.5/(pos+1)`, `1 + 0.2 * (qlen/tlen)`; tag 3.0 and gap penalty match |
| i18n: number/date formatting, LTR/RTL via ftui-text bidi, demo in EN/FR/DE/JA/AR | string catalog + plural rules only; no formatting; no bidi integration; demo has en/es/fr/ru/ar/ja |
| Benchmarks `diff/identical_100x50 1.2 µs`, `sparse 8.3 µs`, `dense 45 µs` | no 100x50 or `dense` bench; checked-in 2026-02-03 results are 80x24/120x40/200x60 (identical 1.81 µs) |
| `prop_diff_soundness`, `counterexample_dirty_soundness` | do not exist; nearest are in `proptest_diff_invariants.rs` |
| Architecture diagram "TerminalSession (crossterm)" (also AGENTS.md) | crossterm is optional and labelled legacy; native `ftui-tty` is the stated preference; neither is default for consumers |
| "Hybrid" inline strategy is default with runtime DECSTBM-reliability fallback | selection is static from capabilities; Hybrid and ScrollRegion are handled identically in the writer; mux detection is the only fallback |

**D. Terminal-compatibility policy silently defeats the flicker-free promise.**

Measured with the real binary under a PTY, `q` sent after 2 seconds:

| Identity | sync brackets | DECSTBM (inline) |
|---|---|---|
| kitty (`TERM=xterm-kitty` + `KITTY_WINDOW_ID`) | yes (26/26) | yes |
| `TERM_PROGRAM=ghostty` | yes | yes |
| `TERM_PROGRAM=Alacritty` | yes | yes |
| `TERM=alacritty` (what Alacritty actually sets) | **no** | **no** |
| `TERM_PROGRAM=WezTerm` (with or without `WEZTERM_PANE`), `TERM=wezterm` | **no** (treated as a multiplexer) | **no** |
| `TERM_PROGRAM=iTerm.app` (+ `LC_TERMINAL=iTerm2`) | **no** | **no** |
| `TERM_PROGRAM=Apple_Terminal`, `vscode` | no | no |
| `TERM=xterm-256color COLORTERM=truecolor` | **no** | **no** |
| tmux | no (correct) | no (correct) |

`caps_probe::probe_capabilities` (which can ask DECRPM `?2026$p`) runs only when the color
depth resolved to Ansi256 (`program.rs:5175`), so truecolor terminals are never probed. The
README's "Guarantee: No partial frames ever visible" and "Theorem 1" are conditional on an
allowlist that excludes most terminals people use, including the terminal this repository's
owner appears to develop in (this session runs under WezTerm).

**E. CI, test health, and process.**

- `main` CI has had no green `ci.yml` run in at least the last 60; the last completed push
  run failed 14 of 22 jobs including the basic `Check` matrix (one job ran 8h35m before
  failing, consistent with a hang). The newest push run has been queued for over five hours.
  Root causes per job are in Section 5 (agent 4).
- Reproducible hang: `ftui-runtime` lib tests block forever in
  `run_pending_signal_skips_initial_render_and_subscription_start`. Root cause in code:
  `record_pending_termination_signal` writes a process-global atomic; only two tests take
  `with_test_signal_serialization`, while every headless test constructor
  (`headless_program_with_resolved_config`, `program.rs:11274`) and production teardown
  (`program.rs:5490`) call `clear_termination_signal()` unconditionally. Any parallel test
  clears the pending signal between `record` and the first `observed_termination_signal()`
  check, and `run()` then blocks in the headless event loop with nothing to wake it. No
  per-test timeout exists in CI, so this becomes a multi-hour job.
- `verify_no_regression` depends on a gitignored file that another test in the same binary
  writes: order-dependent and stale-file-sensitive.
- `doctor_frankentui Extended Verification` fails on every scheduled run since at least
  2026-08-27.
- `tests/baseline.json` is consumed by `scripts/perf_regression_gate.sh`, which no workflow
  invokes; the `benchmarks` job runs `bench_budget.sh --quick` only on pushes to main with
  loosened 1.5x envelopes; startup/first-frame/shutdown budgets are skipped as
  "non_criterion_baseline". README performance numbers are not backed by any checked-in
  artifact.
- Prior "reality-gap" epic bd-i80el (2026-04-09) restored green gates and doc truth for one
  day; nothing kept them true. `docs/reports/deep-codebase-review-final.md` declares
  "Release Ready" with no evidence links; `docs/risk-register.md` says all risks mitigated
  in its summary while its detail rows still say "Planned"/"Designed"; `docs/main-todo-bead-map.md`
  is unchecked despite closed beads; ADR-004/005/006/008/010 are still PROPOSED.

**F. Plan-document Definition-of-Done items never delivered.**

- The primary real-world target (a Claude Code / Codex-style agent harness session powered by
  ftui) has no in-tree consumer beyond `ftui-harness`, and no bead names one.
- `write_raw()` / semi-trusted SGR passthrough (ADR-006's opt-in half): not started.
- Adversarial escape-injection PTY tests: unit-level only.
- Perf budgets at 120x40 / 200x60, input parse+dispatch under 100 µs, bytes-emitted
  O(changes), wrap 200 lines under 2 ms, allocations per frame: no gate enforces any of them.
- SIMD chapter: `ftui-simd` is a 17-line doc-only crate that nothing depends on (yet it is
  published on crates.io at 0.6.0).
- SSH extra: not started. Windows native backend: deferred (plan-only). SIGTSTP/SIGCONT:
  open bead bd-d4dtr; `kill -TSTP` leaves the shell in raw mode.
- "Inline never clears full screen" invariant has no named test.
- The `tests/` workspace directory that AGENTS.md says holds cross-component integration
  tests contains no Rust files (shell E2E scripts and fixtures only).

### 2.3 What is blocking us

1. **No truth mechanism between README and code.** Claims were written from plans and bead
   titles, then never checked against the code; nothing fails when they drift. This is the
   root cause of Section 2.2.C and most of 2.2.B.
2. **No "reachable from production" definition of done.** Hundreds of beads were closed on
   "module + unit tests exist". Wiring into `Program`/`Frame`/widgets was treated as
   optional, so the intelligence layer accreted as parallel, unused implementations
   (three width caches, two e-process controllers, two degradation ladders, two evidence
   ledgers, two CUSUM allocation monitors).
3. **Red CI normalized.** With no green run in 60 attempts, failures carry no signal; the
   hang has survived since March because nothing distinguishes it from runner starvation.
4. **Feature-flag defaults optimized for the demo, not the consumer.** The showcase enables
   everything; the published facade enables nothing that can open a terminal.
5. **Conservative-by-identity capability policy with no probing on the common path.**
6. **Bead count as the progress metric.** 99.9% closure with the front-page example broken
   is the "bead completion illusion" this workflow exists to catch.

### 2.4 Would implementing all open and in-progress beads close the gap?

No. There are two open beads and zero in progress. bd-d4dtr (SIGTSTP/SIGCONT) and
bd-1za0z (guardrail sensor semantics, resize telemetry classification, queue depth wiring)
are real but narrow P3 items. Closing both leaves every item in 2.2.A, 2.2.C, 2.2.D, 2.2.E
and 2.2.F untouched and fixes one line of 2.2.B (queue depth). Coverage of the vision by
the tracker is effectively zero.

### 2.5 Vision goals not covered by ANY bead (NO_BEAD)

- Working `App::run()` under the facade's default features; documented backend selection.
- README/getting-started examples that compile and run (a doc-test mechanism).
- Truthful README claims ledger (counts, APIs, constants, algorithms actually on the path).
- Wiring or quarantining of every dead module in 2.2.B (no bead covers width cache, a11y
  tree construction, height predictor, e-graph, hint ranker, SAT, gesture recognizer,
  keybinding system, e-process/alpha-investing monitors, SLO safe mode, IVM, lenses, ...).
- Capability probing for DEC 2026 / DECSTBM on truecolor terminals; WezTerm, iTerm2,
  Alacritty (`TERM=alacritty`), VS Code, xterm handling; compat matrix assertions in CI.
- Fixing the signal-state test race and adding per-test timeouts; green-main policy.
- `doctor_frankentui` nightly failures (see Section 5 for scope decision).
- `write_raw()` opt-in; adversarial PTY injection tests; SSH extra decision.
- Perf gates: 120x40 / 200x60 present budgets, input latency, bytes emitted, wrap, allocs;
  running `perf_regression_gate.sh` in CI; backing README numbers with artifacts.
- A real agent-harness consumer app (the plan's primary target).
- Keybinding system as described (priorities, chords, conflict detection, serialization).
- Editor undo coalescing, paragraph movement, outbound clipboard commands, FS-watch
  subscription, `tick_every` convenience.
- ADR finalization, risk register and execution tracker refresh, `ftui-simd` decision.
- Widget feature claims: indeterminate progress, JsonView folding, Textarea syntax hook,
  Input history, Sparkline markers, border styles.
- i18n formatting and bidi integration (or retracting the claims).

---

## 3. Vision checklist (README + AGENTS.md)

Status legend: WORKING, PARTIAL, DEAD (exists, unreachable in production), OPT-IN (off by
default), WRONG_API (exists, README shape wrong), NOT_STARTED, UNPROVEN.

| # | Goal | Source | Status | Evidence |
|---|---|---|---|---|
| 1 | Inline mode with scrollback preservation and stable chrome | README TL;DR | WORKING (identity-gated) | DECSTBM + sync under kitty/ghostty; overlay elsewhere |
| 2 | Deterministic Buffer -> Diff -> Presenter -> ANSI | README | WORKING | diff.rs, presenter.rs, proofs in harness |
| 3 | One-writer rule | README, plan 0.9.1 | WORKING | TerminalWriter; docs/one-writer-rule.md |
| 4 | RAII cleanup even on panic | README | WORKING (gap: SIGTSTP) | terminal_session.rs:1178,1197; ftui-tty RawModeGuard; empirical |
| 5 | Composable crates, add only what you need | README | PARTIAL | facade defaults cannot open a terminal |
| 6 | 80+ widgets | README | PARTIAL | 57 production types |
| 7 | Pane workspaces with drag/dock/snap/throw/undo | README | WORKING | pane.rs, layout_lab.rs |
| 8 | Web/WASM backend, runs in browser | README | see Section 5 | agent 4 |
| 9 | Bayesian diff strategy | README | WORKING | diff_strategy.rs wired in terminal_writer |
| 10 | BOCPD resize coalescing | README | OPT-IN (off) | resize_coalescer.rs:202 |
| 11 | VOI sampling for expensive ops | README | PARTIAL (inline_auto only) | program.rs:6266 |
| 12 | E-process / GRAPA anytime-valid monitors | README | PARTIAL: budget.rs has its own; eprocess_throttle DEAD | agent 1 item 9 |
| 13 | Conformal frame-time gating (Mondrian) | README | OPT-IN (None by default) | program.rs:3008 |
| 14 | Multi-stage conformal monitors | README | DEAD (`conformal_stages` unreferenced) | agent 1 |
| 15 | CUSUM allocation + hover | README | DEAD / demo-only | alloc_budget doc-ref only; hover in mouse_playground |
| 16 | Alpha-investing FDR across monitors | README | UNREFERENCED | alpha_investing.rs |
| 17 | Flake detector for E2E timing | README | DEAD | only proptest file |
| 18 | Rough-path signatures | README | UNREFERENCED | rough_path.rs |
| 19 | SOS barrier certificates (SDP-solved) | README | DEAD + provenance false | no script; hand-typed coeffs |
| 20 | S3-FIFO cache for caps + width | README | DEAD | width_cache.rs, cache.rs |
| 21 | W-TinyLFU width cache + PAC-Bayes CMS | README | DEAD / NOT COMPILED | width_cache.rs; countmin_sketch.rs orphan |
| 22 | Flat combining | README | UNREFERENCED | flat_combine.rs |
| 23 | Bidirectional lenses `field_lens!` | README | WRONG_API / DEAD | lens.rs |
| 24 | IVM DAG | README | DEAD | ivm.rs |
| 25 | SLO schema + safe mode | README | WRONG_API / DEAD | slo.rs |
| 26 | State persistence | README | WORKING (API names wrong) | state_persistence.rs, program.rs:3224 |
| 27 | Input macro record/playback | README | WORKING (player API wrong) | input_macro.rs |
| 28 | Headless simulator | README | WORKING (`checksum` name wrong) | simulator.rs |
| 29 | Frame arena in hot path | README | WORKING (light use) | frame.rs:470; only input.rs + dashboard use it |
| 30 | Grapheme pool with width bits | README | WORKING (bit layout wrong in README) | cell.rs:34-48 |
| 31 | Synchronized output every frame | README | WORKING (identity-gated) | Section 2.2.D |
| 32 | Elm architecture Model/Cmd/Subscriptions | README | WORKING (`perform`, `tick_every`, `file_watcher` missing) | program.rs |
| 33 | Zero unsafe | README, AGENTS | WORKING | 20/20 crates forbid; ftui-core `cfg_attr(not(test))` |
| 34 | Formal proof sketches Theorems 1-4 | README | WORKING (file names differ) | harness render_no_flicker_proof.rs |
| 35 | Property tests, snapshots, benches | README | WORKING; bench numbers unbacked | proptest files; 419 snaps |
| 36 | Resize coalescing regimes | README | WORKING (delays 16/40 ms not 200/20) | resize_coalescer.rs:194 |
| 37 | Budget degradation PID | README | WORKING (level names wrong) | budget.rs |
| 38 | Input fairness guard | README | WORKING | input_fairness.rs, program.rs:5676 |
| 39 | Table theming engine | README | PARTIAL / WRONG_API | table_theme.rs |
| 40 | Stylesheet | README | WRONG_API / no consumer | stylesheet.rs |
| 41 | Widget composition helpers `render_widget`, `Layout` | README | WRONG_API | frame.rs, ftui-layout lib.rs |
| 42 | Hyperlinks | README | WORKING (API wrong) | link_registry.rs, presenter OSC 8 |
| 43 | Focus management | README | WORKING (API wrong) | focus/manager.rs |
| 44 | Modal system | README | WORKING (API wrong) | modal/stack.rs |
| 45 | Time-travel debugging | README | DEAD (no consumer), API wrong | time_travel.rs |
| 46 | Accessibility tree, live regions | README | DEAD (never built at runtime) | ftui-a11y; no callers |
| 47 | i18n formatting/bidi/5 languages | README | PARTIAL (catalog + plurals only) | ftui-i18n |
| 48 | Queueing scheduler SRPT/Smith/aging | README | OPT-IN | program.rs:3884 |
| 49 | Inline strategies A/B/C auto-selected | README | WORKING (Hybrid == ScrollRegion) | inline_mode.rs:93-107 |
| 50 | Color system profiles + WCAG | README | WORKING | color.rs, ansi.rs |
| 51 | Evidence sink categories | README | PARTIAL (names differ; `voi_sample` never written) | agent 1 item 6 |
| 52 | Runtime lanes + rollout + shadow-run | README | PARTIAL (Asupersync falls back; Shadow is a label) | program.rs:2734, 4909 |
| 53 | Effect queue telemetry + backpressure | README | WORKING | effect_system.rs |
| 54 | Telemetry schema targets | README | PARTIAL (constants unused; literals match) | telemetry_schema.rs |
| 55 | E-graph layout optimizer before solver | README | DEAD | egraph.rs |
| 56 | Rope text engine | README | WORKING (ropey wrapper) | rope.rs, textarea |
| 57 | Editor core features | README | PARTIAL | editor.rs |
| 58 | Degradation cascade module | README | DEAD (real controller is budget.rs) | degradation_cascade.rs |
| 59 | Cost models (cache / M-G-1 / batching) | README | DEAD | cost_model.rs |
| 60 | Gesture recognizer | README | DEAD | gesture.rs |
| 61 | Input parser (CSI/SS3/DCS/OSC/APC, kitty, paste, mouse) | README | WORKING (APC/SOS/PM as Alt introducers; no 1016 pixel mouse) | input_parser.rs |
| 62 | Keybinding system | README | NOT_STARTED as described | keybinding.rs |
| 63 | Animation system | README | WORKING | animation/ |
| 64 | Bayesian capability detection | README | DEAD in production (demo builds ledger) | caps_probe.rs |
| 65 | 46 demo screens, gallery table | README | WRONG (45; names) | app.rs |
| 66 | crates.io: all 17 libraries | README | WORKING (getting-started contradicts) | crates.io |
| 67 | Windows support | README FAQ | PARTIAL | docs/WINDOWS.md; Section 5 |
| 68 | doctor_frankentui verification stack | README, AGENTS | see Section 5 | daily CI failure |
| 69 | Cross-component tests in workspace `tests/` | AGENTS | WRONG (no .rs files) | tests/ |
| 70 | Mandatory gates green (check/clippy/fmt/tests) | AGENTS | PARTIAL locally, RED in CI | Section 1 |
| 71 | Legacy compatibility branch synchronized with `main` | AGENTS | WORKING (after fc67ab6e) | git |

Plan-document goals (agent 5's 46-item checklist) are folded into Sections 2.2.F and 7;
the NO_BEAD list is in 2.5.

---

## 4. Bead landscape

- 2,734 beads; 2,732 closed; 2 open (P3); 0 in progress; 144 of 144 epics closed.
- Creation: Jan 168, Feb 2,415, Mar 102, Apr 8, Jun 28, Jul 12, Aug 1. Closure: Feb 2,278,
  Mar 173, Apr 7, May 37, Jun 166, Jul 67, Aug 4. Commits: Feb 2,368, then 236 / 165 / 51 /
  229 / 122 / 36.
- 190 closed beads have a null close reason; 663 say only "done".
- Silent scope cuts recorded only in closing notes (curated): Windows native backend
  "defer implementation" (bd-lff4p.4.9), Windows Terminal "deferred" (bd-1xo), FRP "NOT
  implemented" (bd-16pal), Aho-Corasick "deferred" (bd-12o8.8), CI E2E gate
  "environmentally unmeetable" (bd-1dccp), layout-solver integration "can be follow-up"
  (bd-2dow.5), "App builder compiles (even if not implemented)" (bd-10i.2.7), nine
  FrankenTermJS features each with an "Out of Scope" block (bd-2vr05.*), SIGTSTP split to
  the still-open bd-d4dtr.
- The last months of swarm activity were FrankenTermJS/xterm parity and pane workspace
  polish; the inline `write_log` path was still being bug-fixed on 2026-08-22.
- The April reality-gap epic bd-i80el closed the same day it was opened, with three
  children (green gates, getting-started fix, README/AGENTS truth). All three regressed.

---

## 5. Web/WASM, backends, harness, doctor_frankentui, CI root causes

### 5.1 CI root causes (run 33152820289 on ab07291f; identical failing steps on the two prior runs)

22 job instances: 8 green (Benchmarks, Feature Combinations, MSRV, Docs rustdoc+examples,
Perf Rollout Gates, WASM Build Check, Pane Perf Replay Artifacts), 13 failed, 1 cancelled.
No job is `continue-on-error`, so red is the steady state. No green `ci.yml` run on main
exists in the last 40 (all failures since 2026-07-08).

| Job | Root cause | Class |
|---|---|---|
| Check ubuntu nightly | runner disk exhausted during all-features tests (`No space left on device`) | infra, triggered by the 1M-line all-features footprint |
| Check ubuntu stable | `perf_corpus_1000_under_budget` wall-clock assertion (`scorer.rs:3508`, p95 5794 µs > 5000 µs) | code: timing test on shared runner |
| Check macos stable | four wall-clock tests in ftui-runtime (`subscription.rs:1768` 188 ms > 100 ms; `every_respects_interval`) | code: timing tests |
| Check macos nightly | **hang** in `run_invokes_on_shutdown_before_returning_signal_error` and `run_pending_signal_skips_initial_render_and_subscription_start`, killed at the 6 h limit | code: signal-state race (Section 2.2.E) |
| Check windows stable | clippy `-D warnings`: 19 dead-code errors in `ftui-tty` (unix-only items not cfg-gated) | code |
| Coverage | disk exhausted | infra |
| FrankenTerm Conformance/WS gates | python `websockets` never installed by the workflow (`ws_client.py:46`) | workflow config |
| Widget API E2E | `scripts/widget_api_e2e.sh:114` exports `FTUI_HARNESS_SEED=0` then runs `cargo test --workspace --lib`; `determinism.rs:518` reads it, seed 0 != 99 | code: env leak into unit tests |
| Documentation | rustdoc `-D warnings`: unresolved link `ReceiptVerdict` + redundant link targets in `receipt_verifier_panel.rs` | code |
| Golden Trace Gates | `frankenterm_js_parser_hooks_compat` test exit 101 (output only in /tmp) | code |
| Demo Showcase | `demo_showcase_e2e.sh` sets `E2E_SEED=0`; DeterminismLab reads it (`determinism.rs:53`, default 7) so the blessed snapshot `Seed: 7` mismatches | code: env leak into snapshots |
| Fuzz Build Check | `fuzz/Cargo.toml` inherits `[lints] workspace = true` while excluded from the workspace | code: manifest |
| PTY E2E ubuntu / macos | 42/166 failures: `rg` not installed on runners plus real assertion failures (cleanup x4, keybind x3, voi_marker x4, rtl_locale x4, mouse SGR, paste; vsearch, inline_story, bidi on macOS) | code, mixed |
| doctor_frankentui Verification | "Install VHS (pinned)" dies in 0.5 s: `find ... \| head` under `set -euo pipefail` returns 1 on unreadable /tmp dirs (`ci.yml:1147`); 68 of 79 steps skipped | workflow script |
| doctor_frankentui Extended Verification (scheduled) | `sudo install /tmp/vhs` but the tarball extracts to `/tmp/vhs_0.10.0_Linux_x86_64/vhs` (`doctor_frankentui_extended.yml:85`); 30 of 30 runs red since 2026-08-06 | workflow script |
| release.yml (last two runs) | `ftui-simd@0.6.0 already exists on crates.io` (publish loop not idempotent) | workflow |

Other CI facts: the `wasm` job only `cargo check`s core crates for wasm32 and never builds
`ftui-web` or `ftui-showcase-wasm`; the `msrv` job installs floating `nightly` and runs
`cargo check` (not an MSRV check); CI jobs use floating `nightly` despite the dated pin in
`rust-toolchain.toml`; `scripts/e2e_test.sh` and `scripts/pane_e2e.sh` are invoked by no
workflow; `tests/e2e/lib/pty.sh` is a real Python-`pty` driver. The newest push run
(`fc67ab6e`) has been queued for over five hours. Commit `fc67ab6e` (#95) is an issue filed
and fixed by the owner, not an outside PR; the only merged PRs in history are dependabot.

Locally, the isolated re-run of the hanging test could not be completed because the
remote build queue was occupied by the full-suite run; the static root cause in 2.2.E and
the macOS CI log are the evidence.

### 5.2 Web/WASM

| Claim | Status | Evidence |
|---|---|---|
| ftui-web renders in the browser | PARTIAL: a host-driven patch producer with no DOM/canvas code; `lib.rs:8` "intentionally does not bind to wasm-bindgen yet"; implements the ftui-backend traits | 12.3K lines, 9 integration tests |
| Pointer/touch parity, `PaneSemanticInputEvent` translation | WORKING | `pane_pointer_capture.rs` (1,684 lines), `pane_web_e2e.rs`, `pane_cross_host_parity.rs` |
| DPR/zoom handling | NOT_STARTED (one comment in `step_program.rs:352`) | |
| ftui-showcase-wasm | `ShowcaseRunner` exports match `docs/spec/wasm-showcase-runner-contract.md`; `#[wasm_bindgen]` under `cfg(target_arch = "wasm32")`; never built for wasm32 in CI | UNPROVEN |
| "Can it run in a browser? Yes." | Not from this repo alone: `frankentui_showcase_demo.html` imports an out-of-tree `pkg/FrankenTerm.js` bundle and an unbuilt `pkg/ftui_showcase_wasm.js`; `build-wasm.sh` needs `wasm-pack` and `FRANKENTERM_WEB_CRATE_DIR` | PARTIAL |
| `frankenterm-core` dependency | crates.io 0.2.0, resolves; scripts/frankenterm_js_*.sh run in-tree tests (four are in CI) | WORKING |

### 5.3 Backend crates and harness

- `ftui-backend`: the event side of `Program` really goes through `BackendEventSource`;
  the presenter side writes straight to `W: Write`, and `BackendPresenter` is implemented
  only by ftui-web. Half a seam.
- `ftui-tty`: real, Unix-only, opt-in via `native-backend`; fails Windows clippy because
  unix-only helpers are not cfg-gated. `docs/WINDOWS.md` says "Validated (2026-02-03)"
  while every Windows CI job since is red; native Windows backend is deferred.
- `ftui-harness`: README's `ShadowRun`, `RolloutScorecard`, `RolloutEvidenceBundle`
  snippets are exact; the harness binary reads all nine `FTUI_HARNESS_*` variables;
  examples `counter`, `layout`, `minimal` (a `wrap_text` scratch), `modal`, `streaming`
  exist. There is no ratatui shadow comparison; `shadow_run` compares one model across two
  runtimes.

### 5.4 doctor_frankentui (192K lines, 128 source files, the largest crate)

- Self-description: "operator-facing workflow crate for capture, certification, replay,
  suite execution, and migration planning". The planning doc proposed 6 subcommands; there
  are 31, all routed to real handlers (no stubs).
- About 47% of the crate is tests (2,418 `#[test]` in src, 268 in tests/). Only 7 of 128
  source files import any `ftui_*` crate.
- The verification core (capture, suite, report, doctor, import; roughly 12K lines) is
  coherent. The remaining ~170K lines are three unrelated products behind one binary: a
  TSX/React-to-FrankenTUI migration compiler (`tsx_parser`, `translation_planner`,
  `code_emission`, `mapping_atlas`), an "alien-graveyard" research-governance and evidence
  framework (`graveyard_*`, `alien_kernel_tests`, `portfolio_scheduler`,
  `reverse_round_governance`, `galaxy_brain_cards`, `guarantee_layer`, `paper_verification`,
  `cegis_synthesis`, `concolic_differential`, `abstract_interpretation`), and nightly/stress/
  rollout gate machinery. Live MCP seeding was never smoke-tested per its own parity doc.
- Neither of its CI workflows has ever executed a doctor gate (both die at VHS install).

---

## 6. Gap categories (for bead typing)

| Category | Items |
|---|---|
| Vision gap (no bead) | everything in 2.5 |
| Implementation gap | keybinding system; editor coalescing/clipboard/paragraph; widget feature claims; i18n formatting/bidi; write_raw; FS-watch subscription; SIGTSTP; queue depth wiring |
| Wiring gap (code exists, not on path) | width cache; a11y tree; height predictor + Fenwick; hint ranker; conformal predictor and stages; BOCPD default; SAT query; caps ledger; e-process/alpha-investing/flake monitors; SLO safe mode; e-graph; IVM; lenses; SOS barrier; timeline aggregator/CMS (uncompiled) |
| Proof gap | perf budgets (present sizes, input latency, bytes, wrap, allocs); README bench numbers; inline-never-clears invariant; adversarial injection PTY tests; sync-bracket coverage per emulator |
| Integration gap | facade default backend; README/getting-started examples; harness minimal example; showcase env var docs |
| Design gap | process-global signal state (test race); duplicated controllers (two e-process, two degradation ladders, two evidence ledgers, two CUSUM alloc monitors, two terminal-session stacks); identity-only capability policy |
| Doc gap | every row of 2.2.C; AGENTS.md architecture/backends/tests dir; risk register; execution tracker; ADR statuses; changelog of scope cuts |

---

## 7. Bridge plan (Phase 2)

**Reality check date:** 2026-09-01
**Gap count:** 7 critical, 24 major, 11 minor (42 resolution blocks, several of them clusters)
**Existing bead coverage:** 2 open beads touch 2 of the 42 blocks (bd-d4dtr covers G32 in full; bd-1za0z covers the telemetry half of G20 and the classification half of G12). Every other block is NO_BEAD.
**Estimated work:** 3 XL, 12 L, 18 M, 9 S resolution blocks. With the parallelism in the dependency graph (Section 7.5), the critical tier is roughly two focused swarm-weeks; the major tier is where most of the calendar goes.
**Plan-space passes done on this section:** completeness (every non-WORKING row of Section 3 and every letter of Section 2.2 maps to a block; V29 and V48 were the two misses found and are now in G25 and G24), optimality (G28 feeds G05; G13 merges four duplicate pairs in one block; widgets are exercised rather than quarantined), and test coverage (every block names a unit test, a bench where speed is claimed, and an E2E scenario; G42 is the final integration bead).

### 7.0 Conventions and decision policy

- **Status arrow.** Every block is written as `[current status] -> WORKING` where WORKING means: reachable from the production path (`Program`, `Frame`, `TerminalWriter`, a widget's `render`, or the showcase), covered by a named test, and where relevant proven by an E2E script that logs what it observed.
- **Code-first unless the claim is not worth the code.** For each README mismatch the block states one of: **CODE** (change the code to match the promise) or **DOC** (retract or correct the promise). The rule: CODE when the promised behavior is user-visible value and the change is at most M; DOC when the promise was decorative (bit layouts, illustrative numbers, nicer names for the same thing).
- **Quarantine before delete.** Dead modules move behind an `experimental` feature so the README can be truthful immediately; deletion needs explicit owner permission (AGENTS.md rule 1) and is listed as a separate decision in each block.
- **Every block carries three kinds of proof.** A unit or property test, a benchmark where speed is the claim, and an E2E scenario under a real PTY with structured logging (`tests/e2e/lib/pty.sh` plus JSONL via `tests/e2e/lib/validate_jsonl.py`). The Python identity driver used for Section 2.2.D becomes `scripts/pty_identity_matrix.py` and is reused by several blocks.
- **Would open beads close it?** Stated per block. Only G32 (bd-d4dtr) is fully covered.
- **Vision goals served** refer to Section 3 row numbers (V1..V71) and Section 2.2 letters (A..F).
- **Complexity:** S (under a day for one agent), M (1-3 days), L (a week), XL (multi-week or needs an owner decision first).

### 7.1 Critical gaps (block the core value proposition)

#### G01: Library consumers cannot run a program — PARTIAL -> WORKING

**Current state:** `ftui` facade `default = ["runtime", "extras"]` (`crates/ftui/Cargo.toml`); `crossterm` feature is opt-in; nothing enables `ftui-runtime/native-backend`. `AppBuilder::run()` under `#[cfg(not(feature = "crossterm-compat"))]` returns `Err(Unsupported)` (`crates/ftui-runtime/src/program.rs:7124`); `run_native()` exists only with `native-backend` on unix (`:7107`). `Program::new`/`with_config` are `crossterm-compat`-gated (`:4803-4814`); `with_native_backend` is `native-backend`-gated (`:5127-5160`). The showcase works because its own `default` enables both backends (`crates/ftui-demo-showcase/Cargo.toml`).
**Target state:** `ftui = "0.6"` with default features opens a terminal on Linux, macOS and Windows. `App::new(m).screen_mode(..).run()` selects the native backend on unix and crossterm elsewhere, and only fails with an `Unsupported` error naming the feature to enable when neither backend was compiled. Explicit `run_native()` / `run_crossterm()` remain for callers who care.
**Success criteria:**
- [ ] `crates/ftui/tests/default_backend.rs`: compiles `App::new(..)` and asserts `cfg!(any(feature = "native-backend", feature = "crossterm"))` under defaults, and that `AppBuilder::run` is not the stub (a `const BACKEND: &str` exposed by the runtime reports `"native"`/`"crossterm"`/`"none"`).
- [ ] `scripts/consumer_smoke_e2e.sh`: creates a temporary crate under `/data/projects/tmp-consumer-<pid>` (rch refuses paths outside `/data/projects`) depending on the facade by path with default features, copies the README Minimal API Example verbatim, builds it, runs it under `tests/e2e/lib/pty.sh` for 2 s, sends `q`, and logs JSONL with counts of `1049h/l`, `2026h/l`, `?25l/h`, DECSTBM, plus exit code 0 and the text `Ticks:` in the canonicalized screen. Runs in CI (G04).
- [ ] The same script with `--no-default-features --features runtime` asserts the error message names `native-backend`/`crossterm`.
**Implementation plan:**
1. `crates/ftui-runtime/src/program.rs`: replace the two `run` variants with one `pub fn run(self) -> io::Result<()>` that dispatches `#[cfg(all(feature = "native-backend", unix))]` to `Program::with_native_backend`, else `#[cfg(feature = "crossterm-compat")]` to `Program::with_config`, else returns `io::ErrorKind::Unsupported` with text "no terminal backend compiled: enable `native-backend` (unix) or `crossterm-compat`". Add `run_crossterm()` gated on `crossterm-compat`; keep `run_native()`.
2. Same file: add `Program::open(model, config)` with the same dispatch so non-builder users get one constructor; keep `new`/`with_config`/`with_native_backend`.
3. `crates/ftui/Cargo.toml`: `default = ["runtime", "extras", "backend"]`, `backend = ["native-backend", "crossterm"]`, `native-backend = ["runtime", "ftui-runtime/native-backend"]`. Because `ftui-tty` is unix-only inside, G04.3 must first make it compile (empty) on Windows.
4. `crates/ftui/src/lib.rs`: re-export `Program::open`; prelude gains `Widget` and `StatefulWidget` so README examples that call `.render(area, frame)` work with `use ftui::prelude::*`.
5. Add `crates/ftui/examples/minimal_inline.rs` containing the README example verbatim (it is the doc-tested source of truth for G02).
6. Write `scripts/consumer_smoke_e2e.sh` and add it to `ci.yml` job `e2e-widget-api` or a new `consumer-smoke` job.
7. README "Installation", "Quick Start", "Minimal API Example", and `docs/getting-started.md`: state the default backends and the `--no-default-features` slim path.
**Dependencies:** G04.3 (ftui-tty must compile on Windows) for the Windows leg; G02 for the doc-test side.
**Complexity:** M
**Vision goals served:** V5, V32, A.1-A.3; plan-doc 0.8.1 canonical entrypoint.
**Would open beads close it?** No.

#### G02: README and getting-started examples are unverified and do not compile — NOT_STARTED -> WORKING

**Current state:** README "Minimal API Example" (README.md:139-190) lacks `use ftui_widgets::Widget`; `Paragraph` has no inherent `render` (`crates/ftui-widgets/src/paragraph.rs:291`). About twenty `rust` fenced blocks in README and `docs/getting-started.md` are never compiled. Several are fragments that cannot compile in isolation (evidence sink, rollout scorecard, effect queue, focus, modal, lens, persistence, macro, simulator).
**Target state:** Every `rust` block in README.md, `docs/getting-started.md` and `docs/tutorials/agent-harness.md` is a rustdoc doc-test. Complete examples are `no_run` (they open a terminal); fragments are rewritten to be complete or marked `rust,ignore` with a visible "(fragment)" line.
**Success criteria:**
- [ ] `cargo test -p ftui --doc` compiles the README and both docs; CI `docs` job runs it.
- [ ] A deliberately broken snippet in a PR fails that job (verified once during rollout, then documented in `docs/testing/coverage-playbook.md`).
- [ ] `crates/ftui/examples/minimal_inline.rs` is byte-identical to the README block (checked by `scripts/check_readme_claims.py`, G06).
**Implementation plan:**
1. `crates/ftui/src/lib.rs`: add `#[cfg(doctest)] #[doc = include_str!("../../README.md")] pub struct ReadmeDoctests;` and the same for the two docs files.
2. Audit every `rust` fence: minimal example gets the `Widget` import and `rust,no_run`; evidence-sink and effect-queue examples become complete `no_run` programs using `ProgramConfig::default()`; ShadowRun/RolloutScorecard blocks (already exact per Section 5.3) get a `# fn main()` wrapper or `no_run`; blocks describing APIs that G06 decides to DOC-fix are rewritten to the real API; blocks for quarantined modules (lens, SLO, IVM) move to the "Experimental" section as `rust,ignore`.
3. `docs/getting-started.md`: same treatment; replace the crates.io sentence (G06).
4. `ci.yml` `docs` job: add `cargo test -p ftui --doc` after `cargo doc`.
**Dependencies:** G01 (the example must run under defaults), G06 (which mismatches are CODE vs DOC).
**Complexity:** M
**Vision goals served:** A.1, A.4-A.6, C (all rows), V41-V45.
**Would open beads close it?** No.

#### G03: The runtime test binary can hang forever — WRONG_APPROACH -> WORKING

**Current state:** `ftui_core::shutdown_signal` keeps one process-global `AtomicI32` (`crates/ftui-core/src/lib.rs:79-140`). `record_pending_termination_signal` is a CAS from 0; `clear_pending_termination_signal` is an unconditional store. `Program::complete_lifecycle` clears it (`program.rs:5490`) and the test helper `headless_program_with_resolved_config` clears it at construction (`program.rs:11274`). Only two tests take `with_test_signal_serialization`. Result: any parallel headless test wipes a pending signal between `record` and the first `observed_termination_signal()` check and `run()` blocks in the headless event loop. Observed locally (Section 1) and in CI macOS nightly (Section 5.1). No per-test timeout exists.
**Target state:** Signal state is owned per `Program` for tests and per process only for the real OS handler; no test can clear another test's signal; the serialization helper is unnecessary; CI kills any test that runs longer than 120 s and reports it as a failure with the test name.
**Success criteria:**
- [ ] `crates/ftui-runtime/src/program.rs` test `two_concurrent_headless_programs_with_independent_pending_signals_both_terminate` (spawns two headless programs on threads, injects SIGTERM into one and SIGINT into the other, both return `SignalTerminationError` with the right signal).
- [ ] `for i in $(seq 20); do cargo nextest run -p ftui-runtime --test-threads 16; done` green (documented in the bead close reason with the run log).
- [ ] `.config/nextest.toml` with `slow-timeout = { period = "60s", terminate-after = 2 }`; CI uses `cargo nextest run --workspace --no-fail-fast`; a scratch test with `loop {}` fails CI in under 3 minutes (verified once).
**Implementation plan:**
1. `program.rs`: add `pending_signal: Arc<AtomicI32>` to `Program` (default: a fresh atomic for headless/simulator constructors; the process-global slot for interactive constructors that install the signal thread). `observed_termination_signal()` reads `self.pending_signal`. `complete_lifecycle` clears only its own slot with a CAS from the observed value.
2. Add `pub fn inject_termination_signal(&self, signal: i32)` (documented as test/harness API) and use it in `run_invokes_on_shutdown_before_returning_signal_error` and `run_pending_signal_skips_initial_render_and_subscription_start`; delete `clear_termination_signal()` from `headless_program_with_resolved_config`.
3. `ftui-core/src/lib.rs`: keep the global for the OS handler path; make `with_test_signal_serialization` a no-op wrapper marked deprecated, then remove it once no crate uses it (harness, doctor).
4. Add `.config/nextest.toml`; `ci.yml` check matrix switches to nextest (G04.12); AGENTS.md "Compiler Checks" gains the nextest command.
**Dependencies:** none. Unblocks G04.
**Complexity:** M
**Vision goals served:** V70, E; plan-doc Gate 4 (cleanup) credibility.
**Would open beads close it?** No.

#### G04: `main` CI has not been green in 40 runs — REGRESSED -> WORKING (cluster of 15)

Each sub-block is one bead. Order inside the cluster: 04.1-04.5 and 04.10 first (they are pure fixes), then 04.6-04.9, then 04.11-04.15.

- **G04.1 Seed env leaks into unit and snapshot tests** (Widget API E2E, Demo Showcase). Current: `scripts/widget_api_e2e.sh:114` exports `FTUI_HARNESS_SEED=0` then runs `cargo test --workspace --lib`; `crates/ftui-harness/src/determinism.rs:518` reads it. `scripts/demo_showcase_e2e.sh` exports `E2E_SEED=0`; `crates/ftui-demo-showcase/src/determinism.rs:53` reads `FTUI_DEMO_SEED|FTUI_SEED|E2E_SEED` (default 7) so the blessed snapshot `determinism_lab_initial_80x24` shows `Seed: 7`. Target: scripts scope seed variables to the PTY invocations only (`env FTUI_HARNESS_SEED=0 cargo run ...`), never to `cargo test`; the showcase determinism screen ignores `E2E_SEED` under `cfg(test)`. Proof: both scripts green in CI; a unit test asserts the seed default is 7 when env is set under test. S.
- **G04.2 Wall-clock assertions on shared runners** (Check ubuntu/macos stable). Current: `crates/ftui-widgets/src/command_palette/scorer.rs:3508` asserts p95 under 5000 µs for a 1000-item corpus; `crates/ftui-runtime/src/subscription.rs:1768` asserts reconcile under 100 ms; `every_respects_interval` expects 2 ticks in a fixed sleep. Target: perf assertions move to the perf gate (G25) as criterion benches with baseline entries; timing tests use a virtual clock (`LabClock` exists in ftui-core `cx`) or generous CI multipliers via `FTUI_TEST_TIME_SCALE`. Proof: 20 consecutive green runs on `macos-latest`. M.
- **G04.3 Windows clippy dead code in ftui-tty** (Check windows stable). Current: 19 `dead_code` errors, unix-only items not cfg-gated (`crates/ftui-tty/src/lib.rs:217, 267, 597`). Target: the crate compiles clean on Windows as an empty shell (`#![cfg(unix)]` on the implementation module plus a documented stub `TtyBackend::open` returning `Unsupported` on non-unix), and `docs/WINDOWS.md` describes what is validated. Proof: Windows check job green; `docs/WINDOWS.md` row dated with the run id. S. Also unblocks G01 step 3.
- **G04.4 rustdoc `-D warnings`** (Documentation). Current: unresolved intra-doc link `ReceiptVerdict` and two redundant link targets in `crates/ftui-widgets/src/receipt_verifier_panel.rs`. Target: `cargo doc --workspace --no-deps` clean. S.
- **G04.5 Fuzz manifest** (Fuzz Build Check). Current: `fuzz/Cargo.toml:11` `[lints] workspace = true` while root `exclude = ["fuzz"]`. Target: `fuzz/Cargo.toml` gets its own `[workspace]` table and an inline `[lints.clippy]` mirror; all 12 targets build; a nightly job runs each target for 60 s with corpus artifacts. Proof: job green; corpus artifact uploaded. S.
- **G04.6 Runner tooling** (PTY E2E, FrankenTerm WS). Current: `rg` missing on runners (`tests/e2e/scripts/test_inline.sh:57,118,135`); python `websockets` never installed (`tests/e2e/lib/ws_client.py:46`). Target: workflow steps install `ripgrep` and `pip install websockets`; scripts fail fast with a clear message listing missing tools (`tests/e2e/lib/common.sh` gains `require_tools`). S.
- **G04.7 VHS install steps** (doctor_frankentui Verification, Extended). Current: `ci.yml:1147` `vhs_bin="$(find /tmp ... | head -n 1)"` under `set -euo pipefail` aborts when `find` returns 1; `doctor_frankentui_extended.yml:85` installs `/tmp/vhs` but the tarball extracts to `/tmp/vhs_0.10.0_Linux_x86_64/vhs`. Target: one shared composite action `.github/actions/install-vhs` that downloads the pinned release, verifies its sha256, and installs from the real path; both workflows use it; the 68 skipped gate steps run. Proof: both workflows execute `doctor` gates and upload `artifact_map.txt`. S.
- **G04.8 Golden Trace gate** (`frankenterm_js_parser_hooks_compat` exit 101, output hidden in /tmp). Target: the harness cell prints the failing test's stdout to the job log and uploads `/tmp/frankenterm_release_gates` as an artifact on failure; the test itself is fixed (root cause to be captured in the bead once visible). M.
- **G04.9 PTY E2E real failures** (42/166 on ubuntu). Current: after tooling, remaining failures cluster as `cleanup_*` (4), `keybind_*` (3), `voi_marker_missing` (4), `rtl_locale_not_selected` (4), mouse SGR, paste; macOS adds `vsearch_*`, `inline_story_*`, `dashboard_typewriter`, `bidi`. Target: each cluster gets a root-cause bead; likely links: `keybind_*` to G14, `voi_marker` to G10/G20, `rtl_locale` to G29, `cleanup_*` to G03/G13, `vsearch` to G10. Proof: `tests/e2e/scripts/run_all.sh` 166/166 on both OSes with JSONL logs archived. L (as a cluster).
- **G04.10 Pin CI to the toolchain file.** Current: jobs pass `toolchain: nightly` (floating) while `rust-toolchain.toml` pins `nightly-2026-08-25` with a documented ICE rationale. Target: every job uses `dtolnay/rust-toolchain` pinned to a reviewed commit with `toolchain: ${{ steps.pin.outputs.channel }}` read from the file, or simply omits the input so the file wins. S.
- **G04.11 Release idempotency.** Current: `release.yml` publish loop fails on `ftui-simd@0.6.0 already exists`. Target: the loop queries `cargo info`/crates.io API per crate and skips already-published versions, logging `skip` vs `published`; dry-run mode in PRs. S.
- **G04.12 Job topology.** Current: one all-features test job exhausts runner disk; a hang holds the whole matrix for 6 h. Target: split `check` into `check` (clippy+fmt+check), `test-unit` (nextest, G03), `test-all-features` (with `cargo clean` of intermediates and `CARGO_INCREMENTAL=0`), each with a 45-minute timeout; `continue-on-error` is not used, but advisory jobs (coverage, benchmarks) move to a separate workflow so red there does not mask code failures. M.
- **G04.13 wasm32 builds.** Current: `wasm` job only checks core crates. Target: it builds `ftui-web` and `ftui-showcase-wasm` for `wasm32-unknown-unknown` (and `wasm-pack build` of the showcase when G23 lands). S.
- **G04.14 Scripts that are not gates.** Current: `scripts/e2e_test.sh` and `scripts/pane_e2e.sh` are invoked by no workflow; README lists them as E2E scripts. Target: both run in the `e2e-pty` job (smoke mode) with artifacts, or README stops implying they gate. S.
- **G04.15 `msrv` job.** Current: installs floating nightly and runs `cargo check`. Target: rename to `toolchain-pin-check` and make it assert the pinned nightly builds, or delete the job and the README badge claim. S.

**Success criteria for the cluster:** three consecutive green `ci.yml` runs on `main`; `doctor_frankentui Extended Verification` green three nights running (or demoted per G22); the "Landing the Plane" section of AGENTS.md links the green run id.
**Dependencies:** G03 before G04.12; G14/G10/G29 for parts of G04.9.
**Complexity:** L (cluster)
**Vision goals served:** V70, V68, E.
**Would open beads close it?** No.

#### G05: The flicker-free guarantee is off on most terminals — PARTIAL -> WORKING

**Current state:** `use_sync_output()` returns `sync_output && !in_any_mux` (`crates/ftui-core/src/terminal_capabilities.rs:1233`); `sync_output` is true only for the `modern()` and `kitty()` profiles; `xterm_256color()` has `sync_output: false`. Identity mapping recognizes `kitty`/`xterm-kitty`, `TERM_PROGRAM` values for ghostty/Alacritty, and treats any WezTerm identity as mux evidence (`:1040-1062`). `caps_probe.rs` can query DA1, DA2, truecolor and background but has **no DECRPM 2026 probe** (`probe_capabilities`, `:146-200`), and `Program::with_native_backend` only probes when color depth is Ansi256 (`program.rs:5175`). Measured result: Section 2.2.D table.
**Target state:** Sync output is enabled whenever the terminal says it supports DEC 2026 (probe), or when identity is known-good; WezTerm is treated as a modern terminal unless mux-domain evidence exists; the inline scroll-region strategy verifies DECSTBM at runtime and falls back to overlay when it misbehaves (this makes the README's "Hybrid with fallback" claim true); every decision is logged with its reason; a compat matrix is asserted in CI per identity.
**Success criteria:**
- [ ] Unit tests in `caps_probe.rs`: DECRPM reply parsing for `?2026;1$y`, `;2$y`, `;0$y`, `;3$y`, `;4$y`, timeout, garbage.
- [ ] `scripts/pty_identity_matrix.py` (the driver from this audit) asserts, for each identity row of Section 2.2.D plus `TERM=alacritty`, `LC_TERMINAL=iTerm2`, `TERM_PROGRAM=vscode`, `TERM_PROGRAM=Apple_Terminal`, `TERM_PROGRAM=WezTerm` with and without `WEZTERM_UNIX_SOCKET`, the expected sync-pair count (>0 or 0), DECSTBM count in inline mode, and clean teardown; it emits JSONL and runs in `emulator_compat_matrix.yml`.
- [ ] With a PTY that answers `?2026;2$y` (the driver can reply), `TERM=xterm-256color` produces sync pairs; with no reply it does not.
- [ ] `docs/compat-matrix.md` generated from the JSONL and linked from README "Synchronized Output", which states the preconditions.
**Implementation plan:**
1. `crates/ftui-core/src/caps_probe.rs`: add `SYNC_OUTPUT_QUERY = "\x1b[?2026$p"`, `probe_sync_output(timeout) -> Option<bool>`, `ProbeConfig.probe_sync_output: bool` (default true), `ProbeResult.sync_output: Option<bool>`; the same for DECSTBM cannot be queried, so add `probe_cursor_position` (CPR) for step 4.
2. `terminal_capabilities.rs`: `refine_from_probe` sets `sync_output = true` on `Some(true)` (upgrade-only; never downgrade a known-good profile). Add identities: `TERM=alacritty` -> modern; `LC_TERMINAL=iTerm2` or `TERM_PROGRAM=iTerm.app` -> modern-with-probe (sync false until the probe confirms); `TERM_PROGRAM=vscode` -> xterm-256color-with-probe; `TERM_PROGRAM=Apple_Terminal` -> scroll region yes, sync false, no probe; WezTerm -> modern; `in_wezterm_mux` only when `WEZTERM_UNIX_SOCKET` is set **and** `TERM_PROGRAM` is absent (ssh into a mux) or `WEZTERM_MUX_DOMAIN`-style evidence is present. Add `TerminalProfile::{Alacritty, ITerm2, VsCode, AppleTerminal, WezTerm}` to `from_str`/`as_str`.
3. `program.rs:5170-5185`: probe whenever stdin is a terminal, not in a mux, and `FTUI_CAPS_PROBE != "0"`; keep the truecolor probe restricted to Ansi256; total probe budget 300 ms.
4. `crates/ftui-runtime/src/terminal_writer.rs` inline path: on first present with `InlineStrategy::ScrollRegion`/`Hybrid`, run a one-time DECSTBM self-test (set region, emit a controlled `\n` at the region bottom, CPR, check the cursor stayed inside the region), else switch to `OverlayRedraw` and log `inline_strategy_fallback`. This is the runtime fallback `inline_mode.rs:93-107` currently lacks, and it makes Hybrid distinct from ScrollRegion.
5. `capability_override.rs`: add `FTUI_SYNC_OUTPUT=0|1`, `FTUI_SCROLL_REGION=0|1`; every capability decision emits a `capability_decision` evidence line (reuse the log-BF ledger from G28) with `source: env|probe|override|self_test`.
6. Add `scripts/pty_identity_matrix.py` and wire it into `emulator_compat_matrix.yml`; generate `docs/compat-matrix.md`.
7. README: rewrite "Synchronized Output" and "Inline Mode" sections to state the mechanism and its preconditions; AGENTS.md architecture note.
**Dependencies:** G28 (ledger) is helpful but not required; G04.13 not required.
**Complexity:** L
**Vision goals served:** V1, V31, V49, D; README "Guarantee" and "Theorem 1".
**Would open beads close it?** No.

#### G06: README and AGENTS.md describe code that does not exist — WRONG_API -> WORKING (claims ledger)

**Current state:** Section 2.2.C lists 25+ mismatches; counts (screens, widgets, borders), layouts (`CellAttrs`, `GraphemeId`), API names and shapes, defaults, evidence event names, benchmark numbers, and the architecture diagram are wrong in README.md and partly in AGENTS.md. Prior truth passes (bd-1zmo3, 2026-04-09) regressed within weeks because nothing checks them.
**Target state:** A checked-in `docs/claims-ledger.md` maps every tracked claim to its proof; a CI script fails when README contains a tracked number or backticked identifier without a ledger row, or when a ledger row's proof (test name, file path, or command) no longer exists. README and AGENTS.md are rewritten once against the ledger.
**Decision table (CODE vs DOC) for Section 2.2.C rows:**

| Row | Decision | Lands in |
|---|---|---|
| `Frame::render_widget/render_stateful_widget/area` | CODE (convenience methods) | G17.9 |
| `Layout::horizontal([..]).split(..)` | CODE (`Layout` alias + constructor taking constraints) | G17.9 |
| Focus `register(str)/set_next` | DOC (document `FocusId`, `insert`, `connect`) | this block |
| Modal `push(ConfirmDialog::new)` | DOC (`Dialog::confirm`) | this block |
| `frame.link_registry()` / `cell.link_id =` | DOC (`register_link`, `with_link`) | this block |
| Cell and GraphemeId layouts | DOC (draw the real layout) | this block |
| `TimeTravel` API | DOC + quarantine | G07 |
| `Stylesheet::register` | DOC (`StyleSheet::define`) + CODE consumer | G17.8 |
| `TableTheme::modern().with_*` | CODE | G17.7 |
| 9 border styles | DOC (5) unless G17.6 adds more | G17.6 |
| `Cmd::perform` | DOC (`Cmd::task`) | this block |
| `Cmd::SetClipboard/GetClipboard` | CODE | G15 |
| `tick_every`, `file_watcher` | CODE | G16 |
| `frame.checksum()`, `MacroPlayer::next`, `sim.send_event` | DOC | this block |
| `PersistenceConfig`/`FileBackend` names | DOC | this block |
| `field_lens!` | DOC + quarantine | G07 |
| `slo.yaml` schema | DOC + quarantine | G07 |
| Evidence event names | DOC for existing names; CODE for `voi_sample` | G20 |
| Degradation level names | DOC | this block |
| Editor coalescing, paragraph moves | CODE | G15 |
| Input history, Textarea syntax hook, indeterminate Progress, JsonView folding, Sparkline markers | CODE | G17 |
| Widget names (`CachedWidget`, no `DragHandle`, `InspectorOverlay`, `NotificationStack`, `ValidationErrorDisplay`) | DOC | this block |
| 46 screens / 11 categories / `3d_data` / `quake` | DOC (45, 6, real slugs) | this block |
| VFX attribution | DOC | this block |
| Command palette factor formulas | DOC (state the real formulas) | this block |
| i18n claims | CODE partial + DOC | G29 |
| Benchmark numbers | regenerate | G25 |
| `TerminalSession (crossterm)` diagram | DOC | this block |
| Inline "Hybrid with fallback" | CODE | G05.4 |
| 80+ widgets | DOC (57 production types, listed) | this block |
| 850K+ lines | DOC (1.05M) | this block |
| `ftui = "0.5"`; getting-started crates.io sentence | DOC | this block |
| `FTUI_HARNESS_VIEW ... ftui-demo-showcase` | DOC | G35 |
| VOI defaults, resize delays, gesture defaults | DOC | this block |
| SOS provenance | CODE (header) + DOC | G21 |

**Success criteria:**
- [ ] `scripts/check_readme_claims.py` runs in the `docs` job; it extracts every backticked identifier and every number with a unit or count noun from README.md and AGENTS.md, requires a ledger row, and verifies each row's proof exists (`cargo test -- --list` output for test names; `test -e` for paths; `rg` for identifiers in `crates/*/src`).
- [ ] Ledger has 100% coverage of Section 2.2.C rows with each row marked CODE (linking the closing bead) or DOC (linking the README diff).
- [ ] README doc-tests (G02) green after the rewrite.
**Implementation plan:**
1. Write `docs/claims-ledger.md` (table: claim, location, kind, proof, status) seeded from Sections 2.2.C and 3.
2. Write `scripts/check_readme_claims.py` with an allowlist file for prose numbers that are not claims (dates, version numbers).
3. Rewrite README sections in this order: Installation and Quick Start (G01), Minimal API Example (G02), Workspace Overview (add ftui-extras' real contents: Mermaid, terminal emulator, Doom/Quake, text effects, Sinkhorn morph), Demo Showcase Gallery (45 screens, 6 categories), Widget System (57 types, real names, real features), Table Theming (real presets and builders), Alien Artifact sections (mark each as "wired by default", "opt-in", or "experimental" per G07), Performance Engineering (real layouts), Runtime Migration (G24 wording), Web/WASM (G23 wording), Synchronized Output (G05 wording), Benchmarks (G25 artifact), FAQ counts.
4. AGENTS.md: Key Dependencies table (crossterm optional and legacy, `ftui-tty` native, `nix`/`rustix`), architecture diagram, Workspace Structure note on `tests/`, `doctor_frankentui` verification block updated to commands that pass (G22), add nextest and the claims check to Compiler Checks.
5. `docs/getting-started.md`: crates.io sentence, features, example.
6. Add an "Experimental modules" README section listing G07's quarantined modules with one line each and the feature flag.
**Dependencies:** G01, G02, G07 (to know what is experimental), G25 (numbers). Can start immediately for pure DOC rows.
**Complexity:** L
**Vision goals served:** every C row, V6, V39-V45, V51, V65, V69.
**Would open beads close it?** No.

#### G07: Dead modules masquerade as features — DEAD -> WORKING (wired) or EXPERIMENTAL (quarantined)

**Current state:** About 30 of 63 `ftui-runtime` modules, three width caches, the a11y tree, `height_predictor`, `fenwick` mode, `egraph`, `S3FifoLayoutCache`, `gesture`, `hover_stabilizer`, `keybinding`, `roaring_bitmap`, `tier_budget`, bidi/shaping/normalization, `ConformalRanker`, `DecisionCard`, `DriftVisualization`, `CachedWidget`, `ErrorBoundary<W>`, `TimeTravel` have no production consumer (Section 2.2.B). `timeline_aggregator.rs` and `countmin_sketch.rs` are not declared in `lib.rs`.
**Target state:** Every declared module is either reachable from a production path (with a test proving it) or compiled only under an `experimental` cargo feature and listed in the README "Experimental modules" section. A CI gate fails on new orphans.
**Wire list (each is its own block):** width cache G08, a11y G09, VirtualizedList G10, conformal G11, BOCPD G12, controllers G13, keybinding G14, gesture and hover G18, hint ranker G19, evidence G20, SAT and caps ledger G28.
**Quarantine list (this block, internal modules only):** `rough_path`, `flat_combine`, `lens`, `ivm`, `cost_model`, `sos_barrier` (+ `sos_barrier_coeffs`, after G21), `alpha_investing`, `flake_detector`, `slo`, `policy_config`, `policy_registry`, `evidence_bridges`, `validation_pipeline`, `degradation_cascade` (until G13 merges it), `conformal_frame_guard`, `conformal_alert`, `conformal_stages`, `eprocess_throttle` (until G13), `allocation_budget` (until G13), `resize_sla`, `reversible`, `schedule_trace`, `wasm_runner`, `diff_evidence` (until G13), `egraph`, `S3FifoLayoutCache`, `roaring_bitmap`, `tier_budget`, `ConformalRanker`, `timeline_aggregator` + `countmin_sketch` (declared under the feature; `action_timeline` demo may adopt the aggregator).
**Public-API rule (not quarantined):** widgets and harness types are library surface; a widget does not need an in-tree consumer to be legitimate, it needs to be exercised. So `DecisionCard`, `DriftVisualization`, `CachedWidget` and `ErrorBoundary<W>` get a `widget_gallery` entry plus a snapshot (S each), and `TimeTravel`/`TimeTravelInspector` back the `snapshot_player` screen's scrubber (currently only a label) with README API names corrected (G06). The reachability gate treats `ftui-widgets` and `ftui-harness` public types as reachable when a showcase screen or a harness binary/example uses them.
**Success criteria:**
- [ ] `scripts/check_module_reachability.py`: for each `pub mod` in each crate's `lib.rs` not under `#[cfg(feature = "experimental")]`, require a reference (`X::`, `use crate::X`, `use ftui_<crate>::X`) from a non-test file outside the module's own file/dir; the allowlist `docs/module-reachability-allowlist.txt` starts at today's set and may only shrink; runs in the `check` job.
- [ ] `cargo check --workspace --all-targets` with and without `--features experimental` both green; the `features` CI job includes the experimental combination.
- [ ] README "Experimental modules" section exists and each listed module's tests are gated `#![cfg(feature = "experimental")]`.
**Implementation plan:**
1. Add `experimental = []` to `ftui-runtime`, `ftui-widgets`, `ftui-layout`, `ftui-render`, `ftui-text`, `ftui-core`, `ftui-harness`; gate the `pub mod` lines and their `tests/*.rs` and `benches/*.rs` files.
2. Declare `timeline_aggregator` and `countmin_sketch` under the feature; fix whatever no longer compiles (they have been orphaned since 2026-02/03).
3. Write the reachability script and allowlist; wire into CI.
4. Owner decision list for deletion (needs explicit permission): `roaring_bitmap`, `flat_combine`, `rough_path`, `resize_sla`, `reversible`, `schedule_trace`, `wasm_runner` (harness has its own asciicast; ftui-web has its own `StepResult`).
**Dependencies:** none for quarantine; G13 for the merged pairs.
**Complexity:** M (quarantine + gate); deletions S each after permission.
**Vision goals served:** V12-V25, V45, V46, V55, V58-V60, B.
**Would open beads close it?** No.

### 7.2 Major gaps (significantly degrade the vision)

#### G08: Width cache is not on the production path — DEAD -> WORKING

**Current state:** `crates/ftui-text/src/width_cache.rs` has `WidthCache` (LRU, `:97`), `TinyLfuWidthCache` (`:1034`, CMS + doorkeeper), `S3FifoWidthCache` (`:1233`); none is constructed outside docs, tests and `benches/cache_bench.rs`. Production width goes `ftui-text/src/wrap.rs:451` -> `ftui_core::text_width::grapheme_width` (ASCII fast path, then `unicode_display_width`, uncached). `ftui-render` depends only on `ftui-core`, so a cache in `ftui-text` cannot serve the grapheme pool.
**Target state:** One cache implementation lives in `ftui-core::text_width` (ftui-core already hosts `s3_fifo.rs`) behind a thread-local, keyed by grapheme hash, consulted for non-ASCII graphemes by `grapheme_width`; `ftui-text` wrap and `ftui-render` grapheme pool both benefit; the README names the policy actually used.
**Success criteria:**
- [ ] `crates/ftui-text/benches/cache_bench.rs` extended to a wrap benchmark over a mixed CJK/emoji/ZWJ corpus; the chosen policy shows at least 30% fewer nanoseconds per non-ASCII grapheme than uncached at steady state, recorded in `tests/baseline.json` (`text_width_non_ascii`).
- [ ] Proptest: cached width equals uncached width for arbitrary grapheme clusters (`proptest_width_cache_transparency`).
- [ ] Hit-rate telemetry exposed via `text_width::cache_stats()` and logged once per showcase run in `scripts/demo_showcase_e2e.sh` JSONL.
**Implementation plan:**
1. Run `cache_bench.rs` for LRU vs TinyLFU vs S3-FIFO on the corpus; pick the winner (S3-FIFO is the expected winner per its own module docs; decide by data).
2. Move the winner into `crates/ftui-core/src/text_width/cache.rs` (submodule of the existing inline `text_width` module); `grapheme_width` consults it after the ASCII fast path; cap 4,096 entries; `FTUI_WIDTH_CACHE=0` disables.
3. `ftui-text/src/width_cache.rs`: keep only the thin `cached_width` shim delegating to ftui-core, or quarantine the losers (deletion needs permission).
4. Update README "Width Calculation" (G06 ledger row).
**Dependencies:** none.
**Complexity:** M
**Vision goals served:** V20, V21, B.
**Would open beads close it?** No.

#### G09: Accessibility tree is never built — DEAD -> WORKING

**Current state:** `ftui-a11y` (2,019 lines, no dependencies) provides `A11yNodeInfo`, `A11yTreeBuilder`, `A11yTreeDiff`, live regions; nine widgets implement `Accessible::accessibility_nodes()` (`list.rs:973`, `table.rs:332`, `block.rs:440`, `tabs.rs:518`, `progress.rs:209`, `input.rs:1155`, `spinner.rs:187`, paragraph, scrollbar) but nothing calls it; `Frame` (`crates/ftui-render/src/frame.rs`) has `links`, `hit_grid`, `widget_signals`, `arena` but no a11y hook; `accessibility_panel` renders theme toggles.
**Target state:** When enabled, the runtime builds an accessibility tree every frame from widgets' declarations during `view()`, diffs it against the previous frame, emits live-region announcements as evidence, exposes the tree to the model, and the showcase panel renders the real tree.
**Success criteria:**
- [ ] `ftui-render` unit tests: `frame.push_a11y(node)` collects nodes in render order with parent nesting from `Block` children.
- [ ] Snapshot `dashboard_a11y_tree_80x24.snap` of the tree text dump; `A11yTreeDiff` announcement test on focus move between two `TextInput`s.
- [ ] Evidence line `a11y_announcement` written through the sink; tracing target `ftui.a11y` added to `telemetry_schema.rs`.
- [ ] `scripts/a11y_transitions_e2e.sh` (exists) extended to assert announcements for Tab navigation in the forms screen.
**Implementation plan:**
1. `crates/ftui-render/Cargo.toml`: add `ftui-a11y` (no cycle: it has no deps). `frame.rs`: `pub a11y: Option<&'a mut A11yTreeBuilder>`, `push_a11y(&mut self, node)`, `with_a11y_scope(role, f)` for containers.
2. `ftui-widgets`: in the nine `Widget::render` impls, call `frame.push_a11y` with the existing `accessibility_nodes()` output; `Block` wraps children in a scope.
3. `ftui-runtime/src/program.rs`: `ProgramConfig::with_accessibility(bool)` (default off; showcase on); `Program` owns a builder, resets per frame, stores `last_a11y_tree: Arc<A11yTree>`, diffs, emits `a11y_announcement` evidence and a `Msg`-independent hook `Model::on_accessibility_tree(&Arc<A11yTree>)` with a default no-op (keeps `Model` backward compatible).
4. Showcase: `accessibility_panel.rs` renders the tree from the hook; keep the theme toggles.
**Dependencies:** G07 (experimental gate not needed here), G20 for the evidence name.
**Complexity:** L
**Vision goals served:** V46, B.
**Would open beads close it?** No.

#### G10: VirtualizedList's Bayesian machinery is disconnected — DEAD -> WORKING

**Current state:** `ItemHeight::{Fixed, Variable(HeightCache), VariableFenwick}` (`crates/ftui-widgets/src/virtualized.rs:88-95`); default `Fixed(1)`; `with_variable_heights_fenwick` exists (`:164`) but no caller uses it. `height_predictor.rs` (1,079 lines: `HeightPredictor::{predict, observe, posterior_mean}`) has zero consumers; no VOI remeasurement exists. `virtualized_search.rs:613` and `log_search.rs:43` keep their own vectors and `LogViewer`; only `widget_gallery.rs:1920` uses `VirtualizedList` (fixed height).
**Target state:** Variable-height lists default to the Fenwick index; unmeasured rows use the predictor; remeasurement is scheduled by a VOI rule surfaced through `WidgetSignal`; the two search demos use `VirtualizedList`; the runtime writes `voi_sample` evidence for those decisions.
**Success criteria:**
- [ ] Proptest `scroll_to_index_is_stable_under_late_measurements`: after measuring rows out of order, `scroll_to(i)` lands within the conformal interval, and the "scroll jump" metric (sum of absolute offset corrections) is lower with the predictor than with the mean-height baseline on a synthetic long-tail corpus (bench in `ftui-widgets/benches/virtualized_bench.rs`).
- [ ] `virtualized_search` and `log_search` snapshots re-blessed with `VirtualizedList`; PTY tests `vsearch_*` (G04.9) green.
- [ ] Evidence `voi_sample` lines appear in `scripts/demo_showcase_e2e.sh` JSONL with the fields `alpha, beta, voi, sample_cost, decision`.
**Implementation plan:**
1. `virtualized.rs`: `with_variable_heights(default)` returns `VariableFenwick`; add `predictor: Option<HeightPredictor>` with per-category registration (category = item kind supplied by the caller or a default); `measure(i, h)` calls `observe`; unmeasured rows use `predict().mean`.
2. Add `RemeasurePolicy` (Beta-VOI, same formula as README) in `virtualized.rs`; when it decides to sample, push `WidgetSignal::Remeasure { index, voi, cost }`.
3. `program.rs`: translate that signal into a `voi_sample` evidence line (G20).
4. Rewrite `virtualized_search.rs` and `log_search.rs` on `VirtualizedList` with the search filter applied to the index set.
**Dependencies:** G20 (evidence writer).
**Complexity:** L
**Vision goals served:** V11, B; README "Fenwick-backed virtualization" and "Bayesian height prediction".
**Would open beads close it?** No.

#### G11: Conformal frame-time gating is off by default — OPT-IN -> WORKING

**Current state:** `ProgramConfig.conformal_config: None` (`program.rs:3008`); only `ftui-harness/src/main.rs:1925` and tests set it. When set, predict/degrade at `:6188-6234` and observe at `:6393-6406` are real; `budget_decision` evidence carries bucket, `q_b`, `upper_us`, `risk`, `fallback_level`. `conformal_stages.rs` (per-stage monitors) is unreferenced.
**Target state:** The predictor is on by default with a warm-up (no gating until 30 observations per bucket), disabled for headless/simulator constructors, tunable via `ProgramConfig::with_conformal(None)`; the showcase runs with it; `conformal_stages` stays experimental until stage timings justify it.
**Success criteria:**
- [ ] Unit test `conformal_default_on_with_warmup`: first 30 frames never degrade; a synthetic 3x budget frame series after warm-up triggers `fallback_level >= 1` and recovers.
- [ ] `budget_decision` lines present in the showcase E2E JSONL with `fallback_level` distribution logged.
- [ ] Bench `frame_render` p99 in `tests/baseline.json` unchanged within threshold with the predictor on (it costs one quantile lookup per frame).
**Implementation plan:**
1. `program.rs`: `ProgramConfig::default()` sets `conformal_config: Some(ConformalConfig::default_with_warmup(30))`; `headless_*` and simulator constructors force `None`.
2. Add `with_conformal(Option<ConformalConfig>)` builder; document in README "Degradation Cascade".
3. Quarantine `conformal_stages` (G07) with a follow-up bead: emit per-stage timings in `budget_decision` first, then wire stages if any stage dominates in the collected evidence.
**Dependencies:** G25 (baseline entry), G20.
**Complexity:** S
**Vision goals served:** V13, V14, V37.
**Would open beads close it?** No.

#### G12: BOCPD regime detection is off by default — OPT-IN -> WORKING

**Current state:** `CoalescerConfig::default().enable_bocpd = false` (`crates/ftui-runtime/src/resize_coalescer.rs:202`); default regime detection is a 10/5 events-per-second heuristic (`:197-198`); `bocpd.rs` defaults match the README; the log10 Bayes-factor ledger is real (`:367-430`). Open bead bd-1za0z lists telemetry defects: `forced_by_deadline` inflation, heuristic cooldown-exit running in BOCPD mode, Immediate-mode Burst pinning, `ShowPlaceholder` dead action.
**Target state:** BOCPD is the default regime detector with the heuristic as fallback when the posterior is undefined; the four telemetry defects are fixed; the differential harness proves parity or improvement.
**Success criteria:**
- [ ] `tests/e2e/lib/resize_storm_differential.py` run over the recorded traces in `crates/ftui-harness/src/resize_storm.rs` fixtures: BOCPD-on renders no more frames during drag than heuristic and applies the final size within 40 ms of the last event; report archived as `docs/perf/resize_differential_<date>.md`.
- [ ] Unit tests for each bd-1za0z defect (quiet-gap resize not counted as forced; no contradictory `regime_transition` pairs in BOCPD mode; Immediate mode reports `Steady`; `ShowPlaceholder` either consumed or removed).
- [ ] `decision_evidence` lines carry `detector: bocpd|heuristic`.
**Implementation plan:**
1. Fix the bd-1za0z items in `resize_coalescer.rs` (they are enumerated in the bead with line-level detail).
2. Flip `enable_bocpd` default to true; keep `heuristic_fallback: true`.
3. Run the differential; flip back if it loses, and record why.
4. README "BOCPD" section states defaults and delays (16/40 ms coalescing, 200/20 ms observation means).
**Dependencies:** none. Closes bd-1za0z items (1)-(2).
**Complexity:** M
**Vision goals served:** V10, V36, V51.
**Would open beads close it?** Partially (bd-1za0z covers the telemetry defects, not the default).

#### G13: Duplicate controllers and half-finished seams — WRONG_APPROACH -> WORKING

**Current state:** Two e-processes (`ftui-render/src/budget.rs:212-330 EProcessState` wired; `ftui-runtime/src/eprocess_throttle.rs` with GRAPA, dead). Two degradation ladders (`BudgetController` wired; `degradation_cascade.rs` dead). Two diff-evidence ledgers (`terminal_writer.rs:1655` wired; `diff_evidence.rs` dead). Two allocation monitors (`ftui-render/src/alloc_budget.rs` referenced only by a doc comment in `frame_guardrails.rs:6`; `ftui-runtime/src/allocation_budget.rs` dead): allocation leak detection is not wired at all. Two terminal-session stacks (`ftui-core/src/terminal_session.rs` crossterm with panic hook `:1194`; `ftui-tty` `RawModeGuard` `:365-399` with its own hook `:312`). `ftui-backend` seam: events go through `BackendEventSource`; presentation bypasses `BackendPresenter` (only ftui-web implements it).
**Target state:** One e-process (with GRAPA adaptive betting) inside `BudgetController`; one degradation ladder; one diff ledger; allocation leak detection wired into `FrameGuardrails::check_frame`; shared session teardown logic in ftui-core used by both session stacks; `Program` presents through `BackendPresenter` implemented by ftui-tty and ftui-web.
**Success criteria:**
- [ ] After the merge, `scripts/check_module_reachability.py` shows no duplicate implementations (`eprocess_throttle`, `degradation_cascade`, `diff_evidence`, `allocation_budget` gone or experimental).
- [ ] Test `budget_controller_grapa_adapts_lambda`: with GRAPA the e-process crosses `1/alpha` sooner than fixed lambda on a step change, never on the null.
- [ ] Test `guardrails_detect_allocation_drift`: a synthetic linear memory growth triggers `AllocLeakDetector` through `check_frame` and a `guardrail_snapshot` line.
- [ ] PTY test `teardown_sequence_identical_native_vs_crossterm`: byte-identical teardown escape sequence order under both backends (kitty pop once, mouse off, paste off, cursor show, alt-screen leave).
- [ ] ftui-web's presenter and ftui-tty's presenter both implement `BackendPresenter`; `Program` no longer takes `W: Write` for presentation.
**Implementation plan:**
1. Port GRAPA lambda adaptation from `eprocess_throttle.rs` into `budget.rs::EProcessState`; quarantine then delete `eprocess_throttle.rs` (permission).
2. Delete-or-quarantine `degradation_cascade.rs`, `diff_evidence.rs`, `allocation_budget.rs`; wire `alloc_budget::AllocLeakDetector` into `frame_guardrails.rs` using the `memory_bytes` series already passed to `check_frame`.
3. Extract `ftui-core::session_teardown` (ordered cleanup steps, panic-hook chaining, kitty pop-once latch) used by `TerminalSession::drop` and `ftui-tty::RawModeGuard::drop`.
4. `ftui-backend`: keep `BackendPresenter`; implement it in `ftui-tty` (over the existing writer) and make `Program<M, E, P: BackendPresenter>`; `TerminalWriter` becomes the shared presenter core.
**Dependencies:** G07 (quarantine mechanics), G03 (lifecycle tests), G01 (constructors).
**Complexity:** XL
**Vision goals served:** V4, V12, V15, V37, V58, B, design gap row.
**Would open beads close it?** No.

#### G14: Keybinding system does not exist as described — NOT_STARTED -> WORKING

**Current state:** `crates/ftui-core/src/keybinding.rs` (1,913 lines) is an Esc-Esc `SequenceDetector` plus `SequenceConfig` (`:308-416`, env `FTUI_DISABLE_ESC_SEQ`). Widgets' `Keybinding`/`KeybindingHints` (`help_registry.rs:55`, `help.rs:1088`) are display-only. `pane_keymap` in ftui-runtime hardcodes pane keys. PTY tests `keybind_*` fail (Section 5.1).
**Target state:** A real keymap: bindings with priority levels (global, mode, widget), chord sequences (`g g`, `Ctrl+x Ctrl+s`) with timeout, context activation, conflict/shadowing report, serde load/save (TOML and JSON, feature `serde`), and a dispatcher used by the showcase, `pane_keymap`, and `Help` hints (G19).
**Success criteria:**
- [ ] Unit tests with a virtual clock: chord completes within timeout, expires after, single-key bindings still fire while a chord is pending, priority resolution (widget beats mode beats global), `conflicts()` reports shadowed bindings.
- [ ] Round-trip test: `KeyMap -> TOML -> KeyMap` equality; JSON likewise.
- [ ] PTY E2E `tests/e2e/scripts/test_keybinding_chords.sh`: `g g` jumps to top in the log viewer screen, `Ctrl+x Ctrl+s` shows the save toast; the existing `keybind_*` cases pass.
**Implementation plan:**
1. `keybinding.rs`: add `KeyCombo`, `Chord(Vec<KeyCombo>)`, `Binding<A> { chord, action: A, priority: Priority, context: Option<ContextId> }`, `KeyMap<A>`, `KeyDispatcher<A>` state machine reusing `SequenceDetector`'s timing, `ConflictReport`.
2. `serde` feature: derive on the types; `KeyMap::from_toml/to_toml` via the `toml` dep already used by `policy-config`.
3. `ftui-runtime/src/pane_keymap.rs` and the showcase `app.rs` global keys migrate to `KeyMap`; `Help`/`KeybindingHints` read from the same map.
4. Document in `docs/spec/keybinding-policy.md` (exists) and README.
**Dependencies:** none; G19 builds on it.
**Complexity:** L
**Vision goals served:** V62; README "Keybinding System (1,900+ Lines)".
**Would open beads close it?** No.

#### G15: Editor lacks coalescing, paragraph movement and clipboard commands — PARTIAL -> WORKING

**Current state:** `crates/ftui-text/src/editor.rs:498-516` `push_undo` pushes every operation; no paragraph movement; `Cmd` (`program.rs:325-373`) has no clipboard variants; only inbound `Event::Clipboard` exists (`ftui-core/src/event.rs:52`); `ftui-extras/src/clipboard.rs` (1,861 lines) already implements OSC 52 encoding.
**Target state:** Typing bursts coalesce into one undo step (break on word boundary, direction change, or 500 ms idle); paragraph movement exists; `Cmd::SetClipboard(String)` and `Cmd::GetClipboard` emit OSC 52 through `TerminalWriter` and deliver `Event::Clipboard` on reply.
**Success criteria:**
- [ ] Tests: typing "hello world" yields two undo steps; deletion runs coalesce; paragraph movement over mixed blank-line layouts.
- [ ] PTY E2E `test_clipboard_osc52.sh`: asserts `\x1b]52;c;<base64>\x07` on the wire for `SetClipboard`, and that a scripted reply produces one `Event::Clipboard`.
- [ ] `TextArea` in the `advanced_text_editor` screen wired to both (`y`/`p`).
**Implementation plan:**
1. `editor.rs`: `UndoGroup` with coalescing rules and an explicit `break_undo_group()`; expose `set_coalesce_idle(Duration)`.
2. `cursor.rs`: `move_paragraph_{up,down}` using blank-line boundaries.
3. `program.rs`: add the two `Cmd` variants; `TerminalWriter::write_osc52_set/query` reusing `ftui-extras` encoding moved into `ftui-core` (small module) to avoid a runtime->extras dependency.
**Dependencies:** none.
**Complexity:** M
**Vision goals served:** V57, C rows for editor and clipboard.
**Would open beads close it?** No.

#### G16: Subscription conveniences promised by the README — NOT_STARTED -> WORKING

**Current state:** `Every` subscription exists (`subscription.rs:477`); no `tick_every` function; no filesystem watcher; `Cmd::perform` does not exist (`Cmd::task*` does).
**Target state:** `tick_every(Duration)` returns a boxed `Every`; `file_watcher(path)` behind feature `fs-watch` (crate `notify`) yields `Event::Custom`-mapped messages; README documents `Cmd::task` (DOC).
**Success criteria:**
- [ ] Unit test with `LabClock`: `tick_every(16ms)` yields 3 ticks in 50 ms virtual time.
- [ ] Integration test with a temp dir: create/modify/delete produce three watcher messages within 1 s; feature-gated in CI `features` job.
- [ ] Showcase `async_tasks` screen shows a watched temp file changing.
**Implementation plan:** `subscription.rs` helpers; new `fs_watch.rs` under the feature; README edits.
**Dependencies:** none.
**Complexity:** S
**Vision goals served:** V32, C.
**Would open beads close it?** No.

#### G17: Widget features the README promises — PARTIAL/WRONG_API -> WORKING (cluster of 9)

- **G17.1 `ProgressBar` indeterminate mode**: animated marquee with `Spinner`-style frames driven by `frame` tick; snapshot at three phases. S.
- **G17.2 `JsonView` fold/unfold**: node ids, `toggle(path)`, keyboard `Enter`/`Space`, snapshot folded/unfolded. M.
- **G17.3 `TextArea` syntax hook**: `with_highlighter(Box<dyn Fn(&str) -> Vec<Span>>)` consumed per line; the `markdown_live_editor` screen uses `ftui-extras::syntax`. M.
- **G17.4 `TextInput` history**: ring buffer with Up/Down recall, `HistoryManager` reuse. S.
- **G17.5 `Sparkline` min/max markers**: glyph overrides for min and max samples with a style; snapshot. S.
- **G17.6 Border styles**: keep 5 (`Square, Ascii, Rounded, Double, Heavy`) and fix README, or add `Thick`, `Dashed`, `Dotted`, `Custom(BorderChars)` to reach the documented breadth. Decision: add `Custom` and `Dashed` (useful), README states the real count. S.
- **G17.7 `TableTheme` builders and per-column options**: `with_stripe_period(u8)`, `with_header_style`, `with_selection_style`, `with_column_truncation(col, Truncate::{Ellipsis, Clip, Wrap})`, `with_column_alignment`; `Table` honors them; snapshots in `table_theme_gallery`. M.
- **G17.8 `StyleSheet` consumers**: `Block::styled("heading")` and `Table::with_stylesheet(&sheet)` resolve names; test that a renamed style propagates. S.
- **G17.9 Convenience API**: `Frame::render_widget`, `Frame::render_stateful_widget`, `Frame::area()`; `pub type Layout = Flex` with `Layout::horizontal(constraints)`; README examples switch to them (or to the existing idioms; G06 decides CODE). S.

**Success criteria for the cluster:** each item has a unit test and a re-blessed snapshot; README widget table rows match; `scripts/widget_api_e2e.sh` extended with one scenario per item.
**Dependencies:** G06 decisions.
**Complexity:** M (cluster)
**Vision goals served:** V6, V39, V40, V41, C rows.
**Would open beads close it?** No.

#### G18: Gesture recognizer and hover stabilizer are unwired — DEAD -> WORKING

**Current state:** `crates/ftui-core/src/gesture.rs` (2,125 lines) has zero callers; defaults multi-click 300 ms, drag threshold 3 cells (`:66-69`); README says 500 ms and 2 cells. `hover_stabilizer.rs` (CUSUM) is used only by `mouse_playground`; `Table` hover is a plain compare (`table.rs:608-611`).
**Target state:** `Draggable`/`DropTarget` (`drag.rs`) and `TextArea` (double-click word, triple-click line) use `GestureRecognizer`; `Table` and `List` hover use `HoverStabilizer`; README states the real defaults.
**Success criteria:** unit tests for double/triple click selection in `TextArea`; a jitter test where one-cell mouse noise across a row boundary does not change Table hover; PTY E2E `mouse_playground` scenario logs recognized gestures as JSONL.
**Implementation plan:** wire in `drag.rs`, `textarea.rs`, `table.rs`, `list.rs`; expose `GestureConfig` on `ProgramConfig` so apps tune thresholds; README (G06).
**Dependencies:** none.
**Complexity:** M
**Vision goals served:** V15, V60.
**Would open beads close it?** No.

#### G19: Hint ranking is demo-only — DEAD -> WORKING

**Current state:** `hint_ranker.rs` (846 lines; Beta utility, VOI bonus, hysteresis 0.02) used only by `command_palette_lab.rs`; `Help`/`KeybindingHints` do not use it.
**Target state:** `Help::with_ranker(HintRanker)` orders hints by net value with hysteresis; usage feedback comes from the `KeyDispatcher` (G14) so shown hints learn from actual key use; `RankingEvidence::to_jsonl` goes to the evidence sink as `hint_ranking`.
**Success criteria:** no-flicker test (ranking stable under small utility noise), learning test (a used hint rises), evidence lines in the showcase E2E JSONL.
**Dependencies:** G14, G20.
**Complexity:** S
**Vision goals served:** README "Bayesian Hint Ranking".
**Would open beads close it?** No.

#### G20: Evidence and telemetry do not match the README; queue depth hardcoded — PARTIAL -> WORKING

**Current state:** Emitted events are `diff_decision`, `budget_decision`, `guardrail_snapshot`, `fairness_*`, `decision`/`decision_evidence`/`regime_transition`, `effect_queue_select`, `certificate_decision`, `task_executor_*`, `widget_refresh`; README names `resize_decision`, `conformal_gate`, `degradation_event`, `queue_select`, `voi_sample`. `voi_decision`/`voi_observe` have `to_jsonl` but Program never writes them (`program.rs:6301`). `telemetry_schema.rs` constants are referenced by nothing (literals match). `check_frame(memory_bytes, 0)` hardcodes queue depth (`program.rs:6117`) while `queue_telemetry().in_flight` is available.
**Target state:** README lists the real event names (DOC); `voi_sample` is emitted for inline-auto and for G10 signals (CODE); all tracing targets use `telemetry_schema` constants (mechanical edit across files, done by parallel subagents per AGENTS.md, not a script); `ftui.guardrails` and `ftui.a11y` added; queue depth fed from telemetry; a JSON schema for every event lives in `docs/spec/telemetry-events.md` and `tests/e2e/lib/e2e_jsonl_schema.json` validates showcase E2E output.
**Success criteria:** schema validation passes over a showcase run; unit test `guardrails_receive_live_queue_depth`; grep in CI (part of `check_readme_claims.py`) that no `"ftui."` string literal appears outside `telemetry_schema.rs`.
**Dependencies:** G10, G09 for new events.
**Complexity:** M
**Vision goals served:** V51, V54, V20; closes bd-1za0z item (3).
**Would open beads close it?** Partially (bd-1za0z item 3).

#### G21: SOS barrier provenance is false; two source files are orphaned — WRONG_APPROACH -> WORKING

**Current state:** `crates/ftui-runtime/src/sos_barrier_coeffs.rs:1-41` says "Auto-generated ... 2026-03-05" by `scripts/solve_sos_barrier.py`, which never existed; the constants are round hand-typed numbers; `sos_barrier.rs` is not used for admissibility. `timeline_aggregator.rs` (990) and `countmin_sketch.rs` (1,022) are not declared in `lib.rs`.
**Target state:** Either a real solver script exists and regenerates the coefficients reproducibly, or the header says the constants are hand-chosen and the module is experimental. The two orphans compile under `experimental`, and the aggregator backs the `action_timeline` screen.
**Success criteria:** header truthful; if the script route is chosen, `scripts/solve_sos_barrier.py` (cvxpy + SCS, spec in `sos_barrier_spec.toml`) regenerates a byte-identical file in CI; `action_timeline` snapshot shows aggregated counts from `TimelineAggregator`.
**Implementation plan:** decision by owner (script vs hand-chosen); this plan defaults to hand-chosen + experimental (G07) because nothing consumes the barrier; wire the aggregator into the demo under the feature.
**Dependencies:** G07.
**Complexity:** S (doc route) / M (script route)
**Vision goals served:** V19, V21.
**Would open beads close it?** No.

#### G22: doctor_frankentui is three products with gates that never run — WRONG_APPROACH -> WORKING (owner decision)

**Current state:** Section 5.4. Both workflows die at VHS install (G04.7). 192K lines, 47% tests, 7 of 128 files touch ftui.
**Target state (recommended):** the verification core (capture, seed-demo, suite, report, doctor, import, list-profiles) stays and its gates run nightly and per push; the TSX migration compiler, the alien-graveyard governance framework, and the nightly/stress machinery are moved to their own workspace members or repositories with their own CI, or feature-gated as `experimental` inside the crate so `cargo test -p doctor_frankentui` runs the core in minutes.
**Success criteria:**
- [ ] `doctor_frankentui Verification` job executes the happy, failure, determinism and coverage scripts and uploads the artifact map; Extended Verification green three nights.
- [ ] `cargo test -p doctor_frankentui` (core only) under 5 minutes locally via rch.
- [ ] README and AGENTS.md describe exactly what the binary does and which subcommands are experimental.
**Implementation plan:** (1) G04.7; (2) module map by product with line counts (Section 5.4 lists them); (3) owner decision; (4) execute the split or gating; (5) docs.
**Dependencies:** G04.7 first; owner decision.
**Complexity:** XL
**Vision goals served:** V68.
**Would open beads close it?** No.

#### G23: "Runs in a browser" cannot be reproduced from this repo — PARTIAL -> WORKING (owner decision on scope)

**Current state:** Section 5.2. `ftui-web` emits patches for an external host; no DOM/canvas code; DPR/zoom is a comment; the showcase HTML needs an out-of-tree bundle and an unbuilt `pkg/`; CI never builds either crate for wasm32.
**Target state:** Both crates build for wasm32 in CI (G04.13); a minimal in-tree JS host (`sdk/showcase-host.js`, no bundler) drives `ShowcaseRunner` and paints flat patches into a `<pre>` grid so `frankentui_showcase_demo.html` works from a `wasm-pack build` alone; DPR/zoom is implemented for that host (cell metrics from `getBoundingClientRect`) or the README claim is removed; README web sections say "host-driven patch producer" until a renderer exists.
**Success criteria:** a headless-browser CI step (playwright or `wasm-bindgen-test` in node) loads the page, advances 60 frames, and asserts the Dashboard title text is present in the grid; `docs/spec/wasm-showcase-runner-contract.md` matches the exports (already true).
**Dependencies:** G04.13; owner decision on how far to go.
**Complexity:** L
**Vision goals served:** V8.
**Would open beads close it?** No.

#### G24: Asupersync lane and Shadow policy are labels — PARTIAL -> WORKING

**Current state:** `RuntimeLane::resolve()` maps Asupersync to Structured unconditionally (`program.rs:2734-2742`); the `asupersync-executor` feature builds a real pool (`:3579-3690`) reachable only via `EffectQueueConfig::with_backend`; `RolloutPolicy::Shadow` logs at startup (`:4909`); shadow comparison lives in the harness.
**Target state:** With the feature on, selecting the Asupersync lane resolves to the Asupersync executor; without it, resolution logs a warning and falls back (documented). `RolloutPolicy::Shadow` in `Program` records per-frame checksums and lane metadata into the evidence sink so `ftui-harness` `ShadowRun` can compare two recorded runs; README describes shadow-run as a harness workflow. The README also presents the queueing scheduler (SRPT, Smith's rule, aging; `queueing_scheduler.rs`, 2,891 lines) as the effect scheduler, but it runs only under the opt-in `EffectQueue` backend while the default lanes spawn a thread per task (`program.rs:2785-2791`): this block also decides the default backend by benchmark (`runtime_effect_queue_drain` baseline row plus a burst-of-200-tasks latency bench) and either makes `EffectQueue` the default or documents the scheduler as opt-in (V48).
**Success criteria:** unit test `asupersync_lane_resolves_to_asupersync_backend_when_feature_enabled` (feature-gated) and its negative; `rollout_drills.rs` E2E compares two evidence files and yields `ShadowVerdict::Match`; the backend decision is recorded with the bench numbers in `docs/perf/effect_backend_<date>.md` and reflected in README "Queueing-Theoretic Scheduler".
**Dependencies:** none.
**Complexity:** M
**Vision goals served:** V52.
**Would open beads close it?** No.

#### G25: Performance budgets are unenforced and README numbers are unbacked — UNPROVEN -> WORKING

**Current state:** `scripts/perf_regression_gate.sh` consumes `tests/baseline.json` but no workflow runs it; `benchmarks` job runs `bench_budget.sh --quick` on main pushes with 1.5x envelopes; `runtime_first_frame`, `runtime_shutdown_latency`, `runtime_command_roundtrip` are skipped as `non_criterion_baseline`; no budgets for present at 120x40/200x60, input parse+dispatch, bytes emitted, wrap, allocations; README quotes 100x50 numbers no bench produces.
**Target state:** A `perf-gate` job runs the gate on main pushes and nightly with `--json` artifacts; baseline gains the plan's budgets with criterion names; README numbers are regenerated from the artifact by a script.
**Success criteria:**
- [ ] `tests/baseline.json` rows: `present_80x24_sparse` (p50 < 1 ms, p99 < 3 ms), `present_120x40_sparse` (p50 < 2 ms, p99 < 6 ms), `present_200x60_sparse` (p50 < 6 ms, p99 < 18 ms), `input_parse_dispatch_event` (< 100 µs), `bytes_emitted_sparse_5pct` (O(changes): bytes < 8 x changed cells + 64), `wrap_200_lines` (< 2 ms), `frame_allocations_ascii_scene` (0 allocations in the ASCII path), `text_width_non_ascii` (G08).
- [ ] New benches: `crates/ftui-core/benches/input_parser_bench.rs`, `crates/ftui-text/benches/wrap_bench.rs`, presenter sizes exist; `CountingWriter` used for bytes; feature `alloc-count` with a counting `#[global_allocator]` in benches.
- [ ] `FrameArena` (V29) carries the per-frame allocations that the allocation bench exposes: wrapped-line span vectors in `ftui-text` wrap, solved `Rect` lists in `Flex::split`, and `ChangeRun` vectors in the diff take their storage from `frame.arena` when present (the arena is already plumbed through `Frame` and reset by `Program`; only `TextInput` and the dashboard use it today). Acceptance is the `frame_allocations_ascii_scene` row reaching zero and a non-ASCII scene dropping by at least half.
- [ ] `scripts/render_perf_readme.py` writes `docs/perf/baseline_<date>.md` and the README "Benchmark Suite" block from the gate JSON; `check_readme_claims.py` verifies the block hash.
**Dependencies:** G04.12 (job topology).
**Complexity:** L
**Vision goals served:** V35, F; plan-doc 0.12.
**Would open beads close it?** No.

#### G26: The plan's primary target has no consumer — PARTIAL -> WORKING

**Current state:** `ftui-harness` is a test harness, not an app; `docs/tutorials/agent-harness.md` describes a Claude/Codex-style session; no in-tree app streams a child process under stable chrome.
**Target state:** `crates/ftui/examples/agent_shell.rs`: spawns a command (`ProcessSubscription`), streams its stdout/stderr into scrollback via `write_log` with sanitization, keeps a status line and a `TextInput` in the inline chrome, supports links, resize, Ctrl-C forwarding, and crash-safe teardown; the tutorial targets it; it is the flagship inline demo in the README.
**Success criteria:** `scripts/e2e_test.sh` scenario `agent_shell_log_spam`: 10,000 log lines at full speed while the chrome stays stable; assertions on scrollback integrity (canonicalized transcript contains all lines in order), zero `2J`/`1049h` in inline mode, and teardown sequence; JSONL log of frame counts and bytes.
**Dependencies:** G01, G27 (sanitization modes).
**Complexity:** M
**Vision goals served:** plan-doc 0.1 primary target; V1.
**Would open beads close it?** No.

#### G27: Untrusted-output policy is half built — PARTIAL -> WORKING

**Current state:** `write_log` and `LogSink` sanitize by default (`terminal_writer.rs:2157`, `log_sink.rs:54`); no `write_raw`/SGR-only mode (ADR-006); adversarial tests are unit-level; no named "inline never clears the screen" test.
**Target state:** `TerminalWriter::write_log_raw` (explicit opt-in) and `write_log_sgr_only`; `LogSink::raw()`; adversarial PTY tests; the invariant test.
**Success criteria:** `crates/ftui-harness/tests/pty_injection_adversarial.rs` feeds ESC/CSI/OSC/DCS/APC/C1 payloads and asserts the terminal model is unchanged and no full-clear sequences appear; `inline_never_clears_screen` proptest over harness scenarios asserts no `\x1b[2J`, `\x1b[3J`, `\x1b[?1049h` in inline mode; ADR-006 status Accepted.
**Dependencies:** none.
**Complexity:** M
**Vision goals served:** plan-doc ADR-006, kernel invariant "inline never clears".
**Would open beads close it?** No.

#### G28: Built-but-unqueried structures — PARTIAL -> WORKING

**Current state:** `diff.rs` computes a summed-area table (`:789-805`, `:1010-1026`) that only tests read; tile skipping uses a boolean grid and engages at 12,000+ cells (`:483`). `caps_probe.rs` builds a log-BF ledger only for the demo (`:1153`); production `probe_capabilities_unix` sets booleans.
**Target state:** SAT either drives a two-level (tile-row then tile) skip that wins on 200x60 sparse frames by at least 10% in the diff bench, or it is deleted (permission) and the README sentence goes; the capability ledger is the production combiner for env + probe evidence and emits `capability_decision` (feeds G05).
**Success criteria:** bench `diff_200x60_sparse` before/after; unit tests for ledger combination with conflicting env and probe evidence.
**Dependencies:** G05 uses the ledger.
**Complexity:** M
**Vision goals served:** V64, README "Summed-Area Table", "Bayesian Capability Detection".
**Would open beads close it?** No.

#### G29: i18n overclaims — PARTIAL -> WORKING (scoped)

**Current state:** `ftui-i18n` is a string catalog plus plural rules (1,160 lines); no number/date formatting; no bidi integration; demo languages en/es/fr/ru/ar/ja.
**Target state:** README claims reduced to what exists (DOC) plus two CODE items: `LocaleContext::direction()` drives `Paragraph` alignment and cursor movement through `ftui-text` bidi when the `bidi` feature is on; the demo adds German. Number/date formatting is retracted (a full ICU dependency is out of scope; recorded as a decision).
**Success criteria:** RTL snapshot for the i18n screen in Arabic; PTY test `rtl_locale_not_selected` (G04.9) green; German strings present.
**Dependencies:** none.
**Complexity:** M
**Vision goals served:** V47.
**Would open beads close it?** No.

#### G30: Runtime API names in README vs code (persistence, macro player, simulator checksum, SLO) — WRONG_API -> WORKING

Resolved as DOC rows in G06 plus quarantine of `slo` in G07; no separate code work. Listed here so the vision checklist rows V25-V28 have an owner. S.

#### G31: Windows is "validated" on paper — PARTIAL -> WORKING (scoped)

**Current state:** `docs/WINDOWS.md` says validated 2026-02-03; every Windows CI job since is red (G04.3); native backend deferred; `run_native` errors on Windows; crossterm path needs the feature (G01).
**Target state:** Windows builds and runs the README example over crossterm by default (G01 + G04.3), the PTY-less smoke (ConPTY via `script`-equivalent is not available; use the headless simulator plus a `cargo run` start/stop check) runs on `windows-latest`, and `docs/WINDOWS.md` states the real matrix with run ids. ADR-004 accepted with the "crossterm-only on Windows" decision.
**Complexity:** M (after G01/G04.3)
**Vision goals served:** V67.

### 7.3 Minor gaps (polish and completeness)

#### G32: SIGTSTP/SIGCONT leaves the shell in raw mode — NOT_STARTED -> WORKING
Covered by open bead **bd-d4dtr** (design needed: restore cooked state on TSTP, re-raise with default disposition, re-arm on CONT, force full repaint). Add a PTY test that sends `SIGTSTP` then `SIGCONT` and asserts the mode transitions. S-M. **Would open beads close it?** Yes.

#### G33: `ftui-simd` is an empty published crate; `ftui-demo-showcase` 0.1.1 lingers on crates.io — WRONG_APPROACH -> WORKING
Owner decision: give `ftui-simd` real safe SIMD paths (portable_simd is nightly; the workspace is nightly) for `bits_eq` row compare and ASCII width with benches, or unpublish/yank and remove it from the workspace (permission). Yank `ftui-demo-showcase` 0.1.1 or publish a README-only 0.6.0 marked deprecated. S (decision) / L (implement).

#### G34: Stale governance docs — WRONG -> WORKING
`docs/risk-register.md` summary vs rows; `docs/main-todo-bead-map.md` regenerated from beads by `scripts/pane_test_summary_aggregate.py`-style script or deleted (permission); ADR-004/005/006/008/010 accepted or superseded; `docs/reports/deep-codebase-review-final.md` gets a superseded banner pointing here. S.

#### G35: Harness and showcase usage docs — WRONG_API -> WORKING
`ftui-harness/examples/minimal.rs` becomes a hello world; README Configuration section lists `FTUI_HARNESS_*` for the harness and `--screen`/`FTUI_DEMO_SCREEN`/`FTUI_DEMO_SCREEN_MODE` for the showcase; Troubleshooting mouse line corrected. S.

#### G36: Input parser gaps — PARTIAL -> WORKING
SGR-pixels (1016) parsing and DCS/APC payload capture (currently consumed/discarded), or README retracts. Fuzz targets already cover the parser; extend with 1016 sequences. M.

#### G37: Process guardrails — NOT_STARTED -> WORKING
`br` pre-close check (`scripts/br_close_guard.sh`): refuse closing a bead whose reason lacks a test name, CI run id, or PR/commit; AGENTS.md "Landing the Plane" requires it; monthly reality-check job re-runs Section 1 commands and diffs the claims ledger. S.

#### G38: Plan-doc leftovers — NOT_STARTED -> DECIDED
SSH extra: drop from the plan (documented); formal TLA+ specs: keep `docs/spec/state-machines.md` as "formal-ish" and say so; execution tracker regenerated (G34). S.

#### G39: AGENTS.md `tests/` claim and fuzz cadence — WRONG -> WORKING
AGENTS.md says cross-component tests live in `tests/`; they live in per-crate `tests/`. Fix the text; add the nightly fuzz job (G04.5). S.

#### G40: `verify_no_regression` order dependence — WRONG_APPROACH -> WORKING
One test captures and verifies in-process; the gitignored file becomes an optional cache with provenance; a stale file is ignored with a logged reason. S.

#### G41: Release and version hygiene — PARTIAL -> WORKING
Release checklist file `docs/release-checklist.md`: README version string, crates.io versions, claims ledger green, compat matrix green, consumer smoke green, CHANGELOG entry; `release.yml` idempotent (G04.11). S.

#### G42: Final integration verification — NOT_STARTED -> WORKING
One closing block that depends on every other block: run every row of Section 7.6 on a clean clone, archive the outputs under `docs/reports/reality-check-verification-<date>/` (JSONL logs, compat matrix, perf artifact, claims-ledger report, three green CI run ids), and record the vision-delivery percentage against Section 3 in a short table at the top of this document. This is the bead that closes the reality-gap epic; it may not close while any Section 3 row is still PARTIAL, DEAD, WRONG_API or NOT_STARTED without a documented owner decision. M.

### 7.4 Would existing open beads close the gaps?

| Bead | Covers | Verdict |
|---|---|---|
| bd-d4dtr (P3) | G32 | Yes, fully |
| bd-1za0z (P3) | telemetry defects in G12; queue depth in G20 | Partially |
| everything else (G01-G31, G33-G41) | nothing | No bead exists |

### 7.5 Dependency graph

```mermaid
flowchart TD
  G03[G03 signal race + nextest] --> G04[G04 CI to green]
  G04_3[G04.3 ftui-tty on Windows] --> G01[G01 default backend]
  G01 --> G02[G02 README doc-tests]
  G07[G07 quarantine + reachability gate] --> G06[G06 claims ledger + README rewrite]
  G02 --> G06
  G25[G25 perf gates] --> G06
  G01 --> G26[G26 agent shell app]
  G27[G27 write_raw + adversarial] --> G26
  G28[G28 caps ledger + SAT] --> G05[G05 probing + compat matrix]
  G07 --> G13[G13 one controller each]
  G03 --> G13
  G01 --> G13
  G20[G20 evidence/telemetry] --> G10[G10 VirtualizedList]
  G20 --> G09[G09 a11y tree]
  G20 --> G19[G19 hint ranker]
  G14[G14 keybindings] --> G19
  G14 --> G04_9[G04.9 PTY E2E failures]
  G10 --> G04_9
  G29[G29 i18n] --> G04_9
  G04_7[G04.7 VHS] --> G22[G22 doctor scope]
  G04_13[G04.13 wasm32 builds] --> G23[G23 web host]
  G06 --> G34[G34 governance docs]
  G04_12[G04.12 job topology] --> G25
  G04 --> G42[G42 final verification]
  G06 --> G42
  G05 --> G42
  G13 --> G42
  G22 --> G42
  G23 --> G42
```

Parallel tracks that can start on day one with no dependencies: G03, G04.1-G04.7/G04.10/G04.11, G05 (probe), G07, G08, G11, G12, G14, G15, G16, G17, G18, G21, G24, G27, G28, G36, G37, G40.

### 7.6 Verification plan (after all bridge work)

| Vision goal | How to verify |
|---|---|
| V1 inline mode, V31 sync output, V49 strategies | `scripts/pty_identity_matrix.py` matrix green; `agent_shell_log_spam` E2E; `inline_never_clears_screen` test |
| V5 composable crates, A onboarding | `scripts/consumer_smoke_e2e.sh` on Linux, macOS, Windows |
| V6 widgets, V39-V45 APIs | README doc-tests; `widget_api_e2e.sh` scenarios; claims ledger check |
| V8 web | headless-browser CI step (G23) |
| V10-V14, V36, V37 Bayesian layer | evidence JSONL schema validation over a showcase run showing `decision_evidence` (bocpd), `budget_decision`, `voi_sample`, `guardrail_snapshot`, `capability_decision`, `hint_ranking`, `a11y_announcement` |
| V20, V21 caches | `text_width_non_ascii` baseline row; reachability gate |
| V33 unsafe | existing forbid check plus `scripts/check_readme_claims.py` |
| V35 perf | `perf-gate` job artifact and `docs/perf/baseline_<date>.md` |
| V46 a11y | `dashboard_a11y_tree_80x24.snap`; `a11y_transitions_e2e.sh` |
| V52 lanes | feature-gated lane resolution tests; `rollout_drills.rs` |
| V62 keybindings | `test_keybinding_chords.sh` |
| V65 showcase counts | `all_screens_count` test and ledger row |
| V67 Windows | Windows CI job green; `docs/WINDOWS.md` run ids |
| V68 doctor | both doctor workflows green three runs |
| V70 gates | three consecutive green `ci.yml` runs; nextest timeouts |
| C every row | claims ledger 100% with proofs; README doc-tests |
| F plan-doc DoD | `write_raw` tests, agent shell E2E, perf rows, ADR statuses |

### 7.7 Beads created (Phase 3a, 2026-09-02)

Phase 3a was executed on 2026-09-02 through the `br` CLI only. One root epic
`bd-g00-root-epic-ewths` ("epic(reality-gap 2026-09)") parents 42 gap epics, which parent
226 child beads (implementation, tests, E2E, docs, and owner-decision beads), for 268 new beads
with 388 blocking edges plus 5 edges that link the two pre-existing open beads: `bd-d4dtr` was
reparented under the G32 epic (blocked by the G32 design bead; the G32 tests bead is blocked by
it) and `bd-1za0z` is now blocked by the G12 telemetry bead, the G20 evidence bead and the G13
allocation-monitor bead that absorb its remaining items. `br dep cycles` reports none. Every
bead description is self-contained (context and promise, current state with file:line evidence,
target state, file-by-file plan, success criteria, tests and logging, dependencies, risks,
definition of done), so this document is reference material from here on, not a prerequisite.

| Gap | Epic id | Beads | Epic title |
|---|---|---|---|
| G01 | `bd-g00-root-epic-ewths.1` | 6 | Library consumers can run a program under the ftui facade's default features |
| G02 | `bd-g00-root-epic-ewths.2` | 4 | Every rust fence in README, getting-started and agent-harness is a compiled doc-test |
| G03 | `bd-g00-root-epic-ewths.3` | 4 | Per-Program termination-signal state and nextest timeouts so the runtime test binary canno |
| G04 | `bd-g00-root-epic-ewths.6` | 38 | main CI has not been green in 40 runs — cluster of 15 fixes to green-main |
| G05 | `bd-g00-root-epic-ewths.4` | 8 | Sync output and DECSTBM on every capable terminal: DECRPM probe, identities, self-test, ma |
| G06 | `bd-g00-root-epic-ewths.5` | 8 | Claims ledger, README-claims CI checker, and one truthful rewrite of README.md and AGENTS. |
| G07 | `bd-g00-root-epic-ewths.11` | 7 | Quarantine dead modules behind experimental, gate reachability in CI, exercise unused widg |
| G08 | `bd-g00-root-epic-ewths.12` | 4 | Put one benchmark-selected width cache on the production grapheme_width path |
| G09 | `bd-g00-root-epic-ewths.13` | 8 | Build the accessibility tree every frame, diff it, announce live regions, show it in the p |
| G10 | `bd-g00-root-epic-ewths.14` | 7 | Connect VirtualizedList to the Fenwick index, height predictor, VOI remeasure, and search  |
| G11 | `bd-g00-root-epic-ewths.15` | 4 | Conformal frame-time gating on by default with warm-up; stages stay experimental |
| G12 | `bd-g00-root-epic-ewths.16` | 6 | BOCPD default resize regime detector with heuristic fallback, proven by a differential rep |
| G13 | `bd-g00-root-epic-ewths.17` | 11 | One controller each (e-process, ladder, diff ledger, allocation), shared teardown, present |
| G14 | `bd-g00-root-epic-ewths.20` | 7 | Keybinding system with priorities, chords, contexts, conflicts and serde (NOT_STARTED -> W |
| G15 | `bd-g00-root-epic-ewths.21` | 8 | Editor undo coalescing, paragraph movement and outbound clipboard commands (PARTIAL -> WOR |
| G16 | `bd-g00-root-epic-ewths.22` | 5 | tick_every and file_watcher subscription conveniences (NOT_STARTED -> WORKING) |
| G17 | `bd-g00-root-epic-ewths.23` | 21 | Nine widget features the README promises (PARTIAL/WRONG_API -> WORKING, cluster of 9) |
| G18 | `bd-g00-root-epic-ewths.24` | 5 | Wire GestureRecognizer and HoverStabilizer into widgets (DEAD -> WORKING) |
| G19 | `bd-g00-root-epic-ewths.25` | 3 | Hint ranking into Help with KeyDispatcher usage feedback (DEAD -> WORKING) |
| G20 | `bd-g00-root-epic-ewths.26` | 6 | Evidence/telemetry names, voi_sample writer, queue depth, schema validation (PARTIAL -> WO |
| G21 | `bd-g00-root-epic-ewths.18` | 5 | Truthful SOS barrier provenance; compile orphan aggregator/CMS; exercise in action_timelin |
| G22 | `bd-g00-root-epic-ewths.28` | 6 | doctor_frankentui scope decision and core gates that actually run in CI |
| G23 | `bd-g00-root-epic-ewths.29` | 7 | make 'runs in a browser' reproducible from this repo (in-tree host, wasm32 CI) |
| G24 | `bd-g00-root-epic-ewths.30` | 6 | Asupersync lane resolves to its executor, Shadow policy records evidence |
| G25 | `bd-g00-root-epic-ewths.31` | 8 | enforce performance budgets in CI and back README numbers with artifacts |
| G26 | `bd-g00-root-epic-ewths.32` | 5 | agent shell reference app: child process into scrollback under stable chrome |
| G27 | `bd-g00-root-epic-ewths.33` | 4 | finish the untrusted-output policy: raw/SGR-only opt-in, adversarial PTY tests |
| G28 | `bd-g00-root-epic-ewths.19` | 7 | Make the summed-area table earn its cost or go; make the capability ledger the production  |
| G29 | `bd-g00-root-epic-ewths.34` | 5 | i18n scoped truth: RTL via LocaleContext::direction and bidi, German, retract formatting |
| G30 | `bd-g00-root-epic-ewths.35` | 2 | runtime API names in README (persistence, macro player, checksum, SLO) as DOC rows |
| G31 | `bd-g00-root-epic-ewths.36` | 4 | Windows scoped truth: crossterm by default, windows-latest smoke, real matrix |
| G32 | `bd-g00-root-epic-ewths.37` | 3 | SIGTSTP/SIGCONT suspend-resume (bd-d4dtr implements; design note and PTY test here) |
| G33 | `bd-g00-root-epic-ewths.38` | 5 | ftui-simd implement-or-unpublish and yank stale ftui-demo-showcase 0.1.1 |
| G34 | `bd-g00-root-epic-ewths.39` | 4 | stale governance docs: risk register, ADR statuses, bead map, superseded review |
| G35 | `bd-g00-root-epic-ewths.40` | 4 | harness hello world and truthful harness/showcase configuration docs |
| G36 | `bd-g00-root-epic-ewths.27` | 4 | Input parser gaps: SGR-Pixels 1016, DCS payload capture, APC policy (PARTIAL -> WORKING) |
| G37 | `bd-g00-root-epic-ewths.7` | 4 | Process guardrails — evidence-bearing close reasons, Landing the Plane, monthly reality ch |
| G38 | `bd-g00-root-epic-ewths.41` | 2 | plan-doc leftovers decided: SSH extra dropped, TLA+ wording, execution tracker |
| G39 | `bd-g00-root-epic-ewths.8` | 3 | AGENTS.md tests/ claim is false; fuzzing has no nightly cadence — WRONG -> WORKING |
| G40 | `bd-g00-root-epic-ewths.9` | 3 | verify_no_regression is order-dependent and stale-file-sensitive — WRONG_APPROACH -> WORKI |
| G41 | `bd-g00-root-epic-ewths.10` | 3 | Release and version hygiene — checklist plus idempotent release — PARTIAL -> WORKING |
| G42 | `bd-g00-root-epic-ewths.42` | 3 | final integration verification on a clean clone with archived evidence |

Labels: every new bead carries `reality-check-2026-09` and `gap:GNN` plus one area label.
Owner-decision beads (type `question`, P1) block the work that depends on them: G06 (CODE vs
DOC table confirmation), G07 and G13 and G28 (deletion permissions), G21 (SOS solver route),
G22 (doctor_frankentui scope), G23 (browser scope), G33 (ftui-simd), G34 (todo-bead-map
deletion). `br ready --json` lists the unblocked work; `bv --robot-triage` ranks it.

---

## 8. Historical next steps (superseded)

These were the September 1 instructions. The September 4 cycle above completed
the ambition, regeneration and refinement work. The current dependency graph
separates reversible implementation from optional owner decisions; the following
list does not impose a new global approval prerequisite.

1. Owner answers the eight decision beads (all P1, type `question`).
2. Phase 4 ambition rounds revise Section 7 in place, then Phase 3a re-generates or amends the
   affected beads; Phase 5 refinement passes (four to five rounds) polish the beads with `br`
   and `bv`.
3. Implementation starts from `br ready --json`; highest leverage first: G01 (default backend),
   G03 (signal race), G02 (README doc-tests), G05 (capability probing), G04 (CI to green).
