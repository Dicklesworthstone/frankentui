# FrankenTUI Accessibility

This document describes the current accessibility status of FrankenTUI,
keyboard navigation shortcuts, known limitations, and the roadmap for
full assistive technology (AT) support.

Tracking issue: [#44](https://github.com/Dicklesworthstone/frankentui/issues/44)

---

## Current Status

### Accessibility tree infrastructure (`ftui-a11y` crate)

FrankenTUI ships a dedicated `ftui-a11y` crate that provides an
ARIA-like accessibility tree for TUI widgets:

- **`A11yRole`** -- 23-variant role enum mapping common TUI widget
  archetypes to ARIA-like semantics (Window, Dialog, Button, TextInput,
  List, Table, ProgressBar, ScrollBar, Tab, etc.).
- **`A11yState`** -- comprehensive state flags: focused, disabled,
  checked, expanded, selected, readonly, required, busy, and numeric
  value range/text.
- **`A11yNodeInfo`** -- per-widget node with builder API for ergonomic
  construction. Carries name, description, shortcut hint, bounding
  rectangle, parent/child IDs, and live-region policy.
- **`A11yTree`** -- immutable snapshot built once per render pass via
  `A11yTreeBuilder`. Supports O(1) node lookup, ancestor traversal, and
  children-of queries.
- **`A11yTree::diff()`** -- O(n) tree diffing producing `A11yTreeDiff`
  with granular change detection (name, role, state, bounds, children,
  live region changes, and focus transitions).
- **`Accessible` trait** -- opt-in trait for widgets to provide
  accessibility metadata. Stateful widgets can also contribute nodes
  directly during rendering, as `Dialog` does using its `DialogState`.
  Widgets that contribute no nodes are absent from the accessibility tree.

### Runtime wiring (per-frame tree, diff, announcements)

`Frame` carries an optional `A11yTreeBuilder`. Widgets contribute metadata
while rendering through `frame.push_a11y_nodes`, `frame.push_a11y`, or
`frame.with_a11y_scope` for a container and its descendants. Enable collection
with `ProgramConfig::with_accessibility(ScreenReaderPolicy)`; the default
config collects nothing.

Per rendered frame the runtime then:

1. builds the `A11yTree` (the first parentless node becomes the root
   unless the view set one; if the view called `frame.set_a11y_focused(id)` or
   `focus_manager.sync_to_frame(frame)`, `finish_a11y` reconciles node focus
   flags to that single authoritative ID—delegating to a composite container's
   active focused descendant when the container ID itself is focused—and
   otherwise derives focus from the first node whose state reports `focused`)
   and records the reading order (push order);
2. diffs it against the previous frame's tree;
3. derives bounded screen-reader announcements (`ScreenReaderPolicy`
   caps count and text length): focus changes, retained-focus control
   state changes, live-region additions and live-content changes;
4. exports `a11y_tree` and `a11y_announcement` metadata to the evidence sink,
   logs metadata on the `ftui.a11y` tracing target, and calls
   `Model::on_accessibility(AccessibilityFrame)` when the tree changed
   (one extra frame is scheduled so state changed there is rendered).

Retained-focus feedback covers `disabled`, `readonly`, `required`, `checked`,
`expanded`, and `selected`, plus slider/scrollbar values. It does not require
making the control a live region. Standalone changes are polite; same-node
focus/state/live updates coalesce before the batch cap. Ordinary text editing
remains in the raw tree diff without repeatedly reading the whole input.

Announcement text remains available to the local `Model::on_accessibility`
callback and the accessors below. Ordinary tracing, including OpenTelemetry
export, never receives that text. Evidence rows default to `"text": null`
and retain node ID, reason, urgency and character count. To deliberately
capture content in a configured evidence sink, use
`ProgramConfig::with_accessibility_evidence_text(true)`. This opt-in may record
application labels or edited text; use it only for a destination intended to
receive that content. It does not enable text in ordinary tracing.

`Program::accessibility_tree()`, `accessibility_order()`,
`accessibility_announcements()` and `accessibility_dump()` expose the same
data for tests and tooling. The native demo showcase enables this and its
`accessibility_panel` screen mirrors the tree size, the leading lines of
the dump and the latest announcements.

Existing runtime coverage includes `headless_accessibility_builds_tree_and_exports_announcements`
(ftui-runtime), `finish_a11y_derives_focus_from_node_state` (ftui-render),
`rendering_accessible_widgets_pushes_their_nodes_into_the_frame`
(ftui-widgets), `a11y_tree_dump_dashboard_80x24` (showcase), and the
`pty_focus_announcements` step of `scripts/a11y_transitions_e2e.sh`, which
runs the showcase under a PTY and requires `FocusChanged` rows.

What is **not** done:

- No direct operating-system window ownership (AT-SPI2, UIA, NSAccessibility):
  a terminal application runs inside a PTY and does not own the terminal
  emulator's native OS window or OS accessibility tree. Native delivery now
  ships through the opt-in local host-adapter bridge (`ftui-a11y-bridge-v1`)
  described below; an external terminal-emulator plugin or desktop AT helper
  daemon is still needed to connect that socket to Orca / NVDA / VoiceOver,
  and manual screen-reader verification remains open (`bd-g00-root-epic-ewths.13.11`).
  The packaged browser text bridge described below uses DOM live regions instead.
- Pane workspaces opt into a semantic container via
  `ftui_widgets::render_pane_workspace_scoped` (wired in `LayoutLab` and every
  embedded Pane Studio rail), which wraps the workspace and each visible leaf
  pane in scoped `Group` nodes carrying selection/active focus state.
  Generic `Modal<C>`, built-in `Dialog` presets, `Panel`, `Popover`,
  `Tabs::render_panel`, `Tree`, and `ftui-extras::Form` contribute scoped
  controls from their render paths.
- Focus reconciliation is opt-in per view via `FocusManager::sync_to_frame(frame)`
  (wired in `FormsInput`, `KanbanBoard`, and `DragDropDemo`) or `Frame::set_a11y_focused(id)` (falling back to the
  first `A11yState::focused` node in reading order when not called).

### Local assistive-technology host-adapter bridge (`ftui-a11y-bridge-v1`)

`ftui_a11y::bridge` and `ftui_runtime::Program` ship an opt-in, bidirectional
local host-adapter bridge (`ProgramConfig::with_a11y_bridge(A11yBridgeConfig)`),
disabled by default (zero sockets and zero worker threads when unset):

- **Transports:**
  - `A11yBridgeEndpoint::UnixSocket(PathBuf)` (Unix): owner-only `0o600`
    local Unix domain socket (production callers should bind inside an
    owner-only `0o700` directory such as `$XDG_RUNTIME_DIR` to avoid bind-time
    races on shared `/tmp`) served by a dedicated non-blocking worker thread
    (`ftui-a11y-bridge`), with `UnixA11yBridgeClient` for adapters and tests.
    The demo showcase enables it via `ftui-demo-showcase --a11y-bridge-socket=PATH`.
  - `A11yBridgeEndpoint::InProcess(A11yBridgeChannel)` (all targets, including
    Windows and WASM): deterministic in-process channel (`A11yBridgeChannel::pair`)
    enforcing the exact same NDJSON framing, strict validation, backpressure,
    and reconnect semantics.
- **Outbound packets (`Program` → AT adapter):** NDJSON lines carrying
  `hello`, bounded `tree_snapshot`, incremental `tree_update`, `action_ack`,
  `action_error`, and `shutdown` (all IDs encoded as decimal strings, bounded
  by `ScreenReaderPolicy` and `A11yBridgeLimits`).
- **Inbound actions (AT adapter → `Program`):** `focus`, `activate`,
  `set_value`, `set_selection`, `dismiss`, `increment`, `decrement`,
  `scroll_into_view`, and `request_snapshot`. Unknown targets and disabled
  targets (for non-scroll actions) are rejected by `Program` with structured
  `action_error` packets; validated actions dispatch to
  `Model::on_accessibility_action(A11yActionRequest)` (wired in
  `ftui-demo-showcase` for chrome tab/category switching, status-bar toggles,
  and overlay dismissal).
- **Resilience & isolation:**
  - Outbound and inbound queues have bounded caps (`A11yBridgeLimits`); slow
    clients never block the render loop, stale polite updates evict before
    urgent assertive announcements (`bridge_dropped_count` is reported), and
    reconnecting clients receive `hello` plus a fresh `tree_snapshot`.
  - Malformed, oversized, or duplicate-key JSON lines return bounded
    `action_error` responses without echoing untrusted input and without
    dropping the session.
  - Accessibility labels, editable values, and live announcements stay on the
    dedicated bridge channel and never leak into ordinary tracing, terminal
    logs, or default (`accessibility_evidence_text = false`) evidence JSONL.
- **Automated vs. manual verification:**
  `crates/ftui-runtime/tests/a11y_host_bridge_e2e.rs` and `ftui_a11y::bridge`
  unit/property tests verify the protocol, real `0o600` Unix socket transport,
  reconnect resync, malformed rejection, bounded backpressure, reduced-motion
  downgrading, disabled mode, and secret-canary isolation. They do **not**
  substitute for manual assistive-technology verification against real screen
  readers (Orca, NVDA, VoiceOver), which remains tracked separately in
  `bd-g00-root-epic-ewths.13.11`.

### Host-driven web runner (`StepProgram`)

`ftui_web::step_program::StepProgram` now has its own opt-in collection path.
It attaches the builder before `Model::view`, calls `Frame::finish_a11y`, and
uses the same tree diff and bounded announcement generator as native `Program`.
A changed tree invokes `Model::on_accessibility` after visual presentation,
including changes that intentionally produce no speech. The callback receives
the completed frame's tree, reading order, zero-based frame index, announcement
batch, and cap-drop count. Its state mutations and returned commands schedule
one subsequent host-driven render; an unchanged tree does not call it again.

For an existing model, configure the runner before initialization:

```rust,ignore
let mut runner = ftui_web::step_program::StepProgram::new(model, 80, 24)
    .with_accessibility(Default::default());
runner.init()?;
let initial_speech = runner.take_accessibility_announcements();
// Deliver initial_speech once through the host's chosen accessibility bridge.
```

After each rendered `step`, the host can read `accessibility_tree()` and
`accessibility_order()`, obtain a policy-bounded `accessibility_mirror()`, and
consume `take_accessibility_announcements()`. The visual `take_outputs()` and
speech drain are independent. Reading the mirror or draining speech does not
consume the current tree. Accessibility content is not implicitly copied into
`WebOutputs::logs`, geometry markers, or tracing.

The speech drain holds **one rendered frame**, not an unbounded history queue.
Drain after initialization and after every rendered step, before rendering
another frame. A later render replaces an undrained batch; an idle step that
does not render leaves it alone. `dropped_count` counts that frame's policy-cap
drops, not missed host reads. A second drain returns no announcements and zero
drops. The model callback and host drain expose the same transition: choose one
for speech delivery rather than forwarding both. The mirror is for navigation,
not a second live region that rereads the whole interface on every update.

`set_accessibility_policy(Some(policy))` enables or changes collection while
running. Changing limits preserves the tree baseline, avoiding fabricated focus
arrivals; changing the policy clears the previous undrained batch. Passing the
same policy is a no-op. Passing `None` immediately releases the runner's tree,
order, and undrained speech; re-enabling starts from an empty baseline. Copies
that application callbacks or hosts deliberately retained remain theirs.

Coverage lives in `crates/ftui-web/tests/step_program_accessibility.rs` and
`crates/ftui-showcase-wasm/tests/step_accessibility.rs`. The first exercises
render/callback/drain behavior, caps, duplicate suppression, privacy, geometry,
policy changes, and callback-triggered mutations and quit. The second constructs
`StepProgram<AppModel>` with the actual showcase and widget rendering, including
screen navigation and resize. These added tests require pinned-toolchain DSR
execution; source review alone is not a passing Rust or browser test run.

### Packaged browser text bridge

`RunnerCore::set_accessibility_enabled` enables this collection path, and
`take_accessibility_update_json` exports a bounded mirror plus that frame's
announcement drain. `ShowcaseRunner` exposes them to JavaScript as
`setAccessibilityEnabled` and `takeAccessibilityUpdateJson`. The schema-v1
packet contains `enabled`, `frame_id`, `focus_id`, `lines`, `omitted_nodes`,
`announcements` (node ID, reason, urgency, text), and `dropped_count`.
Frame and node IDs are decimal strings, so adjacent IDs above JavaScript's
safe-integer range are not rounded into duplicates. A pre-init frame ID is null.

The complete site produced by `build-wasm.sh` includes `accessibility.mjs`
inside the generated runner JavaScript, before calculating package checksums.
The import-free adapter subclasses the generated `ShowcaseRunner` and replaces
its live export without rewriting generated methods or changing the native
runner's default. Its source hash is included in `source-inputs.json` as well.
This is intentional: the integrity loader imports verified bytes through a Blob
URL, where relative snippet imports would neither resolve nor be independently
verified. Do not copy raw wasm-bindgen output over the packaged runner glue.

In the existing showcase page, the adapter detects the reserved `#a11y-proxy`
before `init`, enables collection, and replaces the static placeholder. It
drains the initial frame before another step can replace its announcements,
then publishes after every rendered step. Idle steps and repeated `init` calls
do not drain or replay old speech. A worker or host without the reserved proxy
stays default-off and receives no unsolicited DOM insertion.

The proxy is a browseable text document, **not a synthetic interactive control
tree**. Its mirror uses `aria-live="off"`; polite and assertive `role="log"`
children use non-atomic, additions-only live updates. Nodes with unchanged text
are retained. No `.focus()` calls or `aria-activedescendant` updates compete
with the canvas input path. All application content is assigned with
`textContent`, never interpreted as HTML. The packet is validated before any
DOM update, including schema, IDs, counts, text lengths, and allowed reasons.
Malformed payloads are rejected without logging their content.

Replay prevention uses frame identity, not text equality: the same or an older
frame is rejected, but identical text from different nodes or later real
transitions is still delivered. Empty live regions are installed before queued
additions run in the next task. A quiet follow-up frame does not erase pending
first-frame speech. Each packet is bounded to 128 mirror lines, eight
announcements, and 240 Unicode scalar values per text item. The browser queue
holds at most 32 entries, dropping older polite entries before urgent ones;
each live log retains at most 16 entries. DOM delivery is best-effort, not an
acknowledged record of speech spoken by assistive technology. Policy drops and
queue-overflow drops are separate metadata attributes on the proxy.

Hidden tabs clear pending speech and live histories. Background updates refresh
the mirror but do not replay when visibility returns. Replacing a runner's
proxy ownership disposes the old bridge. Call `destroy()` or `free()` when the
host retires a runner: both cancel pending tasks and clear DOM content; the
original WASM cleanup still runs. Do not rely on JavaScript garbage collection
to perform deterministic DOM cleanup.

A host that supplies another accessibility consumer should explicitly call
`runner.setAccessibilityEnabled(true)` before initialization. In the packaged
adapter, an explicit call selects **manual** delivery and detaches automatic
DOM speech, avoiding two consumers. Read `takeAccessibilityUpdateJson()` after
initialization and every rendered step. Calling the setter with false disables
collection and clears the automatic DOM bridge. Raw wasm-bindgen users receive
these explicit APIs but not the packaged automatic adapter.

Verification has three distinct layers. Four `RunnerCore` tests exercise the
real transport; `build-wasm.sh` includes a compiled-WASM smoke check for its
exports, init, bounded mirror, drain, and cleanup. Those require the pinned
DSR environment. The separate real-DOM suite can run without a WASM build:

```bash
python3 crates/ftui-showcase-wasm/tests/accessibility_dom.py --chromium /path/to/chromium
```

It requires the verification environment's Python Playwright and Chromium,
performs no installation or network access, and exercises the actual bridge
module and adapter with a runner-contract fixture. Its 18 cases cover literal
text safety, initial-frame delivery, replay suppression, 64-bit IDs, caps,
visibility, manual delivery, ownership, and disposal. Passing DOM tests does
not establish compiled-WASM correctness or NVDA/JAWS/VoiceOver interoperability;
manual assistive-technology testing and a full semantic control bridge remain.

### Widgets contributing accessibility metadata

| Widget | Role | Key properties exposed |
|---|---|---|
| `TextInput` | TextInput | value/placeholder, focus, mask state |
| `TextArea` | TextInput | full multiline value or placeholder, focus, multiline description |
| `List` | List + visible ListItem children | block title, filtered count, stateful selection/focus, multi-selection |
| `VirtualizedList` | List + visible ListItem children | total item count, custom `accessible_name`, per-item `RenderItem::accessible_label` & selection, visible viewport bounds |
| `LogViewer` | List + visible ListItem children | line/filter count, per-line text labels, stateful row selection |
| `JsonView` | List + visible ListItem children | line/folded count, per-line text, foldable `expanded` state, cursor selection |
| `Table` | Table + visible TableRow children | block title, row/column counts, visible row labels and stateful selection |
| `Tabs` | Group + visible Tab children (+ `render_panel` `TabPanel` scope) | tab titles, per-tab rendered bounds, stateful selected tab, scoped tab-panel container |
| `ProgressBar` / `MiniBar` | ProgressBar | ratio, label, value text (`MiniBar` emits compact bar semantics) |
| `Paragraph` | Label | text content (truncated at 200 chars), block title |
| `Block` | Group | title text (`render_with_children` scoped container) |
| `Panel` | Group container | title, subtitle, scoped child hierarchy |
| `Popover` | Dialog container | anchored floating bounds, scoped child hierarchy |
| `StatusLine` | Toolbar | rendered left/center/right status and key-hint summary |
| `Badge` | Label | badge label text |
| `Paginator` | Label | numeric range (`value_min`/`value_max`/`value_now`) and `"Page X of Y"` `value_text` |
| `Stopwatch` | Label | label, formatted elapsed `value_text`, running `busy` state |
| `Timer` | Label (polite live on completion) | label, remaining/finished `value_text`, running `busy` state |
| `Help` / `KeybindingHints` | Group + Label children | enabled shortcut descriptions and key hints (`shortcut`) |
| `ErrorBoundary` | live Group (assertive) | panic widget name and captured error message on fallback |
| `Sparkline` | Label | sample count, min, max, and latest finite sample summary |
| `HistoryPanel` | List + ListItem children | panel title, undo/redo counts, and visible undo/redo history items |
| `DecisionCard` | Group | traffic-light signal, action label, and plain-English explanation |
| `ReceiptVerifierPanel` | Group | receipt ID, overall PASS/FAIL verdict, layer statuses, and failure class |
| `Pretty` | Label | bounded single-line summary of formatted `Debug` output |
| `DriftVisualization` | Group (+ polite live on fallback) | active domain count, regime/fallback summary, scoped per-domain `Sparkline` children |
| `Emoji` | Label | rendered emoji or capability-gated fallback label |
| `Rule` | Separator | horizontal divider rule with optional section title |
| `ftui-extras::Tooltip` | polite live Label | bounded tooltip text on rendered floating bounds |
| `ftui-extras::Spotlight` | Dialog | onboarding coach-mark title, content, and progress description |
| `ftui-extras::charts::{Sparkline, BarChart, LineChart}` | Label / Group | chart sample/group/series counts, labels, and bounds summary |
| `ftui-extras::TerminalEmulator` | Group | terminal title, grid dimensions, and scrollback offset |
| `ftui-extras::{StyledText, StyledMultiLine, GlowingText, TransitionOverlay}` | Label | bounded plain text for rendered text-effect widgets (omits invisible faded text and decorative halos) |
| `Scrollbar` | ScrollBar | orientation (vertical/horizontal), scroll range (`value_min`/`value_max`), position (`value_now`, percentage `value_text`) |
| `Spinner` | ProgressBar | label, busy state |
| `Modal<C>` | Dialog container | scoped child semantics, stable hit-ID identity, optional accessible name |
| `Dialog` | Dialog + TextInput/Button children | title, message description, visible controls, input value, state-owned focus |
| `ftui-extras::Form` | Group + field controls | labels, values/options, required/disabled/checked state, validation descriptions, internal focus |
| `ftui-extras::ConfirmDialog` | Dialog + Button children | message description, Yes/No button bounds, stateful selection and focus |
| `ValidationErrorDisplay` | live Label | polite live validation error announcement |
| `Toast` / `NotificationStack` | live Group + Button children | title/message, severity urgency, stable notification identity, action focus |
| `CommandPalette` | Dialog + TextInput + Menu/MenuItem | quiet query focus, selected command, descriptions/categories, polite selection status |
| `ftui-widgets::FilePicker` | List + ListItem | current directory, file/directory kind, selected item, explicit focus ownership |
| `ftui-extras::FilePicker` | List + ListItem | filtered window, file kind/size, selection, reusable manual-render semantics |
| `Tree` | List + nested ListItem hierarchy | root/filtered count, canonical tree-path IDs across sibling collapse and search, expanded/selected/focused state |
| `DragPreview` | Label | active drag payload summary and live bounds during drag/drop |
| `CachedWidget` | replay container | replays cached subtree accessibility nodes, parent/child hierarchy, and explicit focus translated to the current render origin |
| `ConstraintOverlay`, `DebugOverlay`, `DebugOverlayStateful`, `InspectorOverlay`, `VoiDebugOverlay` | Group / Label | live diagnostic overlay summary, active inspection target, and sampled VOI/constraint metadata |
| `ftui-extras::{Canvas, CanvasRef}` | Label | explicit `.aria_label(...)` description and rendered canvas bounds (wired across dashboard, data_viz, quake, and visual_effects) |
| `ftui-extras::Traceback` | live Group (assertive) | exception type/message and structured stack frame summary |
| `ftui-extras::MarkdownRenderer` | Group + Label | rendered markdown heading summary and document structure |
| `ftui-extras::Mermaid` | Group + Label | diagram type, node/edge counts, and layout diagnostics summary |
| Showcase chrome (`Tab`, `Toolbar`) | Tab / Toolbar + toggle Button | active screen tabs, toolbar toggles, and pressed/selected states |

### Built-in dialogs

`Dialog::alert`, `confirm`, `prompt`, and custom dialogs contribute semantics
from their real `StatefulWidget::render` path when accessibility is enabled.
The dialog node covers the content, not its backdrop. Prompt inputs and buttons
are its children in reading order, with bounds clipped to the same scissor used
for hit testing. Closed, empty, or fully clipped dialogs contribute no nodes;
clipped-out controls cannot become phantom accessibility focus targets.

Use a distinct `.hit_id(HitId::new(...))` for each concurrently rendered dialog.
The same ID keeps the dialog and its logical controls stable across moves,
resizes, button-label changes, and input edits. Without a hit ID, the dialog uses
a bounds-derived fallback, so moving or resizing it changes its identity.
Button child IDs use the application button key, with an occurrence index to
keep duplicate keys distinct. The `DIALOG_HIT_INPUT` and `DIALOG_HIT_BUTTON`
tags are both available from `ftui_widgets::modal` for host mouse routing.

Focus follows `DialogState`: prompt input takes precedence over a stale button
index, and otherwise the selected button index supplies visual and semantic
focus. Tab moves forward; both Shift+Tab representations (`Tab` with SHIFT and
`BackTab`) move backward. Invalid retained button indices recover during keyboard
navigation rather than overflowing index arithmetic.

The dialog is not itself focused and is not a live region. Its decorative border
does not add a duplicate named Group. Focus announcements therefore use the
existing bounded diff channel, and typing changes the input value without
reannouncing the whole field. Full labels, descriptions, and input values remain
in the local tree even when visually truncated.

**Application responsibilities remain explicit.** `DialogState::new()` starts
prompt input focus; an alert/confirm/custom-dialog owner chooses the initial
button using `focused_button` (and clears `input_focused` for non-prompts). The
owner must stop routing input to background controls, clear their focus flags,
and restore focus when the dialog closes. Rendering dialog metadata neither
makes background content inert nor connects an operating-system accessibility
bridge. A native-event bridge should not also replay equivalent synthetic speech.

Added regression coverage:

- `crates/ftui-widgets/tests/modal_dialog_accessibility.rs` exercises actual
  rendering and events: presets, scopes, exact hit bounds, both reverse-Tab
  encodings, clipping, stable IDs, duplicate button keys, input edits, explicit
  focus ownership, and unchanged cells/hits/cursor with collection enabled.
- `dialog_runtime::runtime_dialog_events_reach_accessibility_and_restore_caller_focus`
  and `dialog_runtime::runtime_dialog_focus_feedback_does_not_duplicate_under_one_message_cap`
  in `crates/ftui-harness/tests/a11y_interaction_feedback.rs` exercise the real
  `Program` command/update/render/callback path. They open a prompt from a real
  `TextInput`, edit it, navigate buttons, submit, and restore caller focus.

These are executable regression specifications, not a claim of completed
screen-reader interoperability testing. Run their Cargo targets through the
repository's pinned-toolchain DSR verification path, along with the normal
compiler, formatting, Clippy, and documentation gates.

### Focus management system

FrankenTUI has a focus management subsystem (`ftui-widgets::focus`):

- **`FocusGraph`** -- directed graph encoding focus navigation
  relationships (up/down/left/right/next/prev). O(1) navigation.
- **`FocusManager`** -- manages focus state, tab-order traversal, and
  focus groups. `FocusManager::sync_to_frame(&mut Frame)` (and
  `FocusManager::apply_to_a11y`) synchronizes focus ownership, composite
  descendant delegation (`List`, `Tree`, `Form`, `Dialog`), and modal
  `FocusTrap` transitions with the rendered `A11yTree`.
- **`FocusIndicator`** -- configurable visual focus cues: reverse video
  overlay (default), underline, border highlight, or none.
- **`FocusTrap`** -- constrains tab navigation within modal regions
  (dialogs, command palette).
- **Spatial navigation** -- arrow-key navigation based on widget
  bounding rectangles.
- **Tab-order** -- `tab_index` on focus nodes, with ascending-order
  traversal.

### Web rendering (canvas + text proxy)

The web showcase (`crates/ftui-showcase-wasm/frankentui_showcase_demo.html`)
renders via HTML `<canvas>` with WebGPU. The canvas carries `role="application"`
and an accessible label. The packaged runner updates the existing visually
hidden `#a11y-proxy` with the bounded text mirror and separate live logs described
above. The source HTML placeholder remains useful before module initialization;
it is no longer the only description available after the packaged runner starts.

---

## Keyboard Navigation Reference

### Global shortcuts (Demo Showcase)

| Key | Action |
|---|---|
| `Tab` | Next screen |
| `Shift+Tab` | Previous screen |
| `Shift+L` | Next screen (Vim-style) |
| `Shift+H` | Previous screen (Vim-style) |
| `0`-`9` | Jump to screen by number |
| `q` | Quit (suppressed when text input is active) |
| `Ctrl+C` | Quit |
| `h` / `l` | Switch panel (on multi-panel screens like File Browser) |
| `?` | Toggle help overlay |
| `F12` | Toggle debug overlay |
| `Ctrl+K` | Open command palette |
| `Ctrl+P` | Toggle performance HUD |
| `Ctrl+I` | Toggle evidence ledger (Explainability Cockpit; requires Kitty keyboard protocol — legacy terminals send `Tab` `0x09`) |
| `Ctrl+T` | Cycle theme |
| `Ctrl+Z` | Undo |
| `Ctrl+Y` / `Ctrl+Shift+Z` | Redo |
| `Shift+A` | Toggle accessibility panel overlay |
| `m` | Toggle mouse capture |
| `F6` | Toggle mouse capture (alternative) |
| `Enter` | Activate highlighted item (on Dashboard) |
| `R` | Retry errored screen |

### Accessibility panel shortcuts

| Key | Action |
|---|---|
| `h` / `Shift+H` | Toggle high-contrast mode (`h` on Accessibility screen; `Shift+H` while compact `Shift+A` overlay is open) |
| `m` / `Shift+M` | Toggle reduced-motion mode (`m` on Accessibility screen; `Shift+M` while compact `Shift+A` overlay is open) |
| `l` / `Shift+L` | Toggle large-text mode (`l` on Accessibility screen; `Shift+L` while compact `Shift+A` overlay is open) |

### Within-widget navigation

Most interactive widgets respond to standard terminal key conventions:

- **Arrow keys** -- navigate items in lists, tables, tabs
- **Enter / Space** -- activate selected item, toggle checkbox
- **Escape** -- close modal/dialog, deactivate focused element
- **Home / End** -- jump to first/last item
- **Page Up / Page Down** -- scroll by viewport height
- **Tab / Shift+Tab** -- move between focusable widgets

---

## Known Limitations

1. **External desktop AT daemon still needed for OS screen readers.** FrankenTUI
   now ships the opt-in `ftui-a11y-bridge-v1` local host-adapter bridge (Unix
   domain socket + cross-platform in-process channel) and `Model::on_accessibility_action`,
   but a PTY app does not own the terminal emulator's native OS window. An
   external terminal-emulator plugin or AccessKit/AT-SPI2/UIA/NSAccessibility
   helper process is still needed to forward bridge packets into OS screen
   readers, and manual Orca/NVDA/VoiceOver testing remains open
   (`bd-g00-root-epic-ewths.13.11`). The browser text bridge is separate.

2. **The browser proxy is text, not a full semantic widget tree.** It exposes
   a dynamic browseable mirror and bounded live announcements, not HTML
   controls with native actions or a synchronized DOM focus model. Real
   screen-reader interoperability testing remains necessary.

3. **Widget coverage and container scoping.** Core widgets, overlays
   (`ConstraintOverlay`, `DebugOverlay`, `DebugOverlayStateful`,
   `InspectorOverlay`, `VoiDebugOverlay`), `CachedWidget` replay, `DragPreview`,
   `MiniBar`, `KeybindingHints`, pane workspaces, showcase chrome (`Tab`/`Toolbar`),
   and `ftui-extras::{Canvas, CanvasRef, Traceback, MarkdownRenderer, Mermaid, Tooltip, Spotlight, charts, TerminalEmulator, StyledText, StyledMultiLine, GlowingText, Form, ConfirmDialog, FilePicker}`
   all emit scoped accessibility metadata. Decorative shader canvases (`VisualFx`)
   still rely on host container labels.

4. **Real screen-reader interoperability is not yet manually verified.**
   Focus changes and live updates now flow end-to-end across the local
   `ftui-a11y-bridge-v1` host-adapter bridge and automated transport tests, but
   manual validation with Orca, NVDA, and VoiceOver through a desktop AT
   adapter remains open (`bd-g00-root-epic-ewths.13.11`).

5. **Color contrast not enforced.** The accessibility panel provides a
   high-contrast toggle, but widget styles do not automatically enforce
   WCAG AA/AAA contrast ratios.

---

## Roadmap

### Phase 3: Desktop OS AT-SPI2 / UIA / NSAccessibility adapters

- The local `ftui-a11y-bridge-v1` protocol (`ftui_a11y::bridge`,
  `ProgramConfig::with_a11y_bridge`, `Model::on_accessibility_action`, and
  `ftui-demo-showcase --a11y-bridge-socket=PATH`) is implemented.
- Build out-of-process desktop / terminal-emulator adapters (or AccessKit
  adapters for embedded GUI hosts) consuming `ftui-a11y-bridge-v1` without
  replaying duplicate synthetic speech, and complete manual verification with
  Orca, NVDA, and VoiceOver (`bd-g00-root-epic-ewths.13.11`).

### Phase 4: Full web semantic controls

- The dynamic text mirror and live-announcement delivery are implemented in
  the packaged browser runner. Extend this to semantic controls and actions,
  with roles and state synchronized to the canvas application.
- Decide how native DOM focus and action events replace synthetic text feedback
  for those controls, rather than replaying both channels for one interaction.
- Validate with assistive technology, not only DOM assertions.

### Phase 5: Remaining widget coverage

- Continue auditing tab-panel and pane-workspace hierarchy
  for names, state, focus and hierarchy coverage. Extend the role vocabulary
  where needed. Built-in Dialog presets, Tree, and multiline TextArea have metadata.

### Phase 6: Automated accessibility testing

- Extend rendered-widget and runtime coverage to every interactive widget,
  checking names, focus ownership, diffs, duplicate suppression, and color
  contrast in high-contrast mode.
- Collaborate with @AutoSponge on WCAG/ATAG/WCAG2ICT validation.

---

## Contributing

Accessibility improvements are welcome. Key areas where help is needed:

- **AccessKit integration** -- Rust experience with AccessKit's tree
  update API.
- **Web proxy layer** -- semantic controls, actions, and assistive-technology
  interoperability beyond the delivered text bridge.
- **Widget metadata** -- add `Accessible` or stateful render-path metadata
  to remaining widgets; see `input.rs`, `list.rs`, and `modal/dialog.rs`.
- **Testing** -- screen reader testing on Windows (NVDA/JAWS), macOS
  (VoiceOver), and Linux (Orca).

See the `ftui-a11y` crate's doc comments and tests for examples of
building accessibility trees and verifying diff output.
