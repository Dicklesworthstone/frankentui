# Claims ledger

Tracks the 37 mismatch claims (C01–C37) and 71 vision goals (V01–V71)
from `bd-g00-root-epic-ewths.5` and `.5.2`, plus 39 current artifact-status
claims (S01–S39) and 20 extracted capability and verification claims (N01–N20).
Historical observations from `ab07291f` are not evidence that a claim is true today.

## Update rule and verification boundary

A README/AGENTS change that adds or changes a tracked claim must add or
update its row in the same commit. Enforcement belongs to the DSR claims
gate in `bd-g00-root-epic-ewths.5.3`; GitHub Actions is not authorized.
The schema validator checks structure only. Pending rows are not passes.
Neither a referenced path nor an identifier alone proves runtime behavior.
`last_verified` is `-` until the stated claim has actually been verified.

Locations retain both a source filename and a text anchor, rather than relying
on drifting line numbers. C/V anchors may describe superseded historical text;
these rows preserve the audit obligation, not an assertion about today's README.
The owner is the accountable current bead; exact historical decisions and
secondary owner aliases remain in the Historical decision details section.

## Proof grammar

`test:<crate>::<name>` — a named test in the retained test inventory.
`path:<repo-relative>` — a repository path exists; proves existence only.
`ident:<Rust identifier or string>` — production source contains the identifier.
`cmd:<shell command that must exit 0>` — an explicitly permitted, bounded command.
`job:<workflow>:<job>` — historical syntax only; not an executable proof under DSR-only policy.
`count:<python expression over repo files>` — a restricted counting expression.
`manual:<YYYY-MM-DD>:<who>` — a dated manual verification, expires after 90 days.
`bead:<slug>` — an unresolved implementation obligation, not a passing proof.

Multiple proofs are separated by `; `. Table pipes inside cells are escaped.
Kinds: `count`, `api`, `constant`, `default`, `event`, `file`, `algorithm`,
`example`, `ci`, `env`, `status`.
Decisions: `CODE`, `DOC`, `DOC+quarantine`, `regenerate`, `n/a`.
Statuses: `proven`, `pending-code`, `pending-doc`, `retracted`, `allowlisted`.
An open owner is not evidence of correctness; a closed owner requires a concrete
replacement proof before a pending row can become proven.

## Seed verification and remaining acceptance

The 2026-09-17 seed contains 147 rows: C01–C37, V01–V71 and S01–S39.
Source-to-ledger comparison verified exact C/V claim text, unique IDs, nine
columns, text anchors and existing owner IDs.

As of 2026-10-20 the distribution across 167 rows is 2 pending-code,
0 pending-doc, 56 retracted and 109 proven. Regenerate this sentence from
`python3 scripts/check_readme_claims.py --schema-check` rather than by hand;
it had drifted from the table before 2026-09-19.

The jump in `retracted` on 2026-09-19 is one audit, not a collapse: every
README section marked **Status: experimental** was checked against whether any
crate's `src/` imports the module it describes. None of the eleven did. Those
sections now carry a `Where it runs` line, `make claims` keeps them carrying
one, and their rows are retracted. The modules are real, tested research code;
the claim that the runtime uses them was not.

(A hand count of those sections found eight. The gate found eleven — three
subsections carry the marker under a parent heading that does not. That is the
argument for the gate over the audit.)

A row becomes `proven` only when a named test pins the specific thing the
README says, not something adjacent. The proven set:

- V64 / S04 (Bayesian capability detection): every log-odds weight the README
  quotes matches `caps_probe.rs`, pinned by `weights_are_unchanged`.
- S09 (BOCPD): opt-in, not on by default — the differential replay measured it
  losing on 6 of 6 storm patterns and the default went back on 2026-09-23
  (`bd-h8l3d`). Pinned by
  `config_default_leaves_bocpd_off_with_heuristic_fallback`.
- S11 (VOI): the README now tabulates all three VOI configurations side by side
  (`InlineAutoRemeasureConfig::default()` at `program.rs:4623`, `VoiConfig::default()`
  at `voi_sampling.rs:220`, and `RemeasurePolicy::default()` at `virtualized.rs:73`)
  and documents `voi_sample` evidence for both `"inline_auto"` and `"virtualized_list"`.
- S14 (Mondrian conformal): the four documented values were true but
  unguarded, so `default_config_matches_the_documented_values` was added.
- S15 (CUSUM): `alloc_budget.rs` is wired into `FrameGuardrails`, pinned by
  `guardrails_detect_allocation_drift`.
- S17 (gestures): defaults pinned by `gesture::default_config_values`.
- S25 (e-graph): proven in the other direction — the section now states the
  measured truth, that it runs nowhere on the layout path.
- V61 (Input parser): bounded 8 KiB DCS payload capture (`TerminalResponse::Dcs`), default-Alt / opt-in APC policy (`set_capture_apc(true)` -> `TerminalResponse::Apc`), XTWINOPS cell-size learning (`CSI 6 ; h ; w t` -> `TerminalResponse::CellSize`), and SGR-Pixels (`?1016h`, `set_pixel_mouse(true)`, `MouseEvent::pixel`) proven by unit, proptest, and PTY E2E tests.
- V62 (Keybinding system): `KeyMap`, `Chord`, `KeyDispatcher`, `Priority::{Global, Mode, Widget}`, `ContextId`, `KeyMap::conflicts()`, TOML/JSON `serde` round-trip, `pane_keymap`, `Help::from_keymap` / `KeybindingHints::from_keymap`, and showcase global + screen chords (`g g`, `Ctrl+x Ctrl+s`) proven by unit, simulator, snapshot, snippet, and PTY E2E tests.
- C26, V47, N01, N02, N03, N04, N05 (G29 locale context, bidi integration, seven demo
  languages, CLDR v45.0 number/date formatting, plural rules).
- C01 (`frame.render_widget` / `render_stateful_widget` / `area`), C12
  (clipboard commands) and C13 (`tick_every`, `file_watcher`): all three were
  filed as `pending-code` — implementation outstanding — for code that already
  existed and was already covered by a test. Verified 2026-09-19.
- S03 (Bayesian diff strategy): on by default (`bayesian_enabled: true`) and
  driving the per-frame choice via `select_with_scan_estimate` in
  `terminal_writer.rs`. The README's Beta prior — "α₀ = 1, β₀ = 19 → E[p] = 5%"
  — and the `c_scan`/`c_emit` cost weights were true but unguarded, so
  `config_default_all_fields` was extended to pin them, same as S14.
- S27 (degradation cascade): **real, and easy to mis-audit.** The runtime's PID
  controller sets a level (`program.rs`), pushes it to the frame
  (`frame.set_degradation`), and **64 widget modules (50 in `ftui-widgets` and
  14 in `ftui-extras`, plus `ftui_widgets::lib.rs`) read
  `frame.buffer.degradation`** and shed work accordingly. Do not confuse it with
  `ftui-runtime::degradation_cascade`, which is quarantined and wired to
  nothing: the cascade that runs lives in `ftui-render::budget` plus
  `program.rs` plus the widgets. Marking this section experimental because of
  the module name would be wrong.
- V08 (Web/WASM backend): **strictly scoped to host-driven WASM patch
  emission (`ftui-web` + `ftui-showcase-wasm`) and the in-tree DOM `<pre>` text
  host (`crates/ftui-showcase-wasm/sdk/showcase-host.js`)**; first-party
  in-tree WebGPU browser rendering (`frankenterm-web`) remains open under
  `bd-g00-root-epic-ewths.29.9` and owner decision `bd-g00-root-epic-ewths.49.3`.
- V58 is the same distinction from the other side, and the two rows must not be
  collapsed: V58 says *"degradation cascade **module**"* and is retracted,
  because `ftui-runtime::degradation_cascade` is quarantined and imported by
  nothing. S27 says the cascade *runs*, and is proven. Both are correct at once.
  A row that names a module is a claim about that module, not about the
  capability that shares its name.

Three retractions on 2026-09-19 are **half-true claims**, which are their own
hazard: the row reads as correct because part of it is.

- V20 "S3-FIFO cache for caps **+ width**" — S3-FIFO really does back the width
  cache (`ftui-core/src/lib.rs:378`), but terminal capability detection is not
  cached at all; it runs once per session, as the README now says.
- V21 "**W-TinyLFU** width cache + PAC-Bayes CMS" — the W-TinyLFU and LRU caches
  in `ftui-text` are benchmark subjects and are not on the render path.
- V41 "Widget composition helpers `render_widget`, **`Layout`**" —
  `render_widget` is real and compiled by a snippet; there is no `Layout` type
  in ftui-layout, only `Flex`.
- V12 / S12 "E-process / **GRAPA** anytime-valid monitors" was retracted on
  2026-09-19 while `ftui_render::budget::EProcessState` used a fixed $\lambda$
  and the README wrote the multiplicative-wealth form. Both were resolved in
  `epic(G13)` (`bd-g00-root-epic-ewths.17`): the README now documents the
  exponential form $E_t = E_{t-1}\exp(\lambda_{t-1} r_t - \lambda_{t-1}^2/2)$
  and the EMA plug-in vs formal supermartingale distinction, and `EProcessState`
  runs predictable Gaussian GRAPA (`adaptive_lambda = true` by default in
  `EProcessConfig`), pinned by `budget_controller_grapa_adapts_lambda`,
  `lambda_is_predictable`, `lambda_stays_within_bounds`, and
  `proptest_e_value_is_supermartingale_under_null`.

V69 is the only claim found so far that misdirected **agents** rather than
users. AGENTS.md said in three places that cross-component integration tests
live in the repository-root `tests/` directory. That directory holds fixtures,
baselines and captured artifacts; it contains no `.rs` files, and could not run
them if it did, because the root `Cargo.toml` is a virtual manifest with no
`[package]` and cargo never builds a test target there. The 292 integration
test files all live in each crate's own `tests/`.

V70 "mandatory gates green" stays **pending-code**, with three of its four gates
verified on 2026-09-19 and the fourth qualified rather than claimed:

- `cargo check --workspace --all-targets` — clean
- `cargo clippy --workspace --all-targets -- -D warnings` — clean
- `cargo fmt --check` — clean
- `cargo test --workspace` — 4,295 tests passed across 38 suites, and
  `perf_catalog_lookup_latency` failed. It passes in isolation and asserts a
  2us wall-clock average on a shared, contended box, so it is a flake rather
  than a regression (`bd-lbugy`). A gate that fails under the project's normal
  multi-agent load is not a gate, so the row does not go proven on "it passed
  when I re-ran it".

  **Fixed 2026-09-19 (`bd-lbugy`).** The three wall-clock budgets in
  `i18n_e2e.rs` no longer assert on elapsed time. `perf_catalog_lookup_latency`
  now compares lookup cost on catalogs that differ only in key count (0 vs
  5,000 filler keys per locale), alternating rounds and taking the fastest of
  each, and fails only if the ratio exceeds 8x — a machine-independent test of
  the property the budget was standing in for, namely that a lookup is a hash
  probe and not a scan. Measured on an rch worker under load: 973ns/op small
  vs 958ns/op large, a ratio of 0.98 against a bound of 8.0, where the old 2us
  budget had only 2x headroom over the same 973ns. The plural-categorization
  and coverage-report budgets were dropped to measurement-only: both are still
  logged to JSONL, but neither has a scale-invariant property to assert.
  V70 now tracks `bd-g00-root-epic-ewths.6.37` (a full 6/6 native DSR quality
  receipt under `frankentui-full-gates`, after `18a89454` fixed the 5
  `process_subscription` race failures and `.6.39` tracks the remaining
  load-sensitive wall-clock assertions).

Retracted: C36 and V19 (the SOS barrier coefficients were claimed to be
SDP-solved by a script that does not exist; the source header says they were
hand-chosen).

Most C-row retractions on 2026-09-19 are the same shape: the API named in the
claim no longer exists, the README was corrected to the API that does, **and
that corrected form is now compiled and byte-matched by `readme_snippets`**. So
the retraction cites a test rather than a date — `Layout::horizontal` became
`Flex::horizontal`, `frame.link_registry().register(url)` became
`frame.register_link(url)`, `Stylesheet`/`register`/`get().unwrap_or_default()`
became `StyleSheet`/`define`/`get_or_default`. A `manual:` proof expires in 90
days; a snippet test does not.

Historical WORKING labels below are not current test results.

Run `python3 -B scripts/check_readme_claims.py --schema-check` to validate
the nine-column table, IDs, enums, anchors, proof syntax and dates. Run
`python3 -B scripts/check_readme_claims.py --self-test` for in-memory malformed
fixture checks. Neither command executes proofs or establishes extracted coverage.

`--proof-refs` (also in `make claims`) checks that every `test:` proof names a
`fn` that exists under `crates/`, and every `path:` proof names a file that
exists. **This validates the citation, not the claim** — a real test can still
pin the wrong thing. It exists because on 2026-09-19 three rows cited tests that
did not exist: `history_records_on_enter`, `render_plasma_frame_deterministic`
and `russian_rules`, each a near-miss for a real test, written from memory
rather than looked up. A fabricated proof is worse than the `bead:` placeholder
it replaces, because it reads as settled.
Run `python3 -B scripts/check_readme_claims.py --check` (also wired into
`make claims`) to run the full `.5.3` gate: schema validation, `PROOF_GRAMMAR`
sync, `test:`/`path:`/`ident:`/`manual:`/`bead:` proof verification, owner bead
verification against `.beads/issues.jsonl`, `docs/claims-allowlist.txt`
validation, experimental section enforcement, and the >= 60% `proven` threshold
(currently 109/167 = 65.3% `proven`).

## Claims

| id | claim | location | kind | decision | owner | proof | status | last_verified |
|---|---|---|---|---|---|---|---|---|
| C01 | `frame.render_widget(w, area)`, `frame.render_stateful_widget(..)`, `frame.area()` | README.md :: `frame.render_widget(w, area)`, `frame.render_stateful_widget(..)`, `frame.area()` | api | CODE | bd-g00-root-epic-ewths.23.17 | test:ftui::readme_snippets::readme_model_snippets_match | proven | 2026-09-19 |
| C02 | `Layout::horizontal([Constraint::Percentage(30), ..]).split(frame.area())` | README.md :: `Layout::horizontal([Constraint::Percentage(30), ..]).split(frame.area())` | api | CODE | bd-g00-root-epic-ewths.23.17 | test:ftui::readme_snippets::readme_model_snippets_match | retracted | 2026-09-19 |
| C03 | `focus_manager.register("input1", FocusNode::new()); set_next(..)` | README.md :: `focus_manager.register("input1", FocusNode::new()); set_next(..)` | api | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui::readme_snippets::readme_focus_graph_snippet | retracted | 2026-09-19 |
| C04 | `modal_stack.push(ConfirmDialog::new("Delete file?"))` | README.md :: `modal_stack.push(ConfirmDialog::new("Delete file?"))` | api | DOC | bd-g00-root-epic-ewths.5.5 | ident:pub trait StackModal: Send; ident:pub struct ModalStack | retracted | 2026-09-19 |
| C05 | `frame.link_registry().register(url)`; `cell.link_id = id` | README.md :: `frame.link_registry().register(url)`; `cell.link_id = id` | api | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui::readme_snippets::readme_hyperlink_snippet | retracted | 2026-09-19 |
| C06 | Cell layout content 4 + fg 4 + bg 4 + attrs 2 + link 2; `GraphemeId` width bits [31:25], 16M slots, width 0-127 | README.md :: Cell layout content 4 + fg 4 + bg 4 + attrs 2 + link 2; `GraphemeId` width bits [31:25], 16M slots, width 0-127 | api | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui-render::cell::cell_is_16_bytes; ident:pub const LINK_ID_MAX: u32 = 0x00FF_FFFF | retracted | 2026-09-19 |
| C07 | `TimeTravel::new(); record(frame); seek(i); current()` | README.md :: `TimeTravel::new(); record(frame); seek(i); current()` | api | DOC+quarantine | bd-g00-root-epic-ewths.5.5 | test:ftui::readme_snippets::readme_time_travel_snippet | retracted | 2026-09-19 |
| C08 | `Stylesheet::new(); sheet.register(..); sheet.get(..).unwrap_or_default()` | README.md :: `Stylesheet::new(); sheet.register(..); sheet.get(..).unwrap_or_default()` | api | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui::readme_snippets::readme_stylesheet_snippet | retracted | 2026-09-19 |
| C09 | `TableTheme::modern().with_stripe_period(2).with_header_style(..).with_selection_style(..)` | README.md :: `TableTheme::modern().with_stripe_period(2).with_header_style(..).with_selection_style(..)` | api | CODE | bd-g00-root-epic-ewths.23.13 | test:ftui::readme_snippets::readme_table_theme_snippet | retracted | 2026-09-19 |
| C10 | 9 border styles | README.md :: 9 border styles | api | DOC | bd-g00-root-epic-ewths.23.11 | test:ftui-widgets::borders::tests::border_type_variant_count_matches_readme | retracted | 2026-09-19 |
| C11 | `Cmd::perform(future, mapper)` | README.md :: `Cmd::perform(future, mapper)` | api | DOC | bd-g00-root-epic-ewths.5.5 | manual:2026-09-19:CrimsonElk | retracted | 2026-09-19 |
| C12 | `Cmd::SetClipboard/GetClipboard` | README.md :: `Cmd::SetClipboard/GetClipboard` | api | CODE | bd-g00-root-epic-ewths.21 | test:ftui-runtime::program::clipboard_commands_reach_writer_and_reply_reaches_model_once; path:tests/e2e/scripts/test_clipboard_osc52.sh | proven | 2026-10-14 |
| C13 | `tick_every`, `file_watcher` | README.md :: `tick_every`, `file_watcher` | api | CODE | bd-g00-root-epic-ewths.22 | test:ftui::readme_snippets::readme_model_snippets_match | proven | 2026-09-19 |
| C14 | `frame.checksum()`, `MacroPlayer::next() -> (event, delay)`, `simulator.send_event` | README.md :: `frame.checksum()`, `MacroPlayer::next() -> (event, delay)`, `simulator.send_event` | api | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui::readme_snippets::readme_simulator_snippet | retracted | 2026-09-19 |
| C15 | `PersistenceConfig::new().with_auto_save(true).with_backend(FileBackend::new(..))`, `MemoryBackend` | README.md :: `PersistenceConfig::new().with_auto_save(true).with_backend(FileBackend::new(..))`, `MemoryBackend` | api | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui::readme_snippets::readme_persistence_snippet | retracted | 2026-09-19 |
| C16 | `field_lens!` macro | README.md :: `field_lens!` macro | api | DOC+quarantine | bd-g00-root-epic-ewths.5.5 | test:ftui::readme_snippets::readme_lens_snippet | retracted | 2026-09-19 |
| C17 | `slo.yaml` with `objectives / budget_us / window_seconds / error_budget_pct` | README.md :: `slo.yaml` with `objectives / budget_us / window_seconds / error_budget_pct` | api | DOC+quarantine | bd-g00-root-epic-ewths.5.5 | test:ftui-runtime::slo_yaml_validation::readme_slo_yaml_example_parses | retracted | 2026-09-19 |
| C18 | Evidence events `resize_decision`, `conformal_gate`, `degradation_event`, `queue_select`, `voi_sample` | README.md :: Evidence events `resize_decision`, `conformal_gate`, `degradation_event`, `queue_select`, `voi_sample` | api | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui-runtime::telemetry_schema::tests::schema_events_match_constants | retracted | 2026-09-19 |
| C19 | Degradation ladder Full, SimpleBorders, NoColors, TextOnly | README.md :: Degradation ladder Full, SimpleBorders, NoColors, TextOnly | api | DOC | bd-g00-root-epic-ewths.5.5 | ident:pub enum DegradationLevel; manual:2026-09-19:CrimsonElk | retracted | 2026-09-19 |
| C20 | Editor: undo coalescing, paragraph movement | README.md :: Editor: undo coalescing, paragraph movement | api | CODE | bd-g00-root-epic-ewths.21 | test:ftui-text::editor::tests::undo_groups_virtual_idle_boundary_and_clock_reset; test:ftui-text::editor::tests::undo_groups_roundtrip_and_accounting; test:ftui-text::cursor::tests::paragraph_moves_over_mixed_blank_lines | proven | 2026-09-19 |
| C21 | Input "history"; Textarea "syntax hooks"; Progress "indeterminate"; JsonView "collapse/expand"; Sparkline "min/max markers" | README.md :: Input "history"; Textarea "syntax hooks"; Progress "indeterminate"; JsonView "collapse/expand"; Sparkline "min/max markers" | api | CODE | bd-g00-root-epic-ewths.23.1 | test:ftui-widgets::input::history_dedups_consecutive; test:ftui-widgets::progress::progress_indeterminate_phase0_40x1; test:ftui-widgets::sparkline::min_marker_placed_at_first_min | proven | 2026-09-19 |
| C22 | "Plus" widget names `Cached`, `DragHandle`, `Inspector`, `NotificationQueue`, `ValidationError` | README.md :: "Plus" widget names `Cached`, `DragHandle`, `Inspector`, `NotificationQueue`, `ValidationError` | api | DOC | bd-g00-root-epic-ewths.5.5 | ident:pub struct CachedWidget; ident:pub trait Draggable; ident:pub struct InspectorOverlay; ident:pub struct ValidationErrorDisplay | retracted | 2026-09-19 |
| C23 | 46 screens, 11 categories, screens `3d_data` and `quake` | README.md :: 46 screens, 11 categories, screens `3d_data` and `quake` | api | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui-demo-showcase::app::tests::all_screens_count | retracted | 2026-09-19 |
| C24 | VFX list credited to ftui-extras | README.md :: VFX list credited to ftui-extras | api | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui-extras::proptest_sampling_invariants::plasma_deterministic | retracted | 2026-09-19 |
| C25 | Command palette BF word-boundary about 2.0, position proportional to 1/pos, length proportional to 1/len | README.md :: Command palette BF word-boundary about 2.0, position proportional to 1/pos, length proportional to 1/len | api | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui-widgets::command_palette::scorer::tests::tag_match_boosts_score; test:ftui-widgets::command_palette::scorer::tests::evidence_description_word_boundary_count_display | proven | 2026-09-19 |
| C26 | i18n: number/date formatting, LTR/RTL via ftui-text bidi, demo in EN/FR/DE/JA/AR | README.md :: i18n: number/date formatting, LTR/RTL via ftui-text bidi, demo in EN/FR/DE/JA/AR | api | CODE | bd-g00-root-epic-ewths.34 | test:ftui-demo-showcase::tests::i18n_e2e::formatting_numbers_all_seven_locales; test:ftui-widgets::paragraph::tests::paragraph_rtl_visual_order_matches_unicode_bidi | proven | 2026-09-19 |
| C27 | Benchmarks `diff/identical_100x50 1.2 µs`, `sparse 8.3 µs`, `dense 45 µs` | README.md :: Benchmarks `diff/identical_100x50 1.2 µs`, `sparse 8.3 µs`, `dense 45 µs` | api | regenerate | bd-g00-root-epic-ewths.48.4 | test:ftui::readme_snippets::readme_benchmark_suite_matches_paired_jsonl; path:docs/perf/certified_vs_dirty_scan_2026-10-14.jsonl | retracted | 2026-10-14 |
| C28 | `prop_diff_soundness`, `counterexample_dirty_soundness` | README.md :: `prop_diff_soundness`, `counterexample_dirty_soundness` | api | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui-render::buffer::set_marks_row_dirty; test:ftui-render::proptest_diff_invariants::no_false_negative_changes | retracted | 2026-09-19 |
| C29 | Architecture diagram "TerminalSession (crossterm)" (README and AGENTS.md) | README.md :: Architecture diagram "TerminalSession (crossterm)" (README and AGENTS.md) | api | DOC | bd-g00-root-epic-ewths.5.10 | test:ftui::default_backend::default_features_select_a_terminal_backend | proven | 2026-10-13 |
| C30 | "Hybrid" inline strategy is default with runtime DECSTBM-reliability fallback | README.md :: "Hybrid" inline strategy is default with runtime DECSTBM-reliability fallback | api | CODE | bd-g00-root-epic-ewths.4.3 | test:ftui-core::inline_mode::tests::strategy_selection_uses_hybrid_without_sync | retracted | 2026-09-19 |
| C31 | 80+ widgets | README.md :: 80+ widgets | api | DOC | bd-g00-root-epic-ewths.5.11 | cmd:python3 scripts/repo_facts.py --check; count:70 Widget/StatefulWidget impls across 55 widget types in crates/ftui-widgets/src (93 workspace-wide) | retracted | 2026-10-19 |
| C32 | 850K+ lines | README.md :: 850K+ lines | api | DOC | bd-g00-root-epic-ewths.5.5 | count:1,110,773 lines across 981 .rs files under crates/ | retracted | 2026-09-19 |
| C33 | `ftui = "0.5"`; getting-started "only ftui-core, ftui-layout, ftui-i18n are published" | README.md :: `ftui = "0.5"`; getting-started "only ftui-core, ftui-layout, ftui-i18n are published" | api | DOC | bd-g00-root-epic-ewths.1.5 | test:ftui::readme_snippets::readme_versions_match_the_workspace | retracted | 2026-09-19 |
| C34 | `FTUI_HARNESS_VIEW=dashboard cargo run -p ftui-demo-showcase`; `cargo run -p ftui-harness --example minimal` is a hello world | README.md :: `FTUI_HARNESS_VIEW=dashboard cargo run -p ftui-demo-showcase`; `cargo run -p ftui-harness --example minimal` is a hello world | api | DOC | bd-g00-root-epic-ewths.40.3 | cmd:python3 scripts/check_env_docs.py; test:ftui-demo-showcase::cli::tests::cli_screen_flag_and_env_select_screen; path:tests/e2e/scripts/test_examples.sh | retracted | 2026-10-14 |
| C35 | VOI defaults 1 / 9 / 1000 / 100 / 0.08; resize coalescing 200 / 20 ms; gesture 2 cells / 500 ms | README.md :: VOI defaults 1 / 9 / 1000 / 100 / 0.08; resize coalescing 200 / 20 ms; gesture 2 cells / 500 ms | api | DOC | bd-g00-root-epic-ewths.14.6 | test:ftui-runtime::program::inline_auto_remeasure_config_defaults; test:ftui-widgets::virtualized::tests::remeasure_policy_samples_when_voi_exceeds_cost; test:ftui-widgets::virtualized::tests::remeasure_policy_respects_min_interval | proven | 2026-10-16 |
| C36 | SOS coefficients "Auto-generated 2026-03-05 by scripts/solve_sos_barrier.py" | README.md :: SOS coefficients "Auto-generated 2026-03-05 by scripts/solve_sos_barrier.py" | api | CODE | bd-g00-root-epic-ewths.18 | ident:PROVENANCE: these constants were written by hand; test:ftui-runtime::sos_barrier::tests::verification_points_reevaluate_consistently; test:ftui-runtime::sos_barrier::proptests::proptest_monotonicity_in_budget_and_change_rate | retracted | 2026-10-16 |
| C37 | `no_flicker_proof.rs` | README.md :: `no_flicker_proof.rs` | api | DOC | bd-g00-root-epic-ewths.48.4 | test:ftui-render::no_flicker_proof::certified_and_dirty_diff_match_full_diff_and_wrap_sync_brackets; test:ftui-harness::render_no_flicker_proof::theorem1_sync_brackets_wrap_all_content | proven | 2026-10-14 |
| V01 | Inline mode with scrollback preservation and stable chrome | README.md :: Inline mode with scrollback preservation and stable chrome | status | CODE | bd-g00-root-epic-ewths.47 | test:ftui::agent_shell_sim::inline_writer_never_clears_screen_for_agent_shell_stream; test:ftui-runtime::e2e_inline_mode_scrollback::multiple_render_passes_preserve_scrollback; test:ftui-runtime::e2e_inline_mode_scrollback::first_frame_does_not_overwrite_shell_output; test:ftui-runtime::e2e_inline_mode_scrollback::inline_auto_mode_preserves_scrollback; test:ftui-runtime::e2e_inline_mode_scrollback::scrollback_intact_after_widget_removal; path:crates/ftui/examples/agent_shell.rs; path:tests/e2e/scripts/test_inline_scrollback_mux.py | proven | 2026-10-14 |
| V02 | Deterministic Buffer -> Diff -> Presenter -> ANSI | README.md :: Deterministic Buffer -> Diff -> Presenter -> ANSI | status | DOC | bd-g00-root-epic-ewths.5 | test:ftui-render::proptest_diff_invariants::presented_certified_diff_reproduces_the_target_buffer; test:ftui-render::no_flicker_proof::certified_and_dirty_diff_match_full_diff_and_wrap_sync_brackets | proven | 2026-10-14 |
| V03 | One-writer rule | README.md :: One-writer rule | status | DOC | bd-g00-root-epic-ewths.33.4 | test:ftui-runtime::program::tests::cmd_log_dispatches_to_writer_modes; test:ftui::one_writer_pty::a_recovered_task_panic_is_reported_after_the_teardown_not_over_the_ui | proven | 2026-10-14 |
| V04 | RAII cleanup even on panic | README.md :: RAII cleanup even on panic | status | DOC | bd-g00-root-epic-ewths.37 | test:ftui-core::terminal_session::tests::terminal_session_panic_cleanup_idempotent; test:ftui-core::terminal_session::tests::best_effort_cleanup_emits_kitty_pop_once; test:ftui-core::session_teardown::tests::write_emits_canonical_order; test:ftui-core::session_teardown::tests::mux_suppresses_kitty_and_focus_in_plan; test:ftui-tty::lib::tests::core_cleanup_and_tty_cleanup_produce_identical_bytes | proven | 2026-10-16 |
| V05 | Composable crates, add only what you need | README.md :: Composable crates, add only what you need | status | CODE | bd-g00-root-epic-ewths.1 | test:ftui::default_backend::default_features_select_a_terminal_backend; test:ftui::readme_snippets::readme_minimal_example_is_the_shipped_example | proven | 2026-10-14 |
| V06 | 80+ widgets | README.md :: 80+ widgets | status | CODE | bd-g00-root-epic-ewths.23 | cmd:python3 scripts/repo_facts.py --check; count:93 Widget/StatefulWidget impls across crates/*/src >= 80 (70 across 55 widget types in ftui-widgets) | proven | 2026-10-19 |
| V07 | Pane workspaces with drag/dock/snap/throw/undo | README.md :: Pane workspaces with drag/dock/snap/throw/undo | status | DOC | bd-g00-root-epic-ewths.23 | test:ftui-layout::pane::tests::magnetic_docking_preview_and_reflow_plan_are_generated; test:ftui-layout::pane::tests::pressure_sensitive_snap_prefers_fast_straight_drags; test:ftui-layout::pane::tests::inertial_throw_projects_farther_for_faster_motion; test:ftui-layout::pane::tests::interaction_timeline_supports_undo_redo_and_replay | proven | 2026-10-14 |
| V08 | Web/WASM host-driven patch backend + DOM text host (in-tree WebGPU browser renderer remains open in `.29.9`) | README.md :: Web/WASM backend, runs in browser | status | CODE | bd-g00-root-epic-ewths.29 | test:ftui-showcase-wasm::runner_core::screen_selector_reaches_model_and_preserves_invalid_selection; test:ftui-showcase-wasm::lib::tests::exports_match_contract_doc; test:ftui-web::pane_cross_host_parity::pane_cross_host_parity_corpus_reports_zero_unexplained_diffs; cmd:node --test crates/ftui-showcase-wasm/sdk/showcase-host.test.mjs | proven | 2026-12-11 |
| V09 | Bayesian diff strategy | README.md :: Bayesian diff strategy | status | DOC | bd-g00-root-epic-ewths.17 | test:ftui-runtime::terminal_writer::runtime_diff_config_default; test:ftui-render::diff_strategy::config_default_all_fields; test:ftui-render::diff_strategy::tests::diff_regime_classify_thresholds; test:ftui-runtime::terminal_writer::tests::diff_regime_transition_emitted_once_per_change; test:ftui-runtime::terminal_writer::tests::diff_decision_has_regime_field; test:ftui-render::proptest_diff_invariants::certified_diff_matches_full_diff_and_respects_span_bound | proven | 2026-10-16 |
| V10 | BOCPD resize coalescing | README.md :: BOCPD resize coalescing | status | CODE | bd-g00-root-epic-ewths.16 | test:ftui-runtime::resize_coalescer::config_default_leaves_bocpd_off_with_heuristic_fallback | proven | 2026-09-23 |
| V11 | VOI sampling for expensive ops | README.md :: VOI sampling for expensive ops | status | CODE | bd-g00-root-epic-ewths.14 | test:ftui::readme_snippets::readme_model_snippets_match; test:ftui-runtime::voi_sampling::tests::exact_fraction_oracle_and_inline_auto_default_bound; test:ftui-runtime::voi_sampling::tests::adaptive_voi_sampling_eprocess_null_and_alternative_power_with_ci; test:ftui-runtime::program::tests::virtualized_list_remeasure_request_emits_voi_sample_evidence; test:ftui-widgets::virtualized::tests::remeasure_policy_samples_when_voi_exceeds_cost; test:ftui-widgets::virtualized::tests::remeasure_policy_respects_min_interval | proven | 2026-10-16 |
| V12 | E-process / GRAPA anytime-valid monitors | README.md :: E-process / GRAPA anytime-valid monitors | status | CODE | bd-g00-root-epic-ewths.17 | test:ftui-render::budget::eprocess_grows_under_overload; test:ftui-render::budget::budget_controller_grapa_adapts_lambda; test:ftui-render::budget::lambda_is_predictable; test:ftui-render::budget::lambda_stays_within_bounds; test:ftui-render::budget::proptest_e_value_is_supermartingale_under_null; test:ftui-runtime::conformal_alert::tests::adaptive_lambda_matches_subgaussian_log_wealth_gradient; test:ftui-runtime::conformal_alert::tests::adaptive_eprocess_is_supermartingale_under_gaussian_null_with_ci; path:docs/perf/controllers_merge_2026-09.md | proven | 2026-10-16 |
| V13 | Conformal frame-time gating (Mondrian) | README.md :: Conformal frame-time gating (Mondrian) | status | CODE | bd-g00-root-epic-ewths.15 | test:ftui-runtime::conformal_predictor::default_config_matches_the_documented_values; test:ftui-runtime::conformal_predictor::tests::property_tests::proptest_coverage_at_least_one_minus_alpha_on_stationary_residuals; test:ftui-runtime::program::tests::headless_program_warms_up_then_degrades_then_recovers; path:docs/perf/conformal_default_2026-09.md | proven | 2026-10-16 |
| V14 | Multi-stage conformal monitors | README.md :: Multi-stage conformal monitors | status | DOC | bd-g00-root-epic-ewths.15 | cmd:python3 scripts/check_readme_claims.py --experimental-check; manual:2026-09-19:CrimsonElk | retracted | 2026-09-19 |
| V15 | CUSUM allocation + hover | README.md :: CUSUM allocation + hover | status | CODE | bd-g00-root-epic-ewths.17 | test:ftui-render::frame_guardrails::guardrails_detect_allocation_drift; test:ftui-render::frame_guardrails::leak_detector_reset_after_trim_suppresses_false_alert; test:ftui-render::frame_guardrails::guardrail_snapshot_jsonl_has_leak_fields; test:ftui-render::frame_guardrails::proptest_no_leak_alert_on_stationary_series; test:ftui-core::hover_stabilizer::default_config_values | proven | 2026-10-16 |
| V16 | Alpha-investing FDR across monitors | README.md :: Alpha-investing FDR across monitors | status | CODE | bd-g00-root-epic-ewths.11 | cmd:python3 scripts/check_readme_claims.py --experimental-check; test:ftui-runtime::alpha_investing::tests::null_mfdr_and_expected_false_discoveries_with_confidence_interval; test:ftui-runtime::alpha_investing::tests::mixed_null_and_alternative_tracks_true_fdp_vs_raw_discovery_rate | retracted | 2026-10-16 |
| V17 | Flake detector for E2E timing | README.md :: Flake detector for E2E timing | status | CODE | bd-g00-root-epic-ewths.11 | cmd:python3 scripts/check_readme_claims.py --experimental-check | retracted | 2026-09-19 |
| V18 | Rough-path signatures | README.md :: Rough-path signatures | status | DOC | bd-g00-root-epic-ewths.11 | cmd:python3 scripts/check_readme_claims.py --experimental-check; test:ftui-runtime::rough_path::tests::single_segment_closed_form_matches_tensor_exponential; test:ftui-runtime::rough_path::tests::two_dim_depth3_l_shaped_path_and_levy_area; test:ftui-runtime::rough_path::tests::chens_identity_concatenation_matches_single_pass; test:ftui-runtime::rough_path::tests::tree_like_retracing_cancels_signature; test:ftui-runtime::rough_path::tests::proptest_reparametrization_invariance_under_subdivision | retracted | 2026-10-16 |
| V19 | SOS barrier certificates (SDP-solved) | README.md :: SOS barrier certificates (SDP-solved) | status | CODE | bd-g00-root-epic-ewths.18 | ident:PROVENANCE: these constants were written by hand; test:ftui-runtime::sos_barrier::tests::verification_points_reevaluate_consistently; test:ftui-runtime::sos_barrier::proptests::proptest_monotonicity_in_budget_and_change_rate | retracted | 2026-10-16 |
| V20 | S3-FIFO cache for caps + width | README.md :: S3-FIFO cache for caps + width | status | CODE | bd-g00-root-epic-ewths.12 | test:ftui-core::s3_fifo::scan_resistance | retracted | 2026-09-19 |
| V21 | W-TinyLFU width cache + PAC-Bayes CMS | README.md :: W-TinyLFU width cache + PAC-Bayes CMS | status | CODE | bd-g00-root-epic-ewths.12 | path:docs/perf/text_width_cache_2026-09-02.md; test:ftui-runtime::countmin_sketch::tests::never_underestimates; test:ftui-runtime::countmin_sketch::proptests::proptest_cms_never_underestimates_and_respects_bound; test:ftui-runtime::timeline_aggregator::tests::regime_shift_at_event_250_detected_within_500_events; test:ftui-demo-showcase::screen_snapshots::action_timeline_aggregate_pane_120x40 | retracted | 2026-10-16 |
| V22 | Flat combining | README.md :: Flat combining | status | DOC | bd-g00-root-epic-ewths.11 | cmd:python3 scripts/check_readme_claims.py --experimental-check; manual:2026-09-19:CrimsonElk | retracted | 2026-09-19 |
| V23 | Bidirectional lenses `field_lens!` | README.md :: Bidirectional lenses `field_lens!` | status | DOC | bd-g00-root-epic-ewths.11 | cmd:python3 scripts/check_readme_claims.py --experimental-check; manual:2026-09-19:CrimsonElk | retracted | 2026-09-19 |
| V24 | IVM DAG | README.md :: IVM DAG | status | DOC | bd-lksq7 | ident:There is no propagation engine; test:ftui-runtime::ivm::tests::module_doc_scopes_ivm_to_delta_algebra_and_dag_only | retracted | 2026-10-20 |
| V25 | SLO schema + safe mode | README.md :: SLO schema + safe mode | status | DOC | bd-g00-root-epic-ewths.11 | cmd:python3 scripts/check_readme_claims.py --experimental-check; manual:2026-09-19:CrimsonElk | retracted | 2026-09-19 |
| V26 | State persistence | README.md :: State persistence | status | DOC | bd-g00-root-epic-ewths.35 | test:ftui::readme_snippets::readme_persistence_snippet; test:ftui-runtime::state_persistence::tests::registry_flush_drops_cache_lock_before_backend_save | proven | 2026-10-14 |
| V27 | Input macro record/playback | README.md :: Input macro record/playback | status | DOC | bd-g00-root-epic-ewths.35 | test:ftui::readme_snippets::readme_simulator_snippet; test:ftui-runtime::input_macro::tests::deterministic_replay | proven | 2026-10-14 |
| V28 | Headless simulator | README.md :: Headless simulator | status | DOC | bd-g00-root-epic-ewths.35 | test:ftui::readme_snippets::readme_simulator_snippet; test:ftui-runtime::simulator::tests::deterministic_frame_content_across_runs | proven | 2026-10-14 |
| V29 | Frame arena in hot path | README.md :: Frame arena in hot path | status | CODE | bd-g00-root-epic-ewths.31 | test:ftui-render::arena::tests::reset_does_not_run_drop_glue_for_allocated_values; test:ftui-text::wrap::tests::wrap_in_equals_wrap_owned; test:ftui-layout::lib::tests::flex_split_in_equals_split; path:docs/perf/alloc_report_2026-10-19.json | proven | 2026-10-19 |
| V30 | Grapheme pool with width bits | README.md :: Grapheme pool with width bits | status | DOC | bd-g00-root-epic-ewths.5 | test:ftui-render::cell::tests::grapheme_id_encoding_roundtrip; test:ftui-render::cell::tests::grapheme_id_width_isolated_from_slot | proven | 2026-10-14 |
| V31 | Synchronized output every frame | README.md :: Synchronized output every frame | status | DOC | bd-g00-root-epic-ewths.4 | test:ftui-demo-showcase::capability_sim_e2e::degradation_sync_output_disabled_in_all_muxes | retracted | 2026-09-19 |
| V32 | Elm architecture Model/Cmd/Subscriptions | README.md :: Elm architecture Model/Cmd/Subscriptions | status | DOC | bd-g00-root-epic-ewths.1 | test:ftui::readme_snippets::readme_model_snippets_match; test:ftui-runtime::program::cmd_sequence_executes_in_order | proven | 2026-10-14 |
| V33 | Zero unsafe | README.md :: Zero unsafe | status | DOC | bd-g00-root-epic-ewths.5 | count:19 unconditional #![forbid(unsafe_code)] + 1 #![cfg_attr(not(test), forbid(unsafe_code))] in ftui-core = 20 of 20 crate roots | proven | 2026-12-10 |
| V34 | Formal proof sketches Theorems 1-4 | README.md :: Formal proof sketches Theorems 1-4 | status | DOC | bd-g00-root-epic-ewths.5 | test:ftui-render::no_flicker_proof::certified_and_dirty_diff_match_full_diff_and_wrap_sync_brackets; test:ftui-render::buffer::set_marks_row_dirty | proven | 2026-12-10 |
| V35 | Property tests, snapshots, benches | README.md :: Property tests, snapshots, benches | status | DOC | bd-g00-root-epic-ewths.31 | test:ftui::readme_snippets::readme_benchmark_suite_matches_paired_jsonl; test:ftui-render::proptest_diff_invariants::no_false_negative_changes; cmd:python3 scripts/render_perf_readme.py --check; path:docs/perf/baseline_2026-10-19.md; path:docs/perf/regression_report_2026-10-19.jsonl | proven | 2026-10-19 |
| V36 | Resize coalescing regimes | README.md :: Resize coalescing regimes | status | DOC | bd-g00-root-epic-ewths.16 | test:ftui-runtime::resize_coalescer::tests::steady_regime_delay_is_16ms_and_burst_is_40ms; test:ftui-runtime::bocpd::tests::default_config_matches_readme_constants | proven | 2026-09-19 |
| V37 | Budget degradation PID | README.md :: Budget degradation PID | status | DOC | bd-g00-root-epic-ewths.5 | test:ftui-render::budget::controller_degrades_under_sustained_overload; test:ftui-render::budget::degrade_respecting_floor_honors_controller_floor_and_syncs_level; test:ftui-runtime::program::tests::headless_calibrated_conformal_risk_gate_respects_degradation_floor | proven | 2026-10-14 |
| V38 | Input fairness guard | README.md :: Input fairness guard | status | DOC | bd-g00-root-epic-ewths.17 | test:ftui-runtime::input_fairness::default_fairness_threshold_is_above_two_class_floor; test:ftui-runtime::program::tests::headless_input_event_starvation_defers_resize_coalescer_then_applies_next_cycle | proven | 2026-10-14 |
| V39 | Table theming engine | README.md :: Table theming engine | status | CODE | bd-g00-root-epic-ewths.23 | test:ftui::readme_snippets::readme_table_theme_snippet; test:ftui-widgets::table::tests::theme_column_gap_controls_column_spacing_unless_overridden; test:ftui-widgets::table::tests::theme_padding_insets_cells_and_expands_intrinsic_widths; test:ftui-extras::markdown::tests::markdown_table_respects_table_theme_padding | proven | 2026-10-14 |
| V40 | Stylesheet | README.md :: Stylesheet | status | CODE | bd-g00-root-epic-ewths.23 | test:ftui::readme_snippets::readme_stylesheet_snippet | proven | 2026-09-19 |
| V41 | Widget composition helpers `render_widget`, `Layout` | README.md :: Widget composition helpers `render_widget`, `Layout` | status | CODE | bd-g00-root-epic-ewths.23 | test:ftui::readme_snippets::readme_model_snippets_match | retracted | 2026-09-19 |
| V42 | Hyperlinks | README.md :: Hyperlinks | status | DOC | bd-g00-root-epic-ewths.5 | test:ftui::readme_snippets::readme_hyperlink_snippet; test:ftui-render::link_registry::tests::register_get_roundtrip | proven | 2026-10-14 |
| V43 | Focus management | README.md :: Focus management | status | DOC | bd-g00-root-epic-ewths.5 | test:ftui::readme_snippets::readme_focus_graph_snippet | proven | 2026-10-14 |
| V44 | Modal system | README.md :: Modal system | status | DOC | bd-g00-root-epic-ewths.5 | test:ftui-widgets::modal::stack::tests::backdrop_click_closes_top_modal | proven | 2026-10-14 |
| V45 | Time-travel debugging | README.md :: Time-travel debugging | status | CODE | bd-g00-root-epic-ewths.11 | test:ftui::readme_snippets::readme_time_travel_snippet | proven | 2026-09-19 |
| V46 | Accessibility tree, live regions | README.md :: Accessibility tree, live regions | status | CODE | bd-g00-root-epic-ewths.13 | test:ftui::readme_snippets::readme_accessibility_snippets | proven | 2026-09-19 |
| V47 | i18n formatting/bidi/5 languages | README.md :: i18n formatting/bidi/5 languages | status | CODE | bd-g00-root-epic-ewths.34 | test:ftui-demo-showcase::tests::i18n_e2e::formatting_numbers_all_seven_locales; test:ftui-demo-showcase::screens::i18n_demo::tests::locales_list_has_seven_languages | proven | 2026-09-19 |
| V48 | Queueing scheduler SRPT/Smith/aging | README.md :: Queueing scheduler SRPT/Smith/aging | status | CODE | bd-g00-root-epic-ewths.30 | path:docs/perf/effect_backend_2026-10-19.md; test:ftui-runtime::program::tests::structured_and_legacy_lanes_keep_default_backend; test:ftui-runtime::queueing_scheduler::tests::starvation_guard_triggers_after_threshold | proven | 2026-10-19 |
| V49 | Inline strategies A/B/C auto-selected | README.md :: Inline strategies A/B/C auto-selected | status | DOC | bd-g00-root-epic-ewths.47 | test:ftui-core::inline_mode::tests::strategy_selection_uses_hybrid_without_sync; test:ftui-runtime::e2e_inline_mode_scrollback::overlay_transport_delivers_random_interleavings | proven | 2026-10-14 |
| V50 | Color system profiles + WCAG | README.md :: Color system profiles + WCAG | status | DOC | bd-g00-root-epic-ewths.5 | test:ftui::readme_snippets::readme_contrast_ratio_snippet; test:ftui-style::color::tests::sequential_downgrade_truecolor_to_mono; test:ftui-style::color::tests::meets_wcag_aa_black_white | proven | 2026-10-14 |
| V51 | Evidence sink categories | README.md :: Evidence sink categories | status | CODE | bd-g00-root-epic-ewths.26 | test:ftui::readme_snippets::readme_model_snippets_match | proven | 2026-09-19 |
| V52 | Runtime lanes + rollout + shadow-run | README.md :: Runtime lanes + rollout + shadow-run | status | CODE | bd-g00-root-epic-ewths.30 | test:ftui::readme_snippets::readme_runtime_lanes_snippet; test:ftui::readme_snippets::readme_shadow_run_snippet; test:ftui::readme_snippets::readme_rollout_scorecard_snippet; test:ftui-runtime::program::tests::shadow_policy_writes_shadow_frame_evidence; test:ftui-harness::shadow_run::tests::compare_recorded_matches_identical_runs; test:ftui-harness::shadow_run::tests::compare_lanes_spawned_vs_effect_queue_matches_and_runs_effects_once; test:ftui-harness::rollout_drills::shadow_compare_of_two_recorded_runs_matches | proven | 2026-10-19 |
| V53 | Effect queue telemetry + backpressure | README.md :: Effect queue telemetry + backpressure | status | DOC | bd-g00-root-epic-ewths.50.1 | test:ftui::readme_snippets::readme_queue_telemetry_snippet; test:ftui-runtime::program::tests::spawned_executor_enforces_max_queue_depth_and_counts_drops | proven | 2026-10-14 |
| V54 | Telemetry schema targets | README.md :: Telemetry schema targets | status | CODE | bd-g00-root-epic-ewths.26 | test:ftui-runtime::telemetry_schema::schema_events_match_constants | proven | 2026-09-19 |
| V55 | E-graph layout optimizer before solver | README.md :: E-graph layout optimizer before solver | status | CODE | bd-g00-root-epic-ewths.11 | path:docs/perf/egraph_vs_flex_2026-09-18.md | retracted | 2026-09-19 |
| V56 | Rope text engine | README.md :: Rope text engine | status | DOC | bd-g00-root-epic-ewths.5 | test:ftui-text::rope::tests::insert_remove_roundtrip; test:ftui-text::rope::tests::char_byte_roundtrip | proven | 2026-10-14 |
| V57 | Editor core features | README.md :: Editor core features | status | CODE | bd-g00-root-epic-ewths.21 | test:ftui-text::editor::undo_groups_virtual_idle_boundary_and_clock_reset; test:ftui-text::editor::paragraph_selection_preserves_anchor_and_exact_text | proven | 2026-09-19 |
| V58 | Degradation cascade module | README.md :: Degradation cascade module | status | CODE | bd-g00-root-epic-ewths.17 | cmd:python3 scripts/check_readme_claims.py --experimental-check | retracted | 2026-09-19 |
| V59 | Cost models (cache / M-G-1 / batching) | README.md :: Cost models (cache / M-G-1 / batching) | status | DOC | bd-g00-root-epic-ewths.11 | cmd:python3 scripts/check_readme_claims.py --experimental-check; manual:2026-09-19:CrimsonElk | retracted | 2026-09-19 |
| V60 | Gesture recognizer | README.md :: Gesture recognizer | status | CODE | bd-g00-root-epic-ewths.24 | test:ftui-core::gesture::default_config_values; test:ftui-runtime::program::tests::long_press_fires_without_a_tick_rate | proven | 2026-10-14 |
| V61 | Input parser (CSI/SS3/DCS/OSC/APC, kitty, paste, mouse) | README.md :: Input parser (CSI/SS3/DCS/OSC/APC, kitty, paste, mouse) | status | CODE | bd-g00-root-epic-ewths.27 | test:ftui-core::input_parser::tests::dcs_payload_captured_up_to_cap; test:ftui-core::input_parser::tests::dcs_overlong_truncated_not_dropped_keys_after_st; test:ftui-core::input_parser::tests::apc_default_stays_alt_key; test:ftui-core::input_parser::tests::apc_capture_opt_in; test:ftui-core::input_parser::tests::sgr_pixel_mouse_converts_to_cells; test:ftui-core::input_parser::tests::xtwinops_cell_size_reply_parsed; test:ftui-core::terminal_session::tests::mouse_enable_pixel_opt_in_orders_1006_before_1016; test:ftui-runtime::program::tests::headless_program_terminal_response_intercepted_unless_opted_in; path:tests/e2e/scripts/test_mouse_sgr.sh | proven | 2026-10-16 |
| V62 | Keybinding system | README.md :: Keybinding system | status | CODE | bd-g00-root-epic-ewths.20 | test:ftui::readme_snippets::readme_keybinding_snippet; test:ftui-core::keybinding::keymap_tests::chord_completes_within_timeout; test:ftui-core::keybinding::keymap_tests::widget_beats_mode_beats_global; test:ftui-core::keybinding::keymap_tests::active_context_beats_contextless_even_at_lower_priority; test:ftui-core::keybinding::keymap_tests::conflicts_reports_shadowed_prefix_and_duplicate; test:ftui-core::keybinding::keymap_tests::keymap_round_trips_through_toml_and_json; test:ftui-core::keybinding::keymap_tests::spec_defaults_match_code; test:ftui-demo-showcase::screens::log_search::tests::g_g_scrolls_to_top_single_g_does_not; test:ftui-demo-showcase::screens::advanced_text_editor::tests::ctrl_x_ctrl_s_sets_saved_status; path:tests/e2e/scripts/test_keybinding_chords.sh | proven | 2026-10-16 |
| V63 | Animation system | README.md :: Animation system | status | DOC | bd-g00-root-epic-ewths.5 | test:ftui-core::animation::spring::tests::tick_at_rest_records_at_rest_true; test:ftui-core::animation::stagger::tests::linear_equal_spacing; test:ftui-core::animation_test::pulse_phase_wraps_properly | proven | 2026-10-14 |
| V64 | Bayesian capability detection | README.md :: Bayesian capability detection | status | CODE | bd-g00-root-epic-ewths.19 | test:ftui-core::caps_probe::weights_are_unchanged | proven | 2026-09-18 |
| V65 | 46 demo screens, gallery table | README.md :: 46 demo screens, gallery table | status | DOC | bd-g00-root-epic-ewths.5 | test:ftui-demo-showcase::app::tests::all_screens_count | retracted | 2026-09-19 |
| V66 | crates.io: all 17 libraries | README.md :: crates.io: all 17 libraries | status | DOC | bd-g00-root-epic-ewths.1 | count:20 crates minus 3 publish=false = 17 library crates; path:CHANGELOG.md | proven | 2026-09-19 |
| V67 | Windows support | README.md :: Windows support | status | CODE | bd-g00-root-epic-ewths.36 | bead:bd-g00-root-epic-ewths.36 | pending-code | - |
| V68 | doctor_frankentui verification stack | README.md :: doctor_frankentui verification stack | status | CODE | bd-g00-root-epic-ewths.28 | test:doctor_frankentui::lib::tests::core_module_list_matches_products_doc; test:doctor_frankentui::lib::tests::cli_core_subcommands_route; cmd:python3 scripts/check_workflows.py; path:scripts/doctor_frankentui_happy_e2e.sh; path:scripts/doctor_frankentui_failure_e2e.sh; path:scripts/doctor_frankentui_determinism_soak.sh; path:scripts/doctor_frankentui_coverage.sh; path:scripts/doctor_frankentui_validate_jsonl.py | proven | 2026-10-19 |
| V69 | Cross-component tests in workspace `tests/` | AGENTS.md :: Cross-component tests in workspace `tests/` | status | DOC | bd-g00-root-epic-ewths.8 | path:crates/ftui-runtime/tests; manual:2026-09-19:CrimsonElk | retracted | 2026-09-19 |
| V70 | Mandatory gates green (check/clippy/fmt/tests) | README.md :: Mandatory gates green (check/clippy/fmt/tests) | status | CODE | bd-g00-root-epic-ewths.6 | bead:bd-g00-root-epic-ewths.6.37 | pending-code | - |
| V71 | `master` synchronized with `main` | README.md :: `master` synchronized with `main` | status | DOC | bd-g00-root-epic-ewths.5 | cmd:test "$(git rev-parse origin/main)" = "$(git rev-parse origin/master)" | proven | 2026-09-19 |
| S01 | Bayesian Fuzzy Scoring (Command Palette) production status | README.md:847 :: Bayesian Fuzzy Scoring (Command Palette) | status | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui-widgets::command_palette::scorer::tests::tag_match_boosts_score | proven | 2026-09-19 |
| S02 | Bayesian Hint Ranking (Keybinding Hints) production status | README.md:879 :: Bayesian Hint Ranking (Keybinding Hints) | status | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui-widgets::hint_ranker::cold_start_uses_static_priority; test:ftui-widgets::hint_ranker::unit_ranking_stability; test:ftui-widgets::help::tests::help_reorders_entries_by_learned_usage; test:ftui-demo-showcase::screens::command_palette_lab::tests::help_ranker_integration_reorders_help_entries_on_shortcut_use | proven | 2026-10-14 |
| S03 | Bayesian Diff Strategy Selection production status | README.md:898 :: Bayesian Diff Strategy Selection | status | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui-runtime::terminal_writer::runtime_diff_config_default; test:ftui-render::diff_strategy::config_default_all_fields | proven | 2026-09-19 |
| S04 | Bayesian Capability Detection (Terminal Caps Probe) production status | README.md:928 :: Bayesian Capability Detection (Terminal Caps Probe) | status | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui-core::caps_probe::weights_are_unchanged | proven | 2026-09-18 |
| S05 | Dirty-Span Interval Union (Sparse Diff Scans) production status | README.md:946 :: Dirty-Span Interval Union (Sparse Diff Scans) | status | DOC | bd-g00-root-epic-ewths.48.4 | test:ftui-render::proptest_diff_invariants::certified_diff_matches_full_diff_and_respects_span_bound; test:ftui-render::no_flicker_proof::certified_and_dirty_diff_match_full_diff_and_wrap_sync_brackets | proven | 2026-10-14 |
| S06 | Summed-Area Table (Tile-Skip Diff) production status | README.md:960 :: Summed-Area Table (Tile-Skip Diff) | status | DOC | bd-g00-root-epic-ewths.48.4 | test:ftui-render::diff::row_prefilter_skips_clean_tile_rows; test:ftui-render::diff::min_cells_threshold_engages_tiles_exactly_at_12000 | proven | 2026-10-14 |
| S07 | Fenwick Tree (Prefix Sums for Virtualized Lists) production status | README.md:971 :: Fenwick Tree (Prefix Sums for Virtualized Lists) | status | DOC | bd-g00-root-epic-ewths.14.6 | test:ftui-widgets::virtualized::tests::with_variable_heights_defaults_to_fenwick_and_scrolls_in_log_time; test:ftui-widgets::virtualized::tests::virtualized_list_variable_heights_renders_by_item_height; test:ftui-widgets::virtualized::tests::offset_of_item_is_prefix_sum; test:ftui-widgets::fenwick::proptests::fenwick_prefix_matches_naive_after_random_mutations; path:docs/perf/virtualized_scroll_jump_2026-09.md | proven | 2026-10-16 |
| S08 | Bayesian Height Prediction + Conformal Bounds (Virtualized Lists) production status | README.md:983 :: Bayesian Height Prediction + Conformal Bounds (Virtualized Lists) | status | DOC | bd-g00-root-epic-ewths.14.6 | test:ftui-widgets::virtualized::tests::measure_updates_fenwick_and_predictor; test:ftui-widgets::virtualized::tests::unmeasured_rows_use_predicted_mean; test:ftui-widgets::virtualized::scroll_stability_proptests::scroll_to_index_is_stable_under_late_measurements; path:docs/perf/virtualized_scroll_jump_2026-09.md | proven | 2026-10-16 |
| S09 | BOCPD: Online Change-Point Detection production status | README.md:999 :: BOCPD: Online Change-Point Detection | status | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui-runtime::resize_coalescer::config_default_leaves_bocpd_off_with_heuristic_fallback | proven | 2026-09-23 |
| S10 | Bayes-Factor Evidence Ledger (Resize Coalescer) production status | README.md:1030 :: Bayes-Factor Evidence Ledger (Resize Coalescer) | status | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui-runtime::resize_coalescer::config_default_leaves_bocpd_off_with_heuristic_fallback | proven | 2026-09-23 |
| S11 | Value-of-Information (VOI) Sampling production status | README.md:1045 :: Value-of-Information (VOI) Sampling | status | DOC | bd-g00-root-epic-ewths.14.6 | test:ftui-runtime::program::inline_auto_remeasure_config_defaults; test:ftui-runtime::voi_sampling::tests::exact_fraction_oracle_and_inline_auto_default_bound; test:ftui-runtime::voi_sampling::tests::adaptive_voi_sampling_eprocess_null_and_alternative_power_with_ci; test:ftui-runtime::program::tests::virtualized_list_remeasure_request_emits_voi_sample_evidence; test:ftui-runtime::program::tests::inline_auto_remeasure_emits_voi_sample_evidence; test:ftui-widgets::virtualized::tests::remeasure_policy_samples_when_voi_exceeds_cost; test:ftui-widgets::virtualized::tests::remeasure_policy_respects_min_interval | proven | 2026-10-16 |
| S12 | E-Process: Anytime-Valid Testing production status | README.md:1087 :: E-Process: Anytime-Valid Testing | status | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui-render::budget::eprocess_grows_under_overload; test:ftui-render::budget::budget_controller_grapa_adapts_lambda; test:ftui-render::budget::lambda_is_predictable; test:ftui-render::budget::lambda_stays_within_bounds; test:ftui-render::budget::proptest_e_value_is_supermartingale_under_null | proven | 2026-10-16 |
| S13 | Conformal Alerting production status | README.md:1109 :: Conformal Alerting | status | DOC | bd-g00-root-epic-ewths.5.5 | cmd:python3 scripts/check_readme_claims.py --experimental-check; test:ftui-runtime::conformal_alert::tests::adaptive_lambda_matches_subgaussian_log_wealth_gradient; test:ftui-runtime::conformal_alert::tests::adaptive_eprocess_is_supermartingale_under_gaussian_null_with_ci | retracted | 2026-10-16 |
| S14 | Mondrian Conformal Frame-Time Risk Gating production status | README.md:1129 :: Mondrian Conformal Frame-Time Risk Gating | status | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui-runtime::conformal_predictor::default_config_matches_the_documented_values; test:ftui-runtime::conformal_predictor::tests::property_tests::proptest_coverage_at_least_one_minus_alpha_on_stationary_residuals; test:ftui-runtime::program::tests::headless_program_warms_up_then_degrades_then_recovers; path:docs/perf/conformal_default_2026-09.md | proven | 2026-10-16 |
| S15 | CUSUM Control Charts production status | README.md:1145 :: CUSUM Control Charts | status | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui-render::frame_guardrails::guardrails_detect_allocation_drift; test:ftui-render::frame_guardrails::proptest_no_leak_alert_on_stationary_series; test:ftui-render::frame_guardrails::guardrail_snapshot_jsonl_has_leak_fields | proven | 2026-10-16 |
| S16 | CUSUM Hover Stabilizer (Mouse Jitter) production status | README.md:1167 :: CUSUM Hover Stabilizer (Mouse Jitter) | status | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui-core::hover_stabilizer::default_config_values | proven | 2026-09-19 |
| S17 | Gesture Recognition State Machine production status | README.md:1182 :: Gesture Recognition State Machine | status | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui-core::gesture::default_config_values; test:ftui-runtime::program::tests::long_press_fires_without_a_tick_rate | proven | 2026-10-14 |
| S18 | Input Parser (3,200+ Lines) production status | README.md:1208 :: ### Input Parser | status | DOC | bd-g00-root-epic-ewths.5.11 | test:ftui-core::input_parser::tests::dcs_payload_captured_up_to_cap; cmd:python3 scripts/repo_facts.py --check | proven | 2026-10-19 |
| S19 | Keybinding System (1,900+ Lines) production status | README.md:1219 :: Keybinding System (1,900+ Lines) | status | DOC | bd-g00-root-epic-ewths.5.5 | count:crates/ftui-core/src/keybinding.rs is 3,796 lines | retracted | 2026-09-19 |
| S20 | Damped Spring Dynamics (Animation System) production status | README.md:1231 :: Damped Spring Dynamics (Animation System) | status | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui-core::animation::spring::tests::tick_at_rest_records_at_rest_true | proven | 2026-10-14 |
| S21 | Easing Curves + Stagger Distributions production status | README.md:1250 :: Easing Curves + Stagger Distributions | status | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui-core::animation::stagger::tests::linear_equal_spacing; test:ftui-core::animation_test::easing_functions_are_monotonic | proven | 2026-10-14 |
| S22 | Sine Pulse Sequences (Attention Cues) production status | README.md:1272 :: Sine Pulse Sequences (Attention Cues) | status | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui-core::animation_test::pulse_phase_wraps_properly | proven | 2026-10-14 |
| S23 | Perceived Luminance (Terminal Background Probe) production status | README.md:1282 :: Perceived Luminance (Terminal Background Probe) | status | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui::readme_snippets::readme_contrast_ratio_snippet | proven | 2026-09-19 |
| S24 | Jain's Fairness Index (Input Guard) production status | README.md:1292 :: Jain's Fairness Index (Input Guard) | status | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui-runtime::input_fairness::test_jain_index_perfect_fairness; test:ftui-runtime::input_fairness::default_fairness_threshold_is_above_two_class_floor | proven | 2026-09-19 |
| S25 | E-Graph Layout Optimizer production status | README.md:1453 :: E-Graph Layout Optimizer | status | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui-layout::egraph::tests::deterministic_across_runs; path:docs/perf/egraph_vs_flex_2026-09-18.md | proven | 2026-10-14 |
| S26 | Text Engine production status | README.md:1480 :: Text Engine | status | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui-text::rope::tests::insert_remove_roundtrip; test:ftui-text::editor::tests::undo_groups_virtual_idle_boundary_and_clock_reset; test:ftui-widgets::paragraph::tests::paragraph_rtl_visual_order_matches_unicode_bidi | proven | 2026-10-14 |
| S27 | Degradation Cascade production status | README.md:1555 :: Degradation Cascade | status | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui-runtime::program::widget_refresh_degradation_essential_only_skips_nonessential; test:ftui-render::budget::degradation_level_allows_widget_matrix; test:ftui-render::budget::budget_controller_counts_degrades_and_recoveries; test:ftui-widgets::sparkline::sparkline_skips_render_under_essential_only; test:ftui-widgets::scrollbar::scrollbar_skips_render_under_essential_only; test:ftui-widgets::badge::render_no_styling_drops_configured_style | proven | 2026-10-16 |
| S28 | Formal Cost Models production status | README.md :: Formal Cost Models | status | DOC | bd-g00-root-epic-ewths.5.5 | cmd:python3 scripts/check_readme_claims.py --experimental-check; manual:2026-09-19:CrimsonElk | retracted | 2026-09-19 |
| S29 | Flake Detection & Sequential FDR Control production status | README.md:1625 :: Flake Detection & Sequential FDR Control | status | DOC | bd-g00-root-epic-ewths.5.5 | cmd:python3 scripts/check_readme_claims.py --experimental-check; test:ftui-runtime::alpha_investing::tests::null_mfdr_and_expected_false_discoveries_with_confidence_interval; test:ftui-runtime::alpha_investing::tests::mixed_null_and_alternative_tracks_true_fdp_vs_raw_discovery_rate | retracted | 2026-10-16 |
| S30 | Rough-Path Signatures production status | README.md :: Rough-Path Signatures | status | DOC | bd-g00-root-epic-ewths.5.5 | cmd:python3 scripts/check_readme_claims.py --experimental-check; test:ftui-runtime::rough_path::tests::single_segment_closed_form_matches_tensor_exponential; test:ftui-runtime::rough_path::tests::two_dim_depth3_l_shaped_path_and_levy_area; test:ftui-runtime::rough_path::tests::chens_identity_concatenation_matches_single_pass; test:ftui-runtime::rough_path::tests::tree_like_retracing_cancels_signature; test:ftui-runtime::rough_path::tests::proptest_reparametrization_invariance_under_subdivision | retracted | 2026-10-16 |
| S31 | Incremental View Maintenance (IVM) production status | README.md :: Incremental View Maintenance (IVM) | status | DOC | bd-lksq7 | ident:There is no propagation engine; test:ftui-runtime::ivm::tests::module_doc_scopes_ivm_to_delta_algebra_and_dag_only | retracted | 2026-10-20 |
| S32 | SOS Barrier Certificates production status | README.md:2667 :: SOS Barrier Certificates | status | DOC | bd-g00-root-epic-ewths.5.5 | cmd:python3 scripts/check_readme_claims.py --experimental-check | retracted | 2026-09-19 |
| S33 | S3-FIFO Cache production status | README.md:2694 :: S3-FIFO Cache | status | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui-core::s3_fifo::scan_resistance | proven | 2026-09-19 |
| S34 | Flat Combining production status | README.md :: Flat Combining | status | DOC | bd-g00-root-epic-ewths.5.5 | cmd:python3 scripts/check_readme_claims.py --experimental-check; manual:2026-09-19:CrimsonElk | retracted | 2026-09-19 |
| S35 | Bidirectional Lenses production status | README.md :: Bidirectional Lenses | status | DOC | bd-g00-root-epic-ewths.5.5 | cmd:python3 scripts/check_readme_claims.py --experimental-check; manual:2026-09-19:CrimsonElk | retracted | 2026-09-19 |
| S36 | Input Macro Recording & Playback production status | README.md:2770 :: Input Macro Recording & Playback | status | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui::readme_snippets::readme_simulator_snippet | proven | 2026-09-19 |
| S37 | State Persistence production status | README.md:2791 :: State Persistence | status | DOC | bd-g00-root-epic-ewths.5.5 | test:ftui::readme_snippets::readme_persistence_snippet | proven | 2026-09-19 |
| S38 | SLO Schema & Breach Detection production status | README.md :: SLO Schema & Breach Detection | status | DOC | bd-g00-root-epic-ewths.5.5 | cmd:python3 scripts/check_readme_claims.py --experimental-check; manual:2026-09-19:CrimsonElk | retracted | 2026-09-19 |
| S39 | Multi-Stage Conformal Monitoring production status | README.md :: Multi-Stage Conformal Monitoring | status | DOC | bd-g00-root-epic-ewths.5.5 | cmd:python3 scripts/check_readme_claims.py --experimental-check; manual:2026-09-19:CrimsonElk | retracted | 2026-09-19 |
| N01 | Locale context propagated through runtime (ProgramConfig::with_locale, LocaleContext::direction()) | README.md :: Locale context | api | CODE | bd-g00-root-epic-ewths.34.1 | test:ftui-runtime::program::tests::frame_text_direction_follows_locale_context | proven | 2026-09-18 |
| N02 | Text direction from locale with per-line UAX#9 reordering (bidi integrated) | README.md :: Text direction | api | CODE | bd-g00-root-epic-ewths.34.1 | test:ftui-widgets::paragraph::tests::paragraph_rtl_visual_order_matches_unicode_bidi; test:ftui-demo-showcase::screen_snapshots::i18n_demo_arabic_rtl_80x24 | proven | 2026-09-18 |
| N03 | i18n_demo switches live between seven languages (EN/ES/FR/DE/RU/AR/JA) | README.md :: `i18n_demo` screen switches live between English, Spanish, French, German, Russian, Arabic and Japanese | example | CODE | bd-g00-root-epic-ewths.34.1 | test:ftui-demo-showcase::screens::i18n_demo::tests::german_catalog_coverage_is_complete; test:ftui-demo-showcase::screens::i18n_demo::tests::locales_list_has_seven_languages | proven | 2026-09-18 |
| N04 | Number/date formatting in ftui-i18n | README.md :: **Number & date formatting** backed by pinned Unicode CLDR v45.0 data | api | CODE | bd-g00-root-epic-ewths.34.6 | test:ftui-demo-showcase::tests::i18n_e2e::formatting_numbers_all_seven_locales; test:ftui-demo-showcase::tests::i18n_e2e::formatting_dates_and_times_all_seven_locales; test:ftui-i18n::tests::proptest_i18n_invariants::number_format_int_never_panics | proven | 2026-09-19 |
| N05 | String catalog with fallback chains and CLDR-style plural rules (plural rules) | README.md :: **String catalog** with fallback chains and CLDR-style plural rules | api | CODE | bd-g00-root-epic-ewths.34 | test:ftui-i18n::plural::locale_detection; test:ftui-i18n::plural::russian_complex_rules; test:ftui-i18n::plural::arabic_full_categories | proven | 2026-09-18 |
| N06 | Untrusted log output is sanitized by default (`write_log`, `LogSink::new`, `Cmd::log`) | README.md :: Untrusted Output Sanitization (ADR-006) | api | CODE | bd-g00-root-epic-ewths.33 | test:ftui-runtime::log_sink::tests::log_sink_sanitizes_multiple_escapes; test:ftui-harness::pty_terminal_lifecycle::pty_log_injection_preserves_text_style_and_terminal_state | proven | 2026-10-14 |
| N07 | Explicit raw log passthrough (`write_log_raw`, `LogSink::raw`, `Cmd::log_raw`) is opt-in only and traced | README.md :: Untrusted Output Sanitization (ADR-006) | api | CODE | bd-g00-root-epic-ewths.33 | test:ftui-harness::pty_terminal_lifecycle::pty_log_raw_requires_explicit_opt_in_and_restores_termios; test:ftui-harness::pty_terminal_lifecycle::raw_log_emits_mode_and_byte_count_trace | proven | 2026-10-14 |
| N08 | Inline mode never emits screen-clearing or alt-screen sequences (`2J`, `3J`, `?1049h`, `ESC c`) | README.md :: Untrusted Output Sanitization (ADR-006) | status | CODE | bd-g00-root-epic-ewths.33 | test:ftui-harness::proptest_flicker_invariants::inline_never_clears_screen; test:ftui-harness::pty_terminal_lifecycle::alt_screen_mode_is_the_only_path_to_1049h | proven | 2026-10-14 |
| N09 | ADR-006 untrusted-output policy accepted with SGR-only semi-trusted mode (`write_log_sgr_only`) | docs/adr/ADR-006-untrusted-output-policy.md :: Status: ACCEPTED (2026-10-14) | status | DOC | bd-g00-root-epic-ewths.33.3 | path:docs/adr/ADR-006-untrusted-output-policy.md; test:ftui-runtime::log_sink::tests::sgr_sink_assembles_split_escapes_and_utf8_before_filtering | proven | 2026-10-14 |
| N10 | Portable-SIMD ASCII detection and width fast-path in `ftui-simd` (`all_ascii`, `ascii_width`) wired behind opt-in `simd` feature; scalar `u128` cell comparison retained | README.md :: Portable-SIMD ASCII detection and row compare (opt-in `simd` feature) | algorithm | CODE | bd-g00-root-epic-ewths.38.2 | test:ftui-simd::first_mismatch_simd_equals_scalar; test:ftui-simd::rows_equal_simd_equals_scalar; test:ftui-simd::all_ascii_simd_equals_scalar; test:ftui-simd::lane_boundary_cases; test:ftui-simd::mismatched_lengths_return_shorter_len_or_first_diff; test:ftui-core::grapheme_width_identical_with_simd; path:docs/perf/simd_kernels_2026-09-18.md | proven | 2026-10-16 |
| N11 | Plan-era SSH/remote-session extra explicitly dropped in README Limitations and plan documents | README.md :: No SSH or remote-session extra | status | DOC | bd-g00-root-epic-ewths.41.1 | cmd:python3 scripts/render_todo_bead_map.py --check; path:docs/planning/plan-to-create-frankentui-opus.md; path:docs/planning/plan-to-create-frankentui-codex.md | proven | 2026-10-16 |
| N12 | State machine specification (`docs/spec/state-machines.md`) documented as informal prose/table specification with `Enforced by` test links | docs/spec/state-machines.md :: This document is the informal specification (prose + tables; no TLA+/Alloy models exist) for FrankenTUI. | status | DOC | bd-g00-root-epic-ewths.41.1 | test:ftui-harness::pty_terminal_lifecycle::pty_log_injection_preserves_text_style_and_terminal_state; test:ftui-harness::render_no_flicker_proof::theorem1_sync_brackets_wrap_all_content; path:docs/spec/state-machines.md | proven | 2026-10-16 |
| N13 | Execution tracker (`docs/main-todo-bead-map.md`), ADR status lines (`docs/adr/README.md`), risk register proofs (`docs/risk-register.md`), and superseded review banner maintained | docs/main-todo-bead-map.md :: Generated by scripts/render_todo_bead_map.py | status | DOC | bd-g00-root-epic-ewths.39.3 | cmd:python3 scripts/render_todo_bead_map.py --check; path:scripts/render_todo_bead_map.py; path:docs/risk-register.md; path:docs/adr/README.md; path:docs/reports/deep-codebase-review-final.md | proven | 2026-10-16 |
| N14 | `virtualized_search` and `log_search` showcase screens use Fenwick-backed variable-height virtualization (`VirtualizedList::variable_heights`, `LogViewer` wrap mode) | README.md :: Fenwick-backed virtualization | example | CODE | bd-g00-root-epic-ewths.14.6 | test:ftui-demo-showcase::screens::virtualized_search::tests::search_rows_report_category_by_preview_lines; test:ftui-widgets::log_viewer::tests::wrapped_lines_have_variable_heights_in_fenwick_index; test:ftui-demo-showcase::screen_snapshots::virtualized_search_initial_80x24; test:ftui-demo-showcase::screen_snapshots::log_search_initial_80x24; path:tests/e2e/scripts/test_virtualized_search.sh; path:tests/e2e/scripts/test_log_search.sh | proven | 2026-10-16 |
| N15 | ADR-004 Windows v1 scope accepted (`DEFAULT_BACKEND == "crossterm"` on Windows, `ftui-tty` non-Unix `Unsupported` fallback, `NOT_A_CONSOLE_MESSAGE`, `FTUI_EXIT_AFTER_MS`, and `--target x86_64-pc-windows-gnu` workspace Clippy/build/test-link via DSR `frankentui-windows-cross`) | docs/adr/ADR-004-windows-v1-scope.md :: Status: ACCEPTED (2026-10-19 | status | DOC | bd-g00-root-epic-ewths.36.3 | path:docs/adr/ADR-004-windows-v1-scope.md; path:docs/WINDOWS.md; test:ftui-tty::backend_available_matches_cfg; test:ftui::default_backend::default_backend_is_crossterm_on_windows; test:ftui-core::terminal_capabilities::tests::wt_session_profile_matches_windows_doc; test:ftui-core::event::tests::crossterm_key_event_maps_to_ftui_key; test:ftui-runtime::simulator::tests::simulator_resize_reflows_view; test:ftui-runtime::program::tests::exit_after_env_parses_ms_and_rejects_garbage; test:ftui-runtime::program::tests::with_config_reports_not_a_console_cleanly | proven | 2026-10-19 |
| N16 | 28-threshold SLO + Criterion (`opt-level = 3`) + `CountingWriter` byte-budget (`8 * cells_changed + 64`) + `FrameArena` steady-state allocation gate (`0 allocs/frame` ASCII 80×24, `3 allocs/frame` Unicode 80×24) enforced by `scripts/perf_regression_gate.sh` and `scripts/render_perf_readme.py --check` | README.md :: Benchmark Suite | ci | CODE | bd-g00-root-epic-ewths.31 | cmd:python3 scripts/render_perf_readme.py --check; cmd:python3 scripts/check_baseline_benches.py; path:docs/perf/baseline_2026-10-19.md; path:docs/perf/regression_report_2026-10-19.jsonl; path:docs/perf/bytes_report_2026-10-19.json; path:docs/perf/alloc_report_2026-10-19.json; path:scripts/perf_gate_e2e.sh | proven | 2026-11-27 |
| N17 | `doctor_frankentui` default 23-module verification core exposes 9 subcommands and 4 aliases (`replay`/`capture`, `seed-demo`, `migrate`/`suite`, `report`, `certify`/`doctor`, `plan`/`import`, `list-profiles`, `performance-diff`, `visual-diff`) while 23 product subcommands across 101 modules are gated behind `--features experimental` (`docs/doctor-frankentui-products.md`) | README.md :: doctor_frankentui Verification | status | CODE | bd-g00-root-epic-ewths.28.3 | test:doctor_frankentui::lib::tests::core_module_list_matches_products_doc; test:doctor_frankentui::lib::tests::cli_core_subcommands_route; path:docs/doctor-frankentui-products.md | proven | 2026-10-19 |
| N18 | `doctor_frankentui` DSR verification stack (`frankentui-doctor-verification`), 3-run determinism soak, 4-scope coverage gate, core test-time budget (< 300s), and retained artifact bundle/JSONL validator (`doctor_frankentui_validate_jsonl.py`) | AGENTS.md :: `doctor_frankentui` Verification Stack | ci | CODE | bd-g00-root-epic-ewths.28.4 | cmd:python3 scripts/check_workflows.py; cmd:python3 scripts/doctor_frankentui_validate_jsonl.py --self-test; path:scripts/doctor_frankentui_core_time_budget.sh; path:scripts/doctor_frankentui_determinism_soak.sh; path:scripts/doctor_frankentui_coverage.sh; path:tests/e2e/scripts/test_doctor_determinism.py | proven | 2026-10-19 |
| N19 | README.md and AGENTS.md inventory counts (`crates`, `widgets`, `widget_types`, `widgets_workspace`, `demo_screens`, `table_presets`, `snapshots_*`, `integration_test*`) and Shields.io badges are generated from the tree and gated against hand-edited drift by `scripts/repo_facts.py --check` | AGENTS.md :: make repo-facts | count | CODE | bd-g00-root-epic-ewths.5.11 | cmd:python3 scripts/repo_facts.py --check; path:scripts/repo_facts.py | proven | 2026-10-19 |
| N20 | 2026-10-13 README/AGENTS/getting-started/slo.yaml discrepancy audit resolved and gated by `scripts/check_readme_claims.py --check`, `scripts/tests/test_check_readme_claims.py`, and `crates/ftui/tests/readme_snippets.rs` | docs/getting-started.md :: Minimal Inline App (Copy/Paste) | status | DOC | bd-g00-root-epic-ewths.5.8 | test:ftui::readme_snippets::getting_started_example_is_the_shipped_example; cmd:python3 scripts/check_readme_claims.py --check; path:scripts/tests/test_check_readme_claims.py | proven | 2026-10-20 |

## Historical decision details

The CODE-vs-DOC decision table for C01–C37 was confirmed under `bd-g00-root-epic-ewths.5.1`.
C rows retain the exact historical claim above; these details retain mixed
CODE/DOC decisions and all secondary owner aliases from the source table.

- C01: CODE (convenience methods). Historical owners: `g17-09-impl`.
- C02: CODE (`pub type Layout = Flex` + constructor taking constraints). Historical owners: `g17-09-impl`.
- C03: DOC (document `FocusId`, `insert`, `connect`). Historical owners: `g06-docs-readme`.
- C04: DOC (`Dialog::confirm`). Historical owners: `g06-docs-readme`.
- C05: DOC (`register_link`, `with_link`). Historical owners: `g06-docs-readme`.
- C06: DOC (draw the real layouts). Historical owners: `g06-docs-readme`.
- C07: DOC + quarantine (TimeTravel backs the `snapshot_player` scrubber per G07). Historical owners: DOC `g06-docs-readme`; consumer/quarantine `g07-impl`.
- C08: DOC (`StyleSheet::define`) + CODE consumer (`Block::styled`, `Table::with_stylesheet`). Historical owners: DOC `g06-docs-readme`; CODE `g17-08-impl`.
- C09: CODE. Historical owners: `g17-07-impl`.
- C10: DOC (state the real count) unless G17.6 adds `Custom`/`Dashed` (plan default: add them, README states the resulting count). Historical owners: `g17-06-impl` (count updated in `g06-docs-readme` after it lands).
- C11: DOC (`Cmd::task`). Historical owners: `g06-docs-readme`.
- C12: CODE. Historical owners: `g15-impl`.
- C13: CODE. Historical owners: `g16-impl`.
- C14: DOC. Historical owners: `g06-docs-readme`.
- C15: DOC. Historical owners: `g06-docs-readme`.
- C16: DOC + quarantine. Historical owners: DOC `g06-docs-readme`; quarantine `g07-impl`.
- C17: DOC + quarantine. Historical owners: DOC `g06-docs-readme`; quarantine `g07-impl`.
- C18: DOC for existing names; CODE for `voi_sample`. Historical owners: DOC `g06-docs-readme`; CODE `g20-impl`.
- C19: DOC. Historical owners: `g06-docs-readme`.
- C20: CODE. Historical owners: `g15-impl`.
- C21: CODE. Historical owners: `g17-01-impl` (indeterminate), `g17-02-impl` (JsonView), `g17-03-impl` (syntax hook), `g17-04-impl` (history), `g17-05-impl` (Sparkline).
- C22: DOC. Historical owners: `g06-docs-readme`.
- C23: DOC (45, 6, real slugs). Historical owners: `g06-docs-readme`.
- C24: DOC. Historical owners: `g06-docs-readme`.
- C25: DOC (state the real formulas). Historical owners: `g06-docs-readme`.
- C26: CODE partial (direction via bidi, German) + DOC (retract formatting). Realized by N01–N05. Historical owners: CODE `g29-impl`; DOC `g06-docs-readme`.
- N01–N05: G29 i18n delivery and limits. N01 (locale context), N02 (bidi integrated in Paragraph and editors), N03 (seven demo languages: EN/ES/FR/DE/RU/AR/JA), N04 (CLDR v45.0 number/date formatting across all 7 declared locales), N05 (CLDR plural rules) proven by tests. Delivered under `bd-g00-root-epic-ewths.34.5` and verified under `bd-g00-root-epic-ewths.34.6`.
- C27: regenerate from the perf-gate artifact. Historical owners: `g25-impl`.
- C28: DOC (name the real tests). Historical owners: `g06-docs-readme`.
- C29: DOC. Historical owners: `g06-docs-readme` (README :507), `g06-docs-agents` (AGENTS.md :272-297).
- C30: CODE. Historical owners: `g05-impl-decstbm-selftest` (text via `g05-docs`).
- C31: DOC (57, listed by name). Historical owners: `g06-docs-readme`.
- C32: DOC (1.05M, with the counting command). Historical owners: `g06-docs-readme`.
- C33: DOC. Historical owners: `g01-docs` (README Installation, getting-started lead lines), `g06-docs-getting-started` (remaining page).
- C34: DOC (+ example rewrite). Historical owners: `g35-docs`.
- C35: DOC (state the real defaults and which struct). Historical owners: `g06-docs-readme`.
- C36: CODE (truthful header) + DOC (README SOS section). Historical owners: header `g21-impl`; README `g06-docs-readme`.
- C37: DOC. Historical owners: `g05-docs` (it lives in the Synchronized Output area).

## Historical vision observations

These are September 1 observations, not current verification results.

- V01: WORKING (identity-gated). Historical evidence: DECSTBM + sync under kitty/ghostty; overlay elsewhere.
- V02: WORKING. Historical evidence: diff.rs, presenter.rs, proofs in harness.
- V03: WORKING. Historical evidence: TerminalWriter; docs/one-writer-rule.md.
- V04: WORKING (gap: SIGTSTP). Historical evidence: terminal_session.rs:1178,1197; ftui-tty RawModeGuard; empirical.
- V05: PARTIAL. Historical evidence: facade defaults cannot open a terminal.
- V06: PARTIAL. Historical evidence: 57 production types.
- V07: WORKING. Historical evidence: pane.rs, layout_lab.rs.
- V08: PARTIAL (host-driven patch producer; never built for wasm32 in CI). Historical evidence: Section 5.2.
- V09: WORKING. Historical evidence: diff_strategy.rs wired in terminal_writer.
- V10: OPT-IN (off). Historical evidence: resize_coalescer.rs:202.
- V11: PARTIAL (inline_auto only). Historical evidence: program.rs:6266.
- V12: PARTIAL: budget.rs has its own; eprocess_throttle DEAD. Historical evidence: agent 1 item 9.
- V13: OPT-IN (None by default). Historical evidence: program.rs:3008.
- V14: DEAD (`conformal_stages` unreferenced). Historical evidence: agent 1.
- V15: DEAD / demo-only. Historical evidence: alloc_budget doc-ref only; hover in mouse_playground.
- V16: UNREFERENCED. Historical evidence: alpha_investing.rs.
- V17: DEAD. Historical evidence: only proptest file.
- V18: UNREFERENCED. Historical evidence: rough_path.rs.
- V19: DEAD + provenance false. Historical evidence: no script; hand-typed coeffs.
- V20: DEAD. Historical evidence: width_cache.rs, cache.rs.
- V21: DEAD / NOT COMPILED. Historical evidence: width_cache.rs; countmin_sketch.rs orphan.
- V22: UNREFERENCED. Historical evidence: flat_combine.rs.
- V23: WRONG_API / DEAD. Historical evidence: lens.rs.
- V24: DEAD. Historical evidence: ivm.rs. Re-verified 2026-09-19 and still dead:
  no propagation engine, only `std::fmt`/`std::hash` imported, and the four
  operators the README diagram named (`StyleMap`, `TextWrap`, `FlexSolve`,
  `RenderPlan`) exist nowhere. Claim retracted in both README.md and ivm.rs;
  permanently scoped to the delta algebra, DAG topology, and view library in bd-lksq7.
- V25: WRONG_API / DEAD. Historical evidence: slo.rs.
- V26: WORKING (API names wrong). Historical evidence: state_persistence.rs, program.rs:3224.
- V27: WORKING (player API wrong). Historical evidence: input_macro.rs.
- V28: WORKING (`checksum` name wrong). Historical evidence: simulator.rs.
- V29: WORKING (light use). Historical evidence: frame.rs:470; only input.rs + dashboard use it.
- V30: WORKING (bit layout wrong in README). Historical evidence: cell.rs:34-48.
- V31: WORKING (identity-gated). Historical evidence: Section 2.2.D.
- V32: WORKING (`perform`, `tick_every`, `file_watcher` missing). Historical evidence: program.rs.
- V33: WORKING. Historical evidence: 20/20 crates forbid; ftui-core `cfg_attr(not(test))`.
- V34: WORKING (file names differ). Historical evidence: harness render_no_flicker_proof.rs.
- V35: WORKING; bench numbers unbacked. Historical evidence: proptest files; 419 snaps.
- V36: WORKING (delays 16/40 ms not 200/20). Historical evidence: resize_coalescer.rs:194.
- V37: WORKING (level names wrong). Historical evidence: budget.rs.
- V38: WORKING. Historical evidence: input_fairness.rs, program.rs:5676.
- V39: PARTIAL / WRONG_API. Historical evidence: table_theme.rs.
- V40: WRONG_API / no consumer. Historical evidence: stylesheet.rs.
- V41: WRONG_API. Historical evidence: frame.rs, ftui-layout lib.rs.
- V42: WORKING (API wrong). Historical evidence: link_registry.rs, presenter OSC 8.
- V43: WORKING (API wrong). Historical evidence: focus/manager.rs.
- V44: WORKING (API wrong). Historical evidence: modal/stack.rs.
- V45: DEAD (no consumer), API wrong. Historical evidence: time_travel.rs.
- V46: DEAD (never built at runtime). Historical evidence: ftui-a11y; no callers.
- V47: PARTIAL (catalog + plurals only). Historical evidence: ftui-i18n.
- V48: OPT-IN. Historical evidence: program.rs:3884.
- V49: WORKING (Hybrid == ScrollRegion). Historical evidence: inline_mode.rs:93-107.
- V50: WORKING. Historical evidence: color.rs, ansi.rs.
- V51: PARTIAL (names differ; `voi_sample` never written). Historical evidence: agent 1 item 6.
- V52: PARTIAL (Asupersync falls back; Shadow is a label). Historical evidence: program.rs:2734, 4909.
- V53: WORKING. Historical evidence: effect_system.rs.
- V54: PARTIAL (constants unused; literals match). Historical evidence: telemetry_schema.rs.
- V55: DEAD. Historical evidence: egraph.rs.
- V56: WORKING (ropey wrapper). Historical evidence: rope.rs, textarea.
- V57: PARTIAL. Historical evidence: editor.rs.
- V58: DEAD (real controller is budget.rs). Historical evidence: degradation_cascade.rs.
- V59: DEAD. Historical evidence: cost_model.rs.
- V60: DEAD. Historical evidence: gesture.rs.
- V61: WORKING (APC/SOS/PM as Alt introducers; no 1016 pixel mouse). Historical evidence: input_parser.rs.
- V62: NOT_STARTED as described. Historical evidence: keybinding.rs.
- V63: WORKING. Historical evidence: animation/.
- V64: VERIFIED in production with CapabilityLedger and capability_decision evidence (ewths.19). Historical evidence: caps_probe.rs.
- V65: WRONG (45; names). Historical evidence: app.rs.
- V66: WORKING (getting-started contradicts). Historical evidence: crates.io.
- V67: PARTIAL. Historical evidence: docs/WINDOWS.md; Section 5.
- V68: see Section 5 (daily CI failure). Historical evidence: daily CI failure.
- V69: WRONG (no .rs files). Historical evidence: tests/.
- V70: PARTIAL locally, RED in CI. Historical evidence: Section 1.
- V71: WORKING (after fc67ab6e). Historical evidence: git.
