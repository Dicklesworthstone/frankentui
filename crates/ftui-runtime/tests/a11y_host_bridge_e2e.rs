#![forbid(unsafe_code)]

//! End-to-end tests for the local Assistive-Technology host-adapter bridge
//! (`ftui-a11y-bridge-v1`) wired through `ftui_runtime::Program`.
//!
//! Covers:
//! 1. Navigation & focus updates (`focus` action -> `action_ack` + `tree_update` + `focus_changed`).
//! 2. Editable input & selection (`set_value` + `set_selection`, quiet editing semantics).
//! 3. Modal open & dismissal restoring caller focus (`activate` -> dialog -> `dismiss` -> focus restored).
//! 4. Command palette query & execution (`set_value` + `activate` -> polite status announcement).
//! 5. Polite & assertive live announcements + `reduced_motion` preference filtering.
//! 6. Real Unix domain socket transport (`0o600`, `hello` + `tree_snapshot`, live actions,
//!    disconnect & reconnect resync, malformed/oversized/unknown/disabled rejection without
//!    echoing untrusted input, clean `shutdown` packet).
//! 7. Bounded backpressure under rapid updates without blocking `Program` and preserving
//!    urgent assertive announcements ahead of stale polite updates.
//! 8. Disabled mode (`a11y_bridge: None` -> zero bridge overhead/stats).
//! 9. Channel isolation with a unique secret canary: delivered over the local AT bridge while
//!    100% absent from captured tracing events, terminal log bytes, and default evidence JSONL.

use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ftui_a11y::node::{A11yNodeInfo, A11yRole, LiveRegion};
use ftui_a11y::tree::ScreenReaderPolicy;
use ftui_core::event::Event;
use ftui_core::geometry::Rect;
use ftui_core::terminal_capabilities::TerminalCapabilities;
use ftui_render::frame::Frame;
use ftui_runtime::{
    A11Y_BRIDGE_SCHEMA_VERSION, A11yAction, A11yActionOutcome, A11yActionRequest,
    A11yBridgeChannel, A11yBridgeConfig, A11yBridgeErrorCode, A11yBridgeLimits,
    AccessibilityPreferences, Cmd, EvidenceSinkConfig, Model, Program, ProgramConfig, ScreenMode,
    TerminalPresenter, TerminalWriter, UiAnchor,
};
use serde_json::Value;

// ── Node IDs for the interactive AT workbench model ────────────────────

const ROOT_ID: u64 = 100;
const NAV_HOME_ID: u64 = 101;
const NAV_SETTINGS_ID: u64 = 102;
const INPUT_ID: u64 = 103;
const OPEN_MODAL_BTN_ID: u64 = 104;
const OPEN_PALETTE_BTN_ID: u64 = 105;
const DISABLED_BTN_ID: u64 = 106;
const POLITE_STATUS_ID: u64 = 107;
const ASSERTIVE_ALERT_ID: u64 = 108;
const MODAL_DIALOG_ID: u64 = 200;
const MODAL_CONFIRM_ID: u64 = 201;
const PALETTE_DIALOG_ID: u64 = 300;
const PALETTE_QUERY_ID: u64 = 301;
const PALETTE_CMD_EXPORT_ID: u64 = 302;
const QUIT_BTN_ID: u64 = 400;

#[derive(Debug, Clone)]
enum WorkbenchMsg {
    Event,
    PoliteBurst(u32),
    AssertiveAlert(String),
}

impl From<Event> for WorkbenchMsg {
    fn from(_: Event) -> Self {
        Self::Event
    }
}

struct WorkbenchModel {
    focused_id: u64,
    saved_focus_before_overlay: Option<u64>,
    input_value: String,
    selection: (usize, usize),
    modal_open: bool,
    palette_open: bool,
    palette_query: String,
    executed_commands: Vec<String>,
    polite_status: String,
    assertive_alert: Option<String>,
    offscreen_secret_note: Option<String>,
}

impl WorkbenchModel {
    fn new() -> Self {
        Self {
            focused_id: NAV_HOME_ID,
            saved_focus_before_overlay: None,
            input_value: String::from("initial"),
            selection: (0, 0),
            modal_open: false,
            palette_open: false,
            palette_query: String::new(),
            executed_commands: Vec::new(),
            polite_status: String::from("Ready"),
            assertive_alert: None,
            offscreen_secret_note: None,
        }
    }
}

impl Model for WorkbenchModel {
    type Message = WorkbenchMsg;

    fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
        match msg {
            WorkbenchMsg::Event => Cmd::none(),
            WorkbenchMsg::PoliteBurst(seq) => {
                self.polite_status = format!("Background refresh #{seq}");
                Cmd::none()
            }
            WorkbenchMsg::AssertiveAlert(text) => {
                self.assertive_alert = Some(text);
                Cmd::none()
            }
        }
    }

    fn on_accessibility_action(
        &mut self,
        request: A11yActionRequest,
    ) -> (A11yActionOutcome, Cmd<Self::Message>) {
        match (request.target_id, request.action) {
            (
                id @ (NAV_HOME_ID
                | NAV_SETTINGS_ID
                | INPUT_ID
                | OPEN_MODAL_BTN_ID
                | OPEN_PALETTE_BTN_ID
                | MODAL_CONFIRM_ID
                | PALETTE_QUERY_ID
                | PALETTE_CMD_EXPORT_ID
                | QUIT_BTN_ID),
                A11yAction::Focus,
            ) => {
                self.focused_id = id;
                (A11yActionOutcome::Applied, Cmd::none())
            }
            (INPUT_ID, A11yAction::SetValue { value }) => {
                let len = value.chars().count();
                self.input_value = value;
                self.selection = (len, len);
                self.focused_id = INPUT_ID;
                (A11yActionOutcome::Applied, Cmd::none())
            }
            (INPUT_ID, A11yAction::SetSelection { anchor, focus }) => {
                let max = self.input_value.chars().count();
                self.selection = (anchor.min(max), focus.min(max));
                self.focused_id = INPUT_ID;
                (A11yActionOutcome::Applied, Cmd::none())
            }
            (OPEN_MODAL_BTN_ID, A11yAction::Activate) => {
                self.saved_focus_before_overlay = Some(self.focused_id);
                self.modal_open = true;
                self.focused_id = MODAL_CONFIRM_ID;
                (A11yActionOutcome::Applied, Cmd::none())
            }
            (MODAL_DIALOG_ID | MODAL_CONFIRM_ID, A11yAction::Dismiss) if self.modal_open => {
                self.modal_open = false;
                if let Some(prev) = self.saved_focus_before_overlay.take() {
                    self.focused_id = prev;
                }
                self.polite_status = String::from("Dialog dismissed");
                (A11yActionOutcome::Applied, Cmd::none())
            }
            (MODAL_CONFIRM_ID, A11yAction::Activate) if self.modal_open => {
                self.modal_open = false;
                if let Some(prev) = self.saved_focus_before_overlay.take() {
                    self.focused_id = prev;
                }
                self.polite_status = String::from("Modal confirmed");
                (A11yActionOutcome::Applied, Cmd::none())
            }
            (OPEN_PALETTE_BTN_ID, A11yAction::Activate) => {
                self.saved_focus_before_overlay = Some(self.focused_id);
                self.palette_open = true;
                self.palette_query.clear();
                self.focused_id = PALETTE_QUERY_ID;
                (A11yActionOutcome::Applied, Cmd::none())
            }
            (PALETTE_QUERY_ID, A11yAction::SetValue { value }) if self.palette_open => {
                self.palette_query = value;
                (A11yActionOutcome::Applied, Cmd::none())
            }
            (PALETTE_CMD_EXPORT_ID, A11yAction::Activate) if self.palette_open => {
                self.executed_commands.push("export_report".to_owned());
                self.palette_open = false;
                if let Some(prev) = self.saved_focus_before_overlay.take() {
                    self.focused_id = prev;
                }
                self.polite_status = String::from("Command executed: Export Report");
                (A11yActionOutcome::Applied, Cmd::none())
            }
            (PALETTE_DIALOG_ID | PALETTE_QUERY_ID, A11yAction::Dismiss) if self.palette_open => {
                self.palette_open = false;
                if let Some(prev) = self.saved_focus_before_overlay.take() {
                    self.focused_id = prev;
                }
                (A11yActionOutcome::Applied, Cmd::none())
            }
            (QUIT_BTN_ID, A11yAction::Activate) => (A11yActionOutcome::Applied, Cmd::quit()),
            (NAV_HOME_ID, A11yAction::SetValue { .. }) => (
                A11yActionOutcome::Rejected {
                    code: A11yBridgeErrorCode::ActionUnsupported,
                    message: "navigation tab is not editable".to_owned(),
                },
                Cmd::none(),
            ),
            _ => (A11yActionOutcome::Ignored, Cmd::none()),
        }
    }

    fn view(&self, frame: &mut Frame) {
        let root =
            A11yNodeInfo::new(ROOT_ID, A11yRole::Window, Rect::new(0, 0, 80, 24)).with_name("App");
        frame.with_a11y_scope(root, |frame| {
            let mut home = A11yNodeInfo::new(NAV_HOME_ID, A11yRole::Tab, Rect::new(0, 0, 10, 1))
                .with_name("Home");
            home.state.focused = self.focused_id == NAV_HOME_ID;
            home.state.selected = self.focused_id == NAV_HOME_ID;
            frame.push_a11y(home);

            let mut settings =
                A11yNodeInfo::new(NAV_SETTINGS_ID, A11yRole::Tab, Rect::new(11, 0, 12, 1))
                    .with_name("Settings");
            settings.state.focused = self.focused_id == NAV_SETTINGS_ID;
            settings.state.selected = self.focused_id == NAV_SETTINGS_ID;
            frame.push_a11y(settings);

            let mut input =
                A11yNodeInfo::new(INPUT_ID, A11yRole::TextInput, Rect::new(0, 2, 40, 1))
                    .with_name("Document Title")
                    .with_description(format!(
                        "selection {}:{}",
                        self.selection.0, self.selection.1
                    ));
            input.state.focused = self.focused_id == INPUT_ID;
            input.state.value_text = Some(self.input_value.clone());
            frame.push_a11y(input);

            let mut modal_btn =
                A11yNodeInfo::new(OPEN_MODAL_BTN_ID, A11yRole::Button, Rect::new(0, 4, 18, 1))
                    .with_name("Open Dialog");
            modal_btn.state.focused = self.focused_id == OPEN_MODAL_BTN_ID;
            frame.push_a11y(modal_btn);

            let mut palette_btn = A11yNodeInfo::new(
                OPEN_PALETTE_BTN_ID,
                A11yRole::Button,
                Rect::new(20, 4, 20, 1),
            )
            .with_name("Command Palette");
            palette_btn.state.focused = self.focused_id == OPEN_PALETTE_BTN_ID;
            frame.push_a11y(palette_btn);

            let mut disabled_btn =
                A11yNodeInfo::new(DISABLED_BTN_ID, A11yRole::Button, Rect::new(42, 4, 14, 1))
                    .with_name("Locked Action");
            disabled_btn.state.disabled = true;
            frame.push_a11y(disabled_btn);

            let mut quit_btn =
                A11yNodeInfo::new(QUIT_BTN_ID, A11yRole::Button, Rect::new(58, 4, 8, 1))
                    .with_name("Quit");
            quit_btn.state.focused = self.focused_id == QUIT_BTN_ID;
            frame.push_a11y(quit_btn);

            let status =
                A11yNodeInfo::new(POLITE_STATUS_ID, A11yRole::Label, Rect::new(0, 22, 80, 1))
                    .with_name(self.polite_status.clone())
                    .with_live_region(LiveRegion::Polite);
            frame.push_a11y(status);

            if let Some(ref alert) = self.assertive_alert {
                let alert_node =
                    A11yNodeInfo::new(ASSERTIVE_ALERT_ID, A11yRole::Label, Rect::new(0, 23, 80, 1))
                        .with_name(alert.clone())
                        .with_live_region(LiveRegion::Assertive);
                frame.push_a11y(alert_node);
            }

            if let Some(ref secret) = self.offscreen_secret_note {
                let secret_node = A11yNodeInfo::new(999, A11yRole::Label, Rect::new(0, 21, 80, 1))
                    .with_name(secret.clone())
                    .with_live_region(LiveRegion::Polite);
                frame.push_a11y(secret_node);
            }

            if self.modal_open {
                let modal =
                    A11yNodeInfo::new(MODAL_DIALOG_ID, A11yRole::Dialog, Rect::new(10, 6, 40, 8))
                        .with_name("Confirm Changes");
                frame.with_a11y_scope(modal, |frame| {
                    let mut confirm = A11yNodeInfo::new(
                        MODAL_CONFIRM_ID,
                        A11yRole::Button,
                        Rect::new(14, 10, 12, 1),
                    )
                    .with_name("Confirm");
                    confirm.state.focused = self.focused_id == MODAL_CONFIRM_ID;
                    frame.push_a11y(confirm);
                });
            }

            if self.palette_open {
                let palette = A11yNodeInfo::new(
                    PALETTE_DIALOG_ID,
                    A11yRole::Dialog,
                    Rect::new(10, 6, 50, 10),
                )
                .with_name("Command Palette");
                frame.with_a11y_scope(palette, |frame| {
                    let mut query = A11yNodeInfo::new(
                        PALETTE_QUERY_ID,
                        A11yRole::TextInput,
                        Rect::new(12, 7, 46, 1),
                    )
                    .with_name("Search commands");
                    query.state.focused = self.focused_id == PALETTE_QUERY_ID;
                    query.state.value_text = Some(self.palette_query.clone());
                    frame.push_a11y(query);

                    if self.palette_query.is_empty()
                        || "export report".contains(&self.palette_query.to_ascii_lowercase())
                    {
                        let mut cmd_item = A11yNodeInfo::new(
                            PALETTE_CMD_EXPORT_ID,
                            A11yRole::MenuItem,
                            Rect::new(12, 9, 46, 1),
                        )
                        .with_name("Export Report");
                        cmd_item.state.focused = self.focused_id == PALETTE_CMD_EXPORT_ID;
                        frame.push_a11y(cmd_item);
                    }
                });
            }
        });
        frame.set_a11y_focused(Some(self.focused_id));
    }
}

fn parse_json(line: &str) -> Value {
    serde_json::from_str(line).unwrap_or_else(|e| panic!("invalid JSON packet `{line}`: {e}"))
}

#[derive(Clone, Default)]
struct SharedWriter(Arc<Mutex<Vec<u8>>>);

impl io::Write for SharedWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn in_process_bridge_covers_navigation_editing_modal_palette_and_reduced_motion() {
    let (channel, client) = A11yBridgeChannel::pair(A11yBridgeLimits::default());
    let config = ProgramConfig::fullscreen()
        .with_a11y_bridge(A11yBridgeConfig::in_process("workbench", channel));
    let mut program = Program::new_headless(WorkbenchModel::new(), config).expect("program");
    program
        .init_headless(Duration::from_millis(50))
        .expect("init");

    let initial = client.drain_lines();
    assert_eq!(initial.len(), 2, "expected hello + initial tree_snapshot");
    let hello = parse_json(&initial[0]);
    assert_eq!(hello["schema_version"], A11Y_BRIDGE_SCHEMA_VERSION);
    assert_eq!(hello["kind"], "hello");
    assert_eq!(hello["app_name"], "workbench");

    let snap = parse_json(&initial[1]);
    assert_eq!(snap["kind"], "tree_snapshot");
    assert_eq!(snap["focus_id"], NAV_HOME_ID.to_string());

    // 1. Navigation via focus action
    client.send_raw_line(&format!(
        r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"action","request_id":1,"target_id":{NAV_SETTINGS_ID},"action":"focus"}}"#
    ));
    program
        .step_headless_a11y_actions(Duration::from_millis(50))
        .expect("focus step");
    let nav_packets: Vec<Value> = client.drain_lines().iter().map(|l| parse_json(l)).collect();
    assert!(
        nav_packets.iter().any(|p| p["kind"] == "action_ack"
            && p["request_id"] == "1"
            && p["status"] == "applied"),
        "expected applied action_ack, got {nav_packets:?}"
    );
    let nav_update = nav_packets
        .iter()
        .find(|p| p["kind"] == "tree_update")
        .expect("tree_update after focus");
    assert_eq!(nav_update["focus_id"], NAV_SETTINGS_ID.to_string());
    assert!(
        nav_update["announcements"]
            .as_array()
            .expect("announcements array")
            .iter()
            .any(|a| a["reason"] == "focus_changed"
                && a["text"].as_str().unwrap_or("").contains("Settings")),
        "expected focus_changed announcement for Settings, got {nav_update}"
    );

    // 2. Editable input set_value + set_selection
    client.send_raw_line(&format!(
        r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"action","request_id":2,"target_id":{INPUT_ID},"action":"set_value","value":"Quarterly Review"}}"#
    ));
    client.send_raw_line(&format!(
        r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"action","request_id":3,"target_id":{INPUT_ID},"action":"set_selection","anchor":0,"focus":9}}"#
    ));
    program
        .step_headless_a11y_actions(Duration::from_millis(50))
        .expect("edit step");
    let edit_packets: Vec<Value> = client.drain_lines().iter().map(|l| parse_json(l)).collect();
    assert!(
        edit_packets
            .iter()
            .any(|p| p["kind"] == "action_ack" && p["request_id"] == "2")
    );
    assert!(
        edit_packets
            .iter()
            .any(|p| p["kind"] == "action_ack" && p["request_id"] == "3")
    );
    let edit_update = edit_packets
        .iter()
        .find(|p| p["kind"] == "tree_update")
        .expect("tree_update after edit");
    let input_id_str = INPUT_ID.to_string();
    let input_node = edit_update["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .find(|n| n["id"].as_str() == Some(input_id_str.as_str()))
        .expect("input node");
    assert_eq!(input_node["state"]["value_text"], "Quarterly Review");
    assert_eq!(input_node["description"], "selection 0:9");

    // 3. Modal open & dismiss restores caller focus (INPUT_ID)
    client.send_raw_line(&format!(
        r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"action","request_id":4,"target_id":{OPEN_MODAL_BTN_ID},"action":"activate"}}"#
    ));
    program
        .step_headless_a11y_actions(Duration::from_millis(50))
        .expect("open modal");
    let modal_packets: Vec<Value> = client.drain_lines().iter().map(|l| parse_json(l)).collect();
    let modal_update = modal_packets
        .iter()
        .find(|p| p["kind"] == "tree_update")
        .expect("modal tree_update");
    assert_eq!(modal_update["focus_id"], MODAL_CONFIRM_ID.to_string());

    client.send_raw_line(&format!(
        r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"action","request_id":5,"target_id":{MODAL_DIALOG_ID},"action":"dismiss"}}"#
    ));
    program
        .step_headless_a11y_actions(Duration::from_millis(50))
        .expect("dismiss modal");
    let restore_packets: Vec<Value> = client.drain_lines().iter().map(|l| parse_json(l)).collect();
    let restore_update = restore_packets
        .iter()
        .find(|p| p["kind"] == "tree_update")
        .expect("restore tree_update");
    assert_eq!(
        restore_update["focus_id"],
        INPUT_ID.to_string(),
        "dismissing modal must restore focus back to INPUT_ID"
    );

    // 4. Command palette query + activation
    client.send_raw_line(&format!(
        r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"action","request_id":6,"target_id":{OPEN_PALETTE_BTN_ID},"action":"activate"}}"#
    ));
    program
        .step_headless_a11y_actions(Duration::from_millis(50))
        .expect("open palette");
    let _ = client.drain_lines();

    client.send_raw_line(&format!(
        r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"action","request_id":7,"target_id":{PALETTE_QUERY_ID},"action":"set_value","value":"export"}}"#
    ));
    program
        .step_headless_a11y_actions(Duration::from_millis(50))
        .expect("filter palette");
    let _ = client.drain_lines();

    client.send_raw_line(&format!(
        r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"action","request_id":8,"target_id":{PALETTE_CMD_EXPORT_ID},"action":"activate"}}"#
    ));
    program
        .step_headless_a11y_actions(Duration::from_millis(50))
        .expect("run command");
    let cmd_packets: Vec<Value> = client.drain_lines().iter().map(|l| parse_json(l)).collect();
    let cmd_update = cmd_packets
        .iter()
        .find(|p| p["kind"] == "tree_update")
        .expect("palette execute tree_update");
    assert_eq!(cmd_update["focus_id"], INPUT_ID.to_string());
    assert!(
        cmd_update["announcements"]
            .as_array()
            .expect("announcements")
            .iter()
            .any(|a| a["urgency"] == "polite"
                && a["text"].as_str().unwrap_or("").contains("Export Report")),
        "expected polite status announcement after command execution, got {cmd_update}"
    );
    assert_eq!(program.model().executed_commands, vec!["export_report"]);

    // 5. Reduced-motion preference downgrades motion-like assertive live announcements to polite
    program.set_a11y_preferences(AccessibilityPreferences::none().with_reduced_motion(true));
    program
        .model_mut()
        .assertive_alert
        .replace("Disk space low".to_owned());
    program.step_headless_frame().expect("assertive frame");
    let rm_packets: Vec<Value> = client.drain_lines().iter().map(|l| parse_json(l)).collect();
    let rm_update = rm_packets
        .iter()
        .find(|p| p["kind"] == "tree_update")
        .expect("reduced motion tree_update");
    assert_eq!(rm_update["preferences"]["reduced_motion"], true);
    assert!(
        rm_update["announcements"]
            .as_array()
            .expect("announcements")
            .iter()
            .any(|a| a["urgency"] == "polite"
                && a["text"].as_str().unwrap_or("").contains("Disk space low")),
        "reduced_motion should downgrade LiveRegionAdded assertive urgency to polite: {rm_update}"
    );

    // 6. Runtime rejects disabled & unknown targets and model rejects unsupported actions
    client.send_raw_line(&format!(
        r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"action","request_id":9,"target_id":{DISABLED_BTN_ID},"action":"activate"}}"#
    ));
    client.send_raw_line(&format!(
        r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"action","request_id":10,"target_id":999999,"action":"focus"}}"#
    ));
    client.send_raw_line(&format!(
        r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"action","request_id":11,"target_id":{NAV_HOME_ID},"action":"set_value","value":"nope"}}"#
    ));
    program
        .step_headless_a11y_actions(Duration::from_millis(50))
        .expect("rejections");
    let err_packets: Vec<Value> = client.drain_lines().iter().map(|l| parse_json(l)).collect();
    assert!(err_packets.iter().any(|p| p["kind"] == "action_error"
        && p["request_id"] == "9"
        && p["code"] == "target_disabled"));
    assert!(err_packets.iter().any(|p| p["kind"] == "action_error"
        && p["request_id"] == "10"
        && p["code"] == "unknown_target"));
    assert!(err_packets.iter().any(|p| {
        p["kind"] == "action_error" && p["request_id"] == "11" && p["code"] == "action_unsupported"
    }));

    program.shutdown_headless().expect("shutdown");
    let shutdown_packets: Vec<Value> = client.drain_lines().iter().map(|l| parse_json(l)).collect();
    assert!(
        shutdown_packets.iter().any(|p| p["kind"] == "shutdown"),
        "expected shutdown packet on bridge close"
    );
}

#[test]
fn bounded_backpressure_preserves_urgent_assertive_announcements_without_blocking() {
    let limits = A11yBridgeLimits {
        max_outbound_queue: 4,
        ..A11yBridgeLimits::default()
    };
    let (channel, client) = A11yBridgeChannel::pair(limits);
    let config = ProgramConfig::fullscreen().with_a11y_bridge(
        A11yBridgeConfig::in_process("backpressure", channel).with_limits(limits),
    );
    let mut program = Program::new_headless(WorkbenchModel::new(), config).expect("program");
    program
        .init_headless(Duration::from_millis(50))
        .expect("init");
    let _ = client.drain_lines();

    // Emit one assertive alert (urgent), then flood 60 polite updates while the client is stalled.
    let _ = program
        .model_mut()
        .update(WorkbenchMsg::AssertiveAlert("CRITICAL BATTERY".to_owned()));
    program.step_headless_frame().expect("assertive frame");

    for seq in 1..=60 {
        let _ = program.model_mut().update(WorkbenchMsg::PoliteBurst(seq));
        program.step_headless_frame().expect("polite burst frame");
    }

    let stats = program
        .accessibility_bridge_stats()
        .expect("bridge stats present");
    assert!(
        stats.outbound_dropped >= 50,
        "expected bounded eviction under stalled client, got {stats:?}"
    );

    let retained: Vec<Value> = client.drain_lines().iter().map(|l| parse_json(l)).collect();
    assert!(
        retained.len() <= 4,
        "outbound queue must never exceed configured cap"
    );
    assert!(
        retained.iter().any(|pkt| {
            pkt["announcements"].as_array().is_some_and(|arr| {
                arr.iter().any(|a| {
                    a["urgency"] == "assertive"
                        && a["text"]
                            .as_str()
                            .unwrap_or("")
                            .contains("CRITICAL BATTERY")
                })
            })
        }),
        "urgent assertive announcement must survive polite backpressure flood: {retained:?}"
    );
    assert!(
        retained
            .iter()
            .any(|pkt| pkt["bridge_dropped_count"].as_u64().unwrap_or(0) > 0),
        "wire packet must report bridge_dropped_count > 0: {retained:?}"
    );

    program.shutdown_headless().expect("shutdown");
}

#[test]
fn disabled_mode_keeps_bridge_absent_and_zero_sockets() {
    let config = ProgramConfig::fullscreen().with_accessibility(ScreenReaderPolicy::default());
    let mut program = Program::new_headless(WorkbenchModel::new(), config).expect("program");
    program
        .init_headless(Duration::from_millis(50))
        .expect("init");
    assert!(program.accessibility_bridge_stats().is_none());
    program.shutdown_headless().expect("shutdown");
}

#[test]
fn secret_canary_stays_isolated_to_bridge_and_never_leaks_to_tracing_terminal_or_default_evidence()
{
    use tracing_subscriber::layer::SubscriberExt;

    const CANARY: &str = "CANARY-A11Y-SECRET-9f3c";

    #[derive(Clone, Default)]
    struct TracingCapture(Arc<Mutex<Vec<String>>>);

    struct FieldVisitor(String);

    impl tracing::field::Visit for FieldVisitor {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.push_str(&format!(" {}={value:?}", field.name()));
        }
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            self.0.push_str(&format!(" {}={value}", field.name()));
        }
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for TracingCapture {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut visitor = FieldVisitor(event.metadata().target().to_owned());
            event.record(&mut visitor);
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(visitor.0);
        }
    }

    let captured_tracing = TracingCapture::default();
    let subscriber = tracing_subscriber::registry().with(captured_tracing.clone());

    let terminal_bytes = SharedWriter::default();
    let writer = TerminalWriter::new(
        terminal_bytes.clone(),
        ScreenMode::AltScreen,
        UiAnchor::Bottom,
        TerminalCapabilities::basic(),
    );
    let presenter = TerminalPresenter::new(writer);

    let evidence_path = std::env::temp_dir().join(format!(
        "ftui_a11y_isolation_{}_{}.jsonl",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));

    let (channel, client) = A11yBridgeChannel::pair(A11yBridgeLimits::default());
    let mut config = ProgramConfig::fullscreen()
        .with_a11y_bridge(A11yBridgeConfig::in_process("isolation-test", channel));
    config.evidence_sink = EvidenceSinkConfig::enabled_file(&evidence_path);
    config.accessibility_evidence_text = false;

    let mut model = WorkbenchModel::new();
    model.offscreen_secret_note = Some(format!("Private note {CANARY}"));

    tracing::subscriber::with_default(subscriber, || {
        let mut program =
            Program::new_headless_with_presenter(model, config, presenter).expect("program");
        program
            .init_headless(Duration::from_millis(50))
            .expect("init");
        // Also send a set_value containing the canary over the bridge to prove inbound action
        // tracing never echoes the editable value either.
        client.send_raw_line(&format!(
            r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"action","request_id":77,"target_id":{INPUT_ID},"action":"set_value","value":"edited {CANARY}"}}"#
        ));
        program
            .step_headless_a11y_actions(Duration::from_millis(50))
            .expect("apply edit");
        program.shutdown_headless().expect("shutdown");
    });

    // 1. Bridge packets MUST contain the canary (proving the local AT channel works).
    let bridge_lines = client.drain_lines();
    assert!(
        bridge_lines.iter().any(|l| l.contains(CANARY)),
        "expected secret canary on local AT bridge channel"
    );

    // 2. Captured tracing MUST NOT contain the canary anywhere.
    let traced = captured_tracing
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .join("\n");
    assert!(
        !traced.contains(CANARY),
        "secret canary leaked into tracing output: {traced}"
    );

    // 3. Terminal writer bytes MUST NOT contain the canary (node was never drawn to screen cells).
    let term_output = String::from_utf8_lossy(
        &terminal_bytes
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner),
    )
    .into_owned();
    assert!(
        !term_output.contains(CANARY),
        "secret canary leaked into terminal output bytes"
    );

    // 4. Default evidence JSONL (accessibility_evidence_text=false) MUST NOT contain the canary.
    let evidence_text = std::fs::read_to_string(&evidence_path).expect("read evidence jsonl");
    assert!(
        !evidence_text.contains(CANARY),
        "secret canary leaked into default evidence sink: {evidence_text}"
    );
}

#[cfg(unix)]
#[test]
fn real_unix_socket_bridge_roundtrip_reconnect_resync_and_malformed_rejection() {
    use ftui_runtime::{BackendFeatures, HeadlessEventSource, UnixA11yBridgeClient};
    use std::os::unix::fs::PermissionsExt;

    let base_dir = {
        let candidate = std::env::temp_dir();
        if candidate.as_os_str().len() <= 60 {
            candidate
        } else {
            std::path::PathBuf::from("/tmp")
        }
    };
    let socket_path = base_dir.join(format!(
        "ftui_a11y_{:x}_{:x}.sock",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));

    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let thread_socket_path = socket_path.clone();
    let run_handle = std::thread::spawn(move || {
        let events = HeadlessEventSource::new(80, 24, BackendFeatures::default());
        let writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            TerminalCapabilities::basic(),
        );
        let mut config = ProgramConfig::fullscreen().with_a11y_bridge(
            A11yBridgeConfig::unix_socket("unix-e2e", &thread_socket_path),
        );
        config.intercept_signals = false;
        config.job_control = false;
        config.poll_timeout = Duration::from_millis(5);

        let mut program = Program::with_event_source(
            WorkbenchModel::new(),
            events,
            BackendFeatures::default(),
            TerminalPresenter::new(writer),
            config,
        )
        .expect("start program with unix a11y bridge");
        let _ = ready_tx.send(());
        program.run()
    });

    ready_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("program bound unix a11y bridge socket");

    // Verify owner-only 0o600 permissions on the Unix domain socket.
    let mode = std::fs::metadata(&socket_path)
        .expect("socket metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "a11y bridge socket must be 0o600 owner-only");

    // Helper to wait for a packet matching a predicate.
    fn read_until(
        client: &mut UnixA11yBridgeClient,
        mut pred: impl FnMut(&Value) -> bool,
    ) -> Value {
        for _ in 0..200 {
            let line = client
                .read_line()
                .expect("read socket line")
                .expect("unexpected EOF before matching packet");
            let val = parse_json(&line);
            if pred(&val) {
                return val;
            }
        }
        panic!("timed out waiting for expected bridge packet");
    }

    // 1. First client connects -> receives hello + tree_snapshot.
    let mut client1 = UnixA11yBridgeClient::connect(&socket_path).expect("connect client 1");
    let hello1 = parse_json(
        &client1
            .read_line()
            .expect("read hello")
            .expect("hello line"),
    );
    assert_eq!(hello1["kind"], "hello");
    assert_eq!(hello1["app_name"], "unix-e2e");
    let snap1 = read_until(&mut client1, |v| v["kind"] == "tree_snapshot");
    assert_eq!(snap1["focus_id"], NAV_HOME_ID.to_string());

    // 2. Malformed & oversized inbound lines return structured action_error without echoing secrets
    //    and without crashing or disconnecting the session.
    const BAD_SECRET: &str = "UNTRUSTED-RAW-SECRET-777";
    client1
        .send_raw_line(&format!("not valid json {BAD_SECRET}"))
        .expect("send malformed");
    let err1 = read_until(&mut client1, |v| v["kind"] == "action_error");
    assert_eq!(err1["code"], "malformed_json");
    assert!(!err1.to_string().contains(BAD_SECRET));

    client1
        .send_raw_line(&"z".repeat(20_000))
        .expect("send oversized");
    let err2 = read_until(&mut client1, |v| {
        v["kind"] == "action_error" && v["code"] == "payload_too_large"
    });
    assert_eq!(err2["code"], "payload_too_large");

    // 3. Valid action after malformed input succeeds cleanly over the live socket.
    client1
        .send_raw_line(&format!(
            r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"action","request_id":21,"target_id":{INPUT_ID},"action":"set_value","value":"Live Socket Edit"}}"#
        ))
        .expect("send set_value");
    let ack = read_until(&mut client1, |v| {
        v["kind"] == "action_ack" && v["request_id"] == "21"
    });
    assert_eq!(ack["status"], "applied");
    let upd = read_until(&mut client1, |v| v["kind"] == "tree_update");
    assert_eq!(upd["focus_id"], INPUT_ID.to_string());

    // 4. Disconnect client 1 and reconnect client 2 -> fresh hello + resynced tree_snapshot!
    drop(client1);
    std::thread::sleep(Duration::from_millis(25));

    let mut client2 = UnixA11yBridgeClient::connect(&socket_path).expect("connect client 2");
    let hello2 = parse_json(&client2.read_line().expect("read hello2").expect("hello2"));
    assert_eq!(hello2["kind"], "hello");
    let snap2 = read_until(&mut client2, |v| v["kind"] == "tree_snapshot");
    assert_eq!(snap2["focus_id"], INPUT_ID.to_string());
    let input_id_str = INPUT_ID.to_string();
    let edited_node = snap2["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .find(|n| n["id"].as_str() == Some(input_id_str.as_str()))
        .expect("input node in resynced snapshot");
    assert_eq!(edited_node["state"]["value_text"], "Live Socket Edit");

    // 5. Activate Quit button over the socket -> Program exits cleanly and sends `shutdown`.
    client2
        .send_raw_line(&format!(
            r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"action","request_id":22,"target_id":{QUIT_BTN_ID},"action":"activate"}}"#
        ))
        .expect("send quit activate");
    let shutdown = read_until(&mut client2, |v| v["kind"] == "shutdown");
    assert_eq!(shutdown["kind"], "shutdown");

    run_handle
        .join()
        .expect("program thread panicked")
        .expect("program exited cleanly");

    // Socket file must be cleaned up on shutdown so restarting on the exact
    // same path succeeds without EADDRINUSE.
    assert!(
        !socket_path.exists(),
        "unix bridge socket must be unlinked on clean shutdown: {}",
        socket_path.display()
    );
    let mut host_restart = ftui_a11y::bridge::A11yBridgeHost::start(A11yBridgeConfig::unix_socket(
        "unix-restart",
        &socket_path,
    ))
    .expect("restarting bridge on exact same socket path must succeed without EADDRINUSE");
    host_restart.shutdown();
    assert!(!socket_path.exists());
}

#[cfg(unix)]
#[test]
fn unix_bridge_rejects_symlink_handles_second_client_and_sleeps_idle_in_poll() {
    use ftui_a11y::bridge::A11yBridgeHost;
    use ftui_runtime::UnixA11yBridgeClient;
    use std::io::Write as _;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::os::unix::net::UnixStream;

    let base_dir = std::path::PathBuf::from("/tmp");
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();

    // 1. Symlink refusal: must error without mutating target permissions.
    let target_file = base_dir.join(format!(
        "ftui_a11y_target_{:x}_{:x}",
        std::process::id(),
        nonce
    ));
    std::fs::write(&target_file, b"sentinel").expect("write target");
    std::fs::set_permissions(&target_file, std::fs::Permissions::from_mode(0o644))
        .expect("chmod target");
    let link_path = base_dir.join(format!(
        "ftui_a11y_link_{:x}_{:x}.sock",
        std::process::id(),
        nonce
    ));
    symlink(&target_file, &link_path).expect("create symlink");
    let err = A11yBridgeHost::start(A11yBridgeConfig::unix_socket("symlink-test", &link_path))
        .expect_err("symlink socket path must be rejected");
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    let target_mode = std::fs::metadata(&target_file)
        .expect("target metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        target_mode, 0o644,
        "rejected symlink bind must not alter symlink target permissions"
    );

    // 2. Start real Unix socket host and verify zero 200Hz busy-poll while idle.
    let socket_path = base_dir.join(format!(
        "ftui_a11y_sec_{:x}_{:x}.sock",
        std::process::id(),
        nonce
    ));
    let mut host = A11yBridgeHost::start(A11yBridgeConfig::unix_socket("sec-test", &socket_path))
        .expect("start unix host");
    std::thread::sleep(Duration::from_millis(20));
    let wakeups_before_idle = host.stats().worker_wakeups;
    std::thread::sleep(Duration::from_millis(120));
    let wakeups_after_idle = host.stats().worker_wakeups;
    assert!(
        wakeups_after_idle.saturating_sub(wakeups_before_idle) <= 2,
        "idle unix worker must sleep in poll(2), not 200Hz spin (before={wakeups_before_idle}, after={wakeups_after_idle})"
    );

    // 3. Connect client 1 (idle) then connect client 2 -> client 2 must receive
    //    deterministic `client_busy` action_error quickly instead of hanging forever.
    let mut client1 = UnixA11yBridgeClient::connect(&socket_path).expect("connect client 1");
    let hello1 = parse_json(&client1.read_line().expect("read hello1").expect("hello1"));
    assert_eq!(hello1["kind"], "hello");

    let mut client2 = UnixA11yBridgeClient::connect(&socket_path).expect("connect client 2");
    let busy_line = client2
        .read_line()
        .expect("read busy response")
        .expect("second client must receive client_busy error instead of hanging");
    let busy_json = parse_json(&busy_line);
    assert_eq!(busy_json["kind"], "action_error");
    assert_eq!(busy_json["code"], "client_busy");
    drop(client2);

    // 4. 4096-newline flood must stay bounded per tick without hanging shutdown.
    let mut raw_flood = UnixStream::connect(&socket_path).expect("connect flood test");
    drop(client1);
    std::thread::sleep(Duration::from_millis(15));
    // Reconnect raw stream as active client and write 4096 '\n' bytes in one burst.
    drop(raw_flood);
    let mut flood_stream = UnixStream::connect(&socket_path).expect("connect flood client");
    flood_stream
        .set_write_timeout(Some(Duration::from_millis(200)))
        .expect("write timeout");
    let _ = flood_stream.write_all(&[b'\n'; 4096]);
    std::thread::sleep(Duration::from_millis(30));

    // Host shutdown must complete promptly without deadlock and unlink socket.
    let shutdown_start = std::time::Instant::now();
    host.shutdown();
    assert!(
        shutdown_start.elapsed() < Duration::from_secs(2),
        "shutdown after newline flood must finish promptly"
    );
    assert!(!socket_path.exists());
}

#[test]
fn batch_topology_change_rerenders_before_validating_following_action_and_echoes_snapshot_id() {
    let (channel, client) = A11yBridgeChannel::pair(A11yBridgeLimits::default());
    let config = ProgramConfig::fullscreen()
        .with_a11y_bridge(A11yBridgeConfig::in_process("stale-batch", channel));
    let mut program = Program::new_headless(WorkbenchModel::new(), config).expect("headless");
    program
        .init_headless(Duration::from_millis(50))
        .expect("init");
    let _ = client.drain_lines();

    // 1. Correlated request_snapshot must echo request_id.
    client.send_raw_line(&format!(
        r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"request_snapshot","request_id":777}}"#
    ));
    program
        .step_headless_a11y_actions(Duration::from_millis(50))
        .expect("snapshot step");
    let snap_lines: Vec<Value> = client.drain_lines().iter().map(|l| parse_json(l)).collect();
    assert!(
        snap_lines
            .iter()
            .any(|v| v["kind"] == "tree_snapshot" && v["request_id"] == "777"),
        "request_snapshot must echo request_id 777: {snap_lines:?}"
    );

    // 2. Queue [activate(OPEN_MODAL_BTN_ID), activate(MODAL_CONFIRM_ID)] in one
    //    batch BEFORE the modal exists in `self.a11y_tree`. Because `Program`
    //    re-renders after topology-changing `Activate`, MODAL_CONFIRM_ID exists
    //    when action #2 is validated (instead of failing against a stale tree!).
    client.send_raw_line(&format!(
        r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"action","request_id":101,"target_id":{OPEN_MODAL_BTN_ID},"action":"activate"}}"#
    ));
    client.send_raw_line(&format!(
        r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"action","request_id":102,"target_id":{MODAL_CONFIRM_ID},"action":"activate"}}"#
    ));
    program
        .step_headless_a11y_actions(Duration::from_millis(50))
        .expect("multi-action topology step");
    let packets: Vec<Value> = client.drain_lines().iter().map(|l| parse_json(l)).collect();
    assert!(
        packets.iter().any(|v| v["kind"] == "action_ack"
            && v["request_id"] == "101"
            && v["status"] == "applied"),
        "expected modal open ack: {packets:?}"
    );
    assert!(
        packets.iter().any(|v| v["kind"] == "action_ack"
            && v["request_id"] == "102"
            && v["status"] == "applied"),
        "expected modal confirm ack after mid-batch re-render: {packets:?}"
    );
    assert!(
        !program.model().modal_open,
        "modal confirm action should have closed the newly opened modal"
    );
    program.shutdown_headless().expect("shutdown");
}

#[test]
fn headless_event_source_poll_does_not_busy_spin() {
    use ftui_backend::BackendEventSource;
    use ftui_runtime::{BackendFeatures, HeadlessEventSource};

    let mut source = HeadlessEventSource::new(80, 24, BackendFeatures::default());
    let start = std::time::Instant::now();
    let ready = source
        .poll_event(Duration::from_millis(20))
        .expect("headless poll");
    let elapsed = start.elapsed();
    assert!(!ready);
    assert!(
        elapsed >= Duration::from_millis(10),
        "HeadlessEventSource::poll_event must park instead of busy-spinning (elapsed={elapsed:?})"
    );
}
