#![no_main]

use arbitrary::Arbitrary;
use ftui_pty::ws_bridge::{ControlMessage, parse_control_message};
use libfuzzer_sys::fuzz_target;

#[derive(Debug, Arbitrary)]
enum StructuredControl {
    Resize { cols: i64, rows: i64 },
    FlowControl { output_consumed: i64 },
    Ping,
    Close,
    Unknown(String),
}

fuzz_target!(|data: &[u8]| {
    // 1. Raw arbitrary UTF-8 frame text.
    if let Ok(raw) = std::str::from_utf8(data) {
        if raw.len() <= 4096 {
            if let Ok(Some(ControlMessage::Resize { cols, rows })) = parse_control_message(raw) {
                assert!(cols > 0 && rows > 0, "accepted zero resize dimension");
            }
        }
    }

    // 2. Structure-aware control JSON generation.
    if let Ok(ctrl) = arbitrary::Unstructured::new(data).arbitrary::<StructuredControl>() {
        let json = match ctrl {
            StructuredControl::Resize { cols, rows } => {
                format!(r#"{{"type":"resize","cols":{cols},"rows":{rows}}}"#)
            }
            StructuredControl::FlowControl { output_consumed } => {
                format!(r#"{{"type":"flow_control","output_consumed":{output_consumed}}}"#)
            }
            StructuredControl::Ping => r#"{"type":"ping"}"#.to_string(),
            StructuredControl::Close => r#"{"type":"close"}"#.to_string(),
            StructuredControl::Unknown(ty) => {
                let escaped = serde_json::to_string(&ty).unwrap_or_else(|_| "\"\"".to_string());
                format!(r#"{{"type":{escaped}}}"#)
            }
        };
        if let Ok(Some(ControlMessage::Resize { cols, rows })) = parse_control_message(&json) {
            assert!(cols > 0 && rows > 0, "accepted zero resize dimension");
        }
    }
});
