#![no_main]

use arbitrary::Arbitrary;
use ftui_text::bidi::{BidiSegment, Direction, ParagraphDirection, reorder, resolve_levels};
use ftui_text::editor::Editor;
use libfuzzer_sys::fuzz_target;

#[derive(Debug, Arbitrary)]
enum EditorOp {
    InsertChar(char),
    InsertAscii(u8),
    InsertRtl,
    InsertNewline,
    DeleteBackward,
    DeleteForward,
    DeleteWordBackward,
    DeleteWordForward,
    MoveLeft,
    MoveRight,
    MoveUp,
    MoveDown,
    MoveWordLeft,
    MoveWordRight,
    MoveLineStart,
    MoveLineEnd,
    ToggleVisualBidi(bool),
    Undo,
    Redo,
}

#[derive(Debug, Arbitrary)]
struct BidiEditorInput {
    initial: String,
    visual_bidi: bool,
    rtl_base: bool,
    ops: Vec<EditorOp>,
}

fuzz_target!(|input: BidiEditorInput| {
    let initial: String = input.initial.chars().take(256).collect();

    // Fuzz standalone UAX #9 BiDi analysis & cursor mappings.
    let base = if input.rtl_base {
        Some(Direction::Rtl)
    } else {
        Some(Direction::Ltr)
    };
    let info = BidiSegment::new(&initial, base);
    let len = info.len();
    for pos in 0..=len.min(64) {
        let vis = info.visual_cursor_pos(pos);
        let _ = info.logical_cursor_pos(vis);
        let _ = info.move_left(pos);
        let _ = info.move_right(pos);
    }
    let dir = if input.rtl_base {
        ParagraphDirection::Rtl
    } else {
        ParagraphDirection::Auto
    };
    let _ = reorder(&initial, dir);
    let _ = resolve_levels(&initial, dir);

    // Fuzz visual-order BiDi editor state machine.
    let mut editor = Editor::with_text(&initial);
    editor.set_visual_bidi(input.visual_bidi);
    for op in input.ops.into_iter().take(64) {
        match op {
            EditorOp::InsertChar(ch) => editor.insert_char(ch),
            EditorOp::InsertAscii(b) => editor.insert_char(char::from(b % 95 + 32)),
            EditorOp::InsertRtl => editor.insert_text("مرحبا שלום"),
            EditorOp::InsertNewline => editor.insert_newline(),
            EditorOp::DeleteBackward => {
                let _ = editor.delete_backward();
            }
            EditorOp::DeleteForward => {
                let _ = editor.delete_forward();
            }
            EditorOp::DeleteWordBackward => {
                let _ = editor.delete_word_backward();
            }
            EditorOp::DeleteWordForward => {
                let _ = editor.delete_word_forward();
            }
            EditorOp::MoveLeft => editor.move_left(),
            EditorOp::MoveRight => editor.move_right(),
            EditorOp::MoveUp => editor.move_up(),
            EditorOp::MoveDown => editor.move_down(),
            EditorOp::MoveWordLeft => editor.move_word_left(),
            EditorOp::MoveWordRight => editor.move_word_right(),
            EditorOp::MoveLineStart => editor.move_to_line_start(),
            EditorOp::MoveLineEnd => editor.move_to_line_end(),
            EditorOp::ToggleVisualBidi(enabled) => editor.set_visual_bidi(enabled),
            EditorOp::Undo => {
                let _ = editor.undo();
            }
            EditorOp::Redo => {
                let _ = editor.redo();
            }
        }
    }
    let _ = editor.text();
});
