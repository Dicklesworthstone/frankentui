#![no_main]

use arbitrary::Arbitrary;
use ftui_core::geometry::Rect;
use ftui_layout::pane::{PaneTree, PaneTreeSnapshot};
use ftui_layout::pane_persistent::VersionedPaneTree;
use libfuzzer_sys::fuzz_target;

#[derive(Debug, Arbitrary)]
struct PaneSnapshotInput {
    json_payload: String,
    width: u16,
    height: u16,
}

fuzz_target!(|data: &[u8]| {
    // 1. Direct raw UTF-8 JSON snapshot deserialization -> validation -> layout.
    if let Ok(raw_str) = std::str::from_utf8(data) {
        if raw_str.len() <= 4096 {
            if let Ok(snapshot) = serde_json::from_str::<PaneTreeSnapshot>(raw_str) {
                let _ = VersionedPaneTree::try_from_snapshot(&snapshot);
                if let Ok(tree) = PaneTree::from_snapshot(snapshot) {
                    let _ = tree.validate();
                    let _ = tree.solve_layout(Rect::new(0, 0, 120, 40));
                }
            }
        }
    }

    // 2. Structured Arbitrary input with varied viewport dimensions.
    if let Ok(input) = arbitrary::Unstructured::new(data).arbitrary::<PaneSnapshotInput>() {
        let w = input.width.clamp(1, 240);
        let h = input.height.clamp(1, 100);
        if input.json_payload.len() <= 4096 {
            if let Ok(snapshot) = serde_json::from_str::<PaneTreeSnapshot>(&input.json_payload) {
                let _ = VersionedPaneTree::try_from_snapshot(&snapshot);
                if let Ok(tree) = PaneTree::from_snapshot(snapshot) {
                    let _ = tree.validate();
                    let _ = tree.solve_layout(Rect::new(0, 0, w, h));
                }
            }
        }
    }
});
