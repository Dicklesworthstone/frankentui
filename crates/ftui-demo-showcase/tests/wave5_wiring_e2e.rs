#![forbid(unsafe_code)]

//! Wave 5 live showcase wiring, a11y, BiDi, Unicode search, and widget localization
//! end-to-end verification suite (bd-hv1k5.11, bd-hv1k5.15, bd-hv1k5.12).

use std::sync::Arc;

use ftui_a11y::node::A11yRole;
use ftui_a11y::tree::A11yTreeBuilder;
use ftui_core::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, Modifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ftui_core::geometry::Rect;
use ftui_demo_showcase::app::{AppModel, AppMsg, ScreenId};
use ftui_demo_showcase::screens::Screen;
use ftui_demo_showcase::screens::advanced_text_editor::AdvancedTextEditor;
use ftui_demo_showcase::screens::drag_drop::{DemoMode, DragDropDemo};
use ftui_demo_showcase::screens::forms_input::FormsInput;
use ftui_demo_showcase::screens::i18n_demo::I18nDemo;
use ftui_demo_showcase::screens::kanban_board::KanbanBoard;
use ftui_demo_showcase::screens::markdown_live_editor::MarkdownLiveEditor;
use ftui_demo_showcase::screens::mermaid_showcase::MermaidShowcaseScreen;
use ftui_demo_showcase::screens::widget_gallery::WidgetGallery;
use ftui_demo_showcase::screens::{line_contains_ignore_case, search_unicode_case_insensitive};
use ftui_render::cell::PackedRgba;
use ftui_render::frame::Frame;
use ftui_render::grapheme_pool::GraphemePool;
use ftui_runtime::program::Model;
use ftui_style::Style;
use ftui_widgets::command_palette::CommandPalette;
use ftui_widgets::constraint_overlay::ConstraintOverlay;
use ftui_widgets::debug_overlay::{
    DebugOverlay, DebugOverlayState, DebugOverlayStateful, DebugOverlayStatefulState,
};
use ftui_widgets::help::{Help, HelpEntry};
use ftui_widgets::inspector::{InspectorMode, InspectorOverlay, InspectorState, WidgetInfo};
use ftui_widgets::layout_debugger::{LayoutConstraints, LayoutDebugger, LayoutRecord};
use ftui_widgets::log_viewer::{LogViewer, LogViewerState, SearchConfig};
use ftui_widgets::modal::{Dialog, DialogResult, DialogState, ModalEasing};
use ftui_widgets::voi_debug_overlay::{VoiDebugOverlay, VoiOverlayData, VoiPosteriorSummary};
use ftui_widgets::{StatefulWidget, Widget};

fn key_event(code: KeyCode, modifiers: Modifiers) -> Event {
    Event::Key(KeyEvent {
        code,
        modifiers,
        kind: KeyEventKind::Press,
    })
}

fn mouse_event(kind: MouseEventKind, x: u16, y: u16) -> Event {
    Event::Mouse(MouseEvent::new(kind, x, y))
}

fn render_with_a11y(
    width: u16,
    height: u16,
    render_fn: impl FnOnce(&mut Frame<'_>),
) -> (ftui_render::buffer::Buffer, ftui_a11y::tree::A11yTree) {
    let mut pool = GraphemePool::new();
    let mut builder = A11yTreeBuilder::new();
    let buf = {
        let mut frame = Frame::new(width, height, &mut pool);
        frame.set_a11y(&mut builder);
        render_fn(&mut frame);
        frame.finish_a11y();
        frame.buffer
    };
    (buf, builder.build())
}

#[test]
fn drag_drop_mouse_keyboard_and_app_history_undo_redo() {
    let mut app = AppModel::new();
    app.current_screen = ScreenId::DragDrop;

    // Initial render caches list areas and hit grid.
    let mut pool = GraphemePool::new();
    let mut frame = Frame::new(100, 30, &mut pool);
    app.view(&mut frame);

    let orig_0 = app.screens.drag_drop.left_item_id(0).unwrap();
    let orig_1 = app.screens.drag_drop.left_item_id(1).unwrap();
    let orig_2 = app.screens.drag_drop.left_item_id(2).unwrap();

    // 1. Mouse drag in SortableList mode: drag row 0 down to row 2.
    let left_bounds = app
        .screens
        .drag_drop
        .focus_node_bounds(0)
        .expect("left list bounds populated");
    assert!(!left_bounds.is_empty());

    let _ = app.update(AppMsg::from(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        left_bounds.x + 2,
        left_bounds.y,
    )));
    let _ = app.update(AppMsg::from(mouse_event(
        MouseEventKind::Drag(MouseButton::Left),
        left_bounds.x + 2,
        left_bounds.y + 2,
    )));
    assert!(
        app.screens.drag_drop.is_mouse_dragging(),
        "mouse drag should be active during Drag(Left)"
    );

    // Render while dragging to exercise DragPreview overlay.
    let mut drag_frame = Frame::new(100, 30, &mut pool);
    app.view(&mut drag_frame);

    let _ = app.update(AppMsg::from(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        left_bounds.x + 2,
        left_bounds.y + 2,
    )));
    assert!(!app.screens.drag_drop.is_mouse_dragging());
    assert_eq!(app.screens.drag_drop.left_item_id(0), Some(orig_1));
    assert_eq!(app.screens.drag_drop.left_item_id(1), Some(orig_2));
    assert_eq!(app.screens.drag_drop.left_item_id(2), Some(orig_0));
    assert!(
        app.history.can_undo(),
        "AppModel::history must hold a real UndoableCmd after DragDrop mutation"
    );

    // 2. Undo via Ctrl+Z through AppModel::history -> restores exact original order.
    let _ = app.update(AppMsg::from(key_event(KeyCode::Char('z'), Modifiers::CTRL)));
    assert_eq!(app.screens.drag_drop.left_item_id(0), Some(orig_0));
    assert_eq!(app.screens.drag_drop.left_item_id(1), Some(orig_1));
    assert_eq!(app.screens.drag_drop.left_item_id(2), Some(orig_2));
    assert!(app.history.can_redo());

    // 3. Redo via Ctrl+Y -> reapplies the exact drag order.
    let _ = app.update(AppMsg::from(key_event(KeyCode::Char('y'), Modifiers::CTRL)));
    assert_eq!(app.screens.drag_drop.left_item_id(2), Some(orig_0));

    // 4. Cross-container mouse drag from left list into right list.
    app.screens.drag_drop.set_mode(DemoMode::CrossContainer);
    let mut cross_frame = Frame::new(100, 30, &mut pool);
    app.view(&mut cross_frame);
    let left_rect = app.screens.drag_drop.focus_node_bounds(0).unwrap();
    let right_rect = app.screens.drag_drop.focus_node_bounds(1).unwrap();
    assert!(!right_rect.is_empty());

    let left_before = app.screens.drag_drop.left_list_len();
    let right_before = app.screens.drag_drop.right_list_len();
    let moved_id = app.screens.drag_drop.left_item_id(0).unwrap();

    let _ = app.update(AppMsg::from(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        left_rect.x + 2,
        left_rect.y,
    )));
    let _ = app.update(AppMsg::from(mouse_event(
        MouseEventKind::Drag(MouseButton::Left),
        right_rect.x + 2,
        right_rect.y + 1,
    )));
    let _ = app.update(AppMsg::from(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        right_rect.x + 2,
        right_rect.y + 1,
    )));
    assert_eq!(app.screens.drag_drop.left_list_len(), left_before - 1);
    assert_eq!(app.screens.drag_drop.right_list_len(), right_before + 1);
    assert_eq!(app.screens.drag_drop.right_item_id(1), Some(moved_id));

    // 5. Keyboard drag drop actually mutates lists (not mock announcement-only).
    let mut kb_demo = DragDropDemo::new();
    kb_demo.set_mode(DemoMode::KeyboardDrag);
    let mut kb_frame = Frame::new(100, 30, &mut pool);
    kb_demo.view(&mut kb_frame, Rect::new(0, 0, 100, 30));
    let kb_orig_0 = kb_demo.left_item_id(0).unwrap();
    let _ = kb_demo.update(&key_event(KeyCode::Char(' '), Modifiers::NONE)); // pick up row 0
    let _ = kb_demo.update(&key_event(KeyCode::Down, Modifiers::NONE)); // navigate target
    let _ = kb_demo.update(&key_event(KeyCode::Down, Modifiers::NONE)); // navigate target
    let _ = kb_demo.update(&key_event(KeyCode::Enter, Modifiers::NONE)); // drop
    assert_ne!(
        kb_demo.left_item_id(0),
        Some(kb_orig_0),
        "keyboard drop must genuinely mutate list order"
    );

    eprintln!(
        "{{\"scenario\":\"drag_drop_live_and_undo\",\"seed\":0,\"mutations_verified\":5,\"a11y_node_count\":0,\"pass\":true}}"
    );
}

#[test]
fn widget_gallery_interactive_modal_dialog_lifecycle() {
    let mut gallery = WidgetGallery::new();
    gallery.set_section(7);
    assert!(gallery.modal_is_open());
    assert!(gallery.modal_last_result().is_none());

    // Tab focuses a button, Enter confirms OK and closes dialog.
    let _ = gallery.update(&key_event(KeyCode::Tab, Modifiers::NONE));
    assert!(gallery.modal_focused_button().is_some());
    let _ = gallery.update(&key_event(KeyCode::Enter, Modifiers::NONE));
    assert!(!gallery.modal_is_open());
    assert_eq!(gallery.modal_last_result(), Some(&DialogResult::Ok));

    // Render closed state safely, then press 'm' to reopen and Esc to dismiss.
    let mut pool = GraphemePool::new();
    let mut frame = Frame::new(120, 40, &mut pool);
    gallery.view(&mut frame, Rect::new(0, 0, 120, 40));

    let _ = gallery.update(&key_event(KeyCode::Char('m'), Modifiers::NONE));
    assert!(gallery.modal_is_open());
    let _ = gallery.update(&key_event(KeyCode::Escape, Modifiers::NONE));
    assert!(!gallery.modal_is_open());
    assert_eq!(gallery.modal_last_result(), Some(&DialogResult::Dismissed));

    eprintln!(
        "{{\"scenario\":\"widget_gallery_dialog\",\"seed\":0,\"mutations_verified\":4,\"a11y_node_count\":0,\"pass\":true}}"
    );
}

#[test]
fn app_stylesheet_overrides_visibly_render_in_chrome() {
    let app = AppModel::new();
    let custom_tab_bg = PackedRgba::rgb(12, 34, 56);
    let custom_status_bg = PackedRgba::rgb(65, 43, 21);
    let custom_border_fg = PackedRgba::rgb(200, 100, 50);

    app.stylesheet
        .define("chrome.tab_bar", Style::new().bg(custom_tab_bg));
    app.stylesheet
        .define("chrome.status_bar", Style::new().bg(custom_status_bg));
    app.stylesheet
        .define("chrome.content_border", Style::new().fg(custom_border_fg));

    let (buf, tree) = render_with_a11y(120, 30, |frame| app.view(frame));

    // Trailing empty cell of tab bar (row 0) and status bar (row 29) + border corner (row 1, col 0)
    assert_eq!(buf.get(119, 0).unwrap().bg, custom_tab_bg);
    assert_eq!(buf.get(119, 29).unwrap().bg, custom_status_bg);
    assert_eq!(buf.get(0, 1).unwrap().fg, custom_border_fg);

    // Chrome also emits semantic Tab + Toolbar a11y nodes.
    let tab_count = tree.nodes().filter(|n| n.role == A11yRole::Tab).count();
    let selected_tabs = tree
        .nodes()
        .filter(|n| n.role == A11yRole::Tab && n.state.selected)
        .count();
    let toolbar_count = tree.nodes().filter(|n| n.role == A11yRole::Toolbar).count();
    assert!(tab_count > 0, "tab bar must emit A11yRole::Tab nodes");
    assert_eq!(
        selected_tabs, 1,
        "exactly one tab should be marked selected"
    );
    assert_eq!(toolbar_count, 1, "status bar must emit A11yRole::Toolbar");

    eprintln!(
        "{{\"scenario\":\"stylesheet_and_chrome_a11y\",\"seed\":0,\"mutations_verified\":3,\"a11y_node_count\":{},\"pass\":true}}",
        tree.node_count()
    );
}

#[test]
fn canvas_screens_focus_managers_overlays_markdown_and_mermaid_emit_a11y() {
    // 1. Canvas aria_label across Dashboard, DataViz, Quake, VisualEffects.
    let mut app = AppModel::new();
    for (screen, expected_label) in [
        (ScreenId::Dashboard, "Plasma visual preview"),
        (ScreenId::DataViz, "Lissajous curve canvas"),
        (ScreenId::QuakeEasterEgg, "Quake E1M1 3D viewport"),
        (ScreenId::VisualEffects, "Visual effects canvas"),
    ] {
        app.current_screen = screen;
        let (_buf, tree) = render_with_a11y(140, 45, |frame| app.view(frame));
        let found = tree
            .nodes()
            .any(|n| n.name.as_deref() == Some(expected_label));
        assert!(
            found,
            "screen {screen:?} must emit Canvas aria_label '{expected_label}'"
        );
    }

    // 2. FocusManager real bounds + frame focus sync on FormsInput, KanbanBoard, DragDropDemo.
    let forms = FormsInput::new();
    let (_buf, forms_tree) = render_with_a11y(120, 35, |frame| {
        forms.view(frame, Rect::new(0, 0, 120, 35));
    });
    assert!(forms_tree.focused_id().is_some());
    assert!(
        !forms
            .focus_node_bounds(0x464F_524D_0000_0001)
            .unwrap()
            .is_empty(),
        "FormsInput focus bounds must be updated from real rendered layout"
    );

    let kanban = KanbanBoard::new();
    let (_buf, kanban_tree) = render_with_a11y(120, 35, |frame| {
        kanban.view(frame, Rect::new(0, 0, 120, 35));
    });
    let kanban_focused = kanban_tree
        .focused()
        .expect("KanbanBoard must delegate focus to active card ListItem");
    assert_eq!(kanban_focused.role, A11yRole::ListItem);
    assert_eq!(kanban_focused.parent, kanban.focused_a11y_id());
    assert!(
        !kanban_tree
            .node(kanban.focused_a11y_id().unwrap())
            .unwrap()
            .state
            .focused,
        "parent List must not also claim focus when an active card ListItem is focused"
    );
    assert!(!kanban.focus_node_bounds(0).unwrap().is_empty());

    let dnd = DragDropDemo::new();
    let (_buf, dnd_tree) = render_with_a11y(100, 30, |frame| {
        dnd.view(frame, Rect::new(0, 0, 100, 30));
    });
    let dnd_focused = dnd_tree
        .focused()
        .expect("DragDropDemo must delegate focus to active ListItem");
    assert_eq!(dnd_focused.role, A11yRole::ListItem);
    assert_eq!(dnd_focused.parent, dnd.focused_a11y_id());
    assert!(
        !dnd_tree
            .node(dnd.focused_a11y_id().unwrap())
            .unwrap()
            .state
            .focused,
        "parent List must not also claim focus when an active ListItem is focused"
    );
    assert!(!dnd.focus_node_bounds(0).unwrap().is_empty());

    // 3. All 5 visible overlays emit semantic a11y nodes.
    let mut debugger = LayoutDebugger::new();
    debugger.set_enabled(true);
    debugger.record(LayoutRecord::new(
        "root",
        Rect::new(0, 0, 40, 10),
        Rect::new(0, 0, 40, 10),
        LayoutConstraints::new(0, 40, 0, 10),
    ));
    let (_, c_tree) = render_with_a11y(60, 20, |frame| {
        ConstraintOverlay::new(&debugger).render(Rect::new(0, 0, 60, 20), frame);
    });
    assert!(!c_tree.is_empty(), "ConstraintOverlay must emit a11y nodes");

    let debug_state = DebugOverlayState::new();
    debug_state.set_enabled(true);
    let (_, d_tree) = render_with_a11y(60, 20, |frame| {
        DebugOverlay::new(Arc::clone(&debug_state)).render(Rect::new(0, 0, 60, 20), frame);
    });
    assert!(!d_tree.is_empty(), "DebugOverlay must emit a11y nodes");

    let (_, ds_tree) = render_with_a11y(60, 20, |frame| {
        let mut st = DebugOverlayStatefulState::new(LogViewerState::default());
        StatefulWidget::render(
            &DebugOverlayStateful::new(LogViewer::new(8), "InnerPanel", Arc::clone(&debug_state)),
            Rect::new(0, 0, 60, 20),
            frame,
            &mut st,
        );
    });
    assert!(
        !ds_tree.is_empty(),
        "DebugOverlayStateful must emit a11y nodes"
    );

    let mut insp = InspectorState::new();
    insp.mode = InspectorMode::WidgetBounds;
    insp.register_widget(WidgetInfo::new("RootBox", Rect::new(0, 0, 30, 10)));
    let (_, i_tree) = render_with_a11y(60, 20, |frame| {
        InspectorOverlay::new(&insp).render(Rect::new(0, 0, 60, 20), frame);
    });
    assert!(!i_tree.is_empty(), "InspectorOverlay must emit a11y nodes");

    let voi_data = VoiOverlayData {
        title: "VOI Diagnostics".into(),
        tick: Some(42),
        source: Some("test".into()),
        posterior: VoiPosteriorSummary {
            alpha: 1.0,
            beta: 1.0,
            mean: 0.5,
            variance: 0.08,
            expected_variance_after: 0.04,
            voi_gain: 0.04,
        },
        decision: None,
        observation: None,
        ledger: Vec::new(),
    };
    let (_, v_tree) = render_with_a11y(60, 20, |frame| {
        VoiDebugOverlay::new(voi_data).render(Rect::new(0, 0, 60, 20), frame);
    });
    assert!(!v_tree.is_empty(), "VoiDebugOverlay must emit a11y nodes");

    // 4. MarkdownLiveEditor & MermaidShowcaseScreen emit a11y nodes.
    let md = MarkdownLiveEditor::new();
    let (_, md_tree) = render_with_a11y(120, 40, |frame| {
        md.view(frame, Rect::new(0, 0, 120, 40));
    });
    assert!(
        md_tree.nodes().any(|n| {
            n.role == A11yRole::Group
                && n.description
                    .as_deref()
                    .is_some_and(|d| d.ends_with(" headings"))
        }),
        "MarkdownLiveEditor must emit MarkdownRenderer a11y nodes"
    );

    let mermaid = MermaidShowcaseScreen::new();
    let (_, mm_tree) = render_with_a11y(120, 40, |frame| {
        mermaid.view(frame, Rect::new(0, 0, 120, 40));
    });
    assert!(
        mm_tree.nodes().any(|n| {
            n.name
                .as_deref()
                .is_some_and(|name| name.contains("Mermaid"))
        }),
        "MermaidShowcaseScreen must emit Mermaid diagram a11y nodes"
    );

    // 5. Widget localization override hooks.
    let localized_dialog =
        Dialog::confirm("Confirmer ?", "Supprimer ?").with_confirm_labels("Valider", "Annuler");
    let (_, dlg_tree) = render_with_a11y(60, 20, |frame| {
        let mut st = DialogState::new();
        StatefulWidget::render(&localized_dialog, Rect::new(0, 0, 60, 20), frame, &mut st);
    });
    assert!(
        dlg_tree
            .nodes()
            .any(|n| n.name.as_deref() == Some("Valider")),
        "Dialog::with_confirm_labels must override OK button label"
    );
    assert!(
        dlg_tree
            .nodes()
            .any(|n| n.name.as_deref() == Some("Annuler")),
        "Dialog::with_confirm_labels must override Cancel button label"
    );

    let localized_help = Help::new()
        .with_a11y_label("Raccourcis clavier")
        .with_entries(vec![HelpEntry::new("q", "Quitter")]);
    let (_, help_tree) = render_with_a11y(60, 10, |frame| {
        Widget::render(&localized_help, Rect::new(0, 0, 60, 10), frame);
    });
    assert!(
        help_tree
            .nodes()
            .any(|n| n.name.as_deref() == Some("Raccourcis clavier")),
        "Help::with_a11y_label must override default English a11y label"
    );

    let mut palette = CommandPalette::new()
        .with_placeholder("Rechercher...")
        .with_empty_hint("Aucune commande")
        .with_no_results_hint("Aucun resultat");
    palette.open();
    let (pal_buf, _) = render_with_a11y(60, 15, |frame| {
        palette.render(Rect::new(0, 0, 60, 15), frame);
    });
    let mut rendered_text = String::new();
    for y in 0..pal_buf.height() {
        for x in 0..pal_buf.width() {
            if let Some(ch) = pal_buf.get(x, y).and_then(|c| c.content.as_char()) {
                rendered_text.push(ch);
            }
        }
    }
    assert!(
        rendered_text.contains("Rechercher...") || rendered_text.contains("Aucune commande"),
        "CommandPalette localized hints should appear in rendered buffer"
    );

    eprintln!(
        "{{\"scenario\":\"a11y_and_localization_hooks\",\"seed\":0,\"mutations_verified\":14,\"a11y_node_count\":{},\"pass\":true}}",
        md_tree.node_count()
            + mm_tree.node_count()
            + c_tree.node_count()
            + i_tree.node_count()
            + v_tree.node_count()
    );
}

#[test]
fn modal_easing_back_preserves_overshoot() {
    let easing = ModalEasing::Back.as_core_easing();
    assert!((easing(0.0) - 0.0).abs() < 1e-6);
    assert!((easing(1.0) - 1.0).abs() < 1e-6);
    assert!(
        easing(0.5) > 1.0,
        "ModalEasing::Back must overshoot above 1.0 at t=0.5, got {}",
        easing(0.5)
    );

    eprintln!(
        "{{\"scenario\":\"modal_easing_back\",\"seed\":0,\"mutations_verified\":1,\"a11y_node_count\":0,\"pass\":true}}"
    );
}

#[test]
fn visual_bidi_live_in_i18n_demo_and_advanced_text_editor() {
    let mut i18n = I18nDemo::new();
    assert!(i18n.bidi_input_visual_bidi());

    // Switch to panel 2 (RTL Layout) and press 'i' to focus the interactive BiDi TextInput.
    let _ = i18n.update(&key_event(KeyCode::Char('3'), Modifiers::NONE));
    let _ = i18n.update(&key_event(KeyCode::Char('i'), Modifiers::NONE));
    assert!(i18n.bidi_input_focused());

    let before = i18n.bidi_input_value().to_string();
    let _ = i18n.update(&key_event(KeyCode::Char('!'), Modifiers::NONE));
    assert_ne!(i18n.bidi_input_value(), before);

    let mut pool = GraphemePool::new();
    let mut frame = Frame::new(100, 30, &mut pool);
    i18n.view(&mut frame, Rect::new(0, 0, 100, 30));

    let _ = i18n.update(&key_event(KeyCode::Escape, Modifiers::NONE));
    assert!(!i18n.bidi_input_focused());

    // AdvancedTextEditor starts with visual BiDi enabled and toggles with Alt+B.
    let mut ate = AdvancedTextEditor::new();
    assert!(ate.visual_bidi());
    let _ = ate.update(&key_event(KeyCode::Char('b'), Modifiers::ALT));
    assert!(!ate.visual_bidi());
    let _ = ate.update(&key_event(KeyCode::Char('b'), Modifiers::ALT));
    assert!(ate.visual_bidi());

    eprintln!(
        "{{\"scenario\":\"visual_bidi_live\",\"seed\":0,\"mutations_verified\":3,\"a11y_node_count\":0,\"pass\":true}}"
    );
}

#[test]
fn unicode_nfc_nfd_and_case_folding_search_in_log_viewer_and_showcase() {
    // 1. LogViewer NFC/NFD + non-ASCII case folding.
    let mut lv = LogViewer::new(32);
    lv.push("Decomposed cafe\u{0301} line");
    lv.push("German Übung entry");
    assert_eq!(
        lv.search("caf\u{00e9}"),
        1,
        "LogViewer must match NFD 'cafe\\u{{0301}}' against NFC 'caf\\u{{00e9}}'"
    );
    assert_eq!(
        lv.search_with_config(
            "übung",
            SearchConfig {
                case_sensitive: false,
                ..Default::default()
            },
        ),
        1,
        "LogViewer must case-fold non-ASCII 'Übung' against 'übung'"
    );

    // 2. Shared showcase Unicode search helper used by CodeExplorer, MarkdownLiveEditor,
    //    and AdvancedTextEditor.
    assert!(!search_unicode_case_insensitive("cafe\u{0301}", "caf\u{00e9}").is_empty());
    assert!(!search_unicode_case_insensitive("Übung", "übung").is_empty());
    assert!(line_contains_ignore_case(
        "Decomposed cafe\u{0301}",
        "CAF\u{00C9}"
    ));
    assert!(line_contains_ignore_case("Straße / Übung", "übung"));
    assert!(line_contains_ignore_case("hello", "HELLO"));
    assert!(line_contains_ignore_case("HelloWorld", "WORLD"));

    eprintln!(
        "{{\"scenario\":\"unicode_normalized_search\",\"seed\":0,\"mutations_verified\":8,\"a11y_node_count\":0,\"pass\":true}}"
    );
}

#[test]
fn app_model_a11y_tree_has_single_window_root_and_no_duplicate_children() {
    let mut app = AppModel::new();
    app.current_screen = ScreenId::Dashboard;
    let (_buf, tree) = render_with_a11y(120, 35, |frame| app.view(frame));

    let root = tree
        .root()
        .expect("AppModel::view must emit a root a11y node");
    assert_eq!(root.role, A11yRole::Window);
    assert_eq!(root.name.as_deref(), Some("FrankenTUI Demo Showcase"));

    // Chrome TabBar and StatusBar must sit beneath the root Window without duplicate child IDs.
    let tab_bar = tree
        .nodes()
        .find(|n| n.name.as_deref() == Some("Navigation Tabs"))
        .expect("Navigation Tabs node present");
    assert_eq!(tab_bar.parent, Some(root.id));
    let toolbar = tree
        .nodes()
        .find(|n| n.role == A11yRole::Toolbar)
        .expect("Status Bar toolbar present");
    assert_eq!(toolbar.parent, Some(root.id));

    for node in tree.nodes() {
        let mut unique = node.children.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(
            unique.len(),
            node.children.len(),
            "a11y node {:?} ({:?}) has duplicate child IDs: {:?}",
            node.id,
            node.name,
            node.children
        );
    }
}

fn cmd_contains_quit<M>(cmd: &ftui_runtime::Cmd<M>) -> bool {
    match cmd {
        ftui_runtime::Cmd::Quit => true,
        ftui_runtime::Cmd::Batch(cmds) | ftui_runtime::Cmd::Sequence(cmds) => {
            cmds.iter().any(cmd_contains_quit)
        }
        _ => false,
    }
}

#[test]
fn i18n_demo_bidi_input_consumes_q_in_app_model_and_respects_compact_viewport() {
    let mut app = AppModel::new();
    app.current_screen = ScreenId::I18nDemo;

    // Render full size so the BiDi input is visible on Panel 3 (RTL Layout).
    let mut pool = GraphemePool::new();
    let _ = app.update(AppMsg::from(key_event(KeyCode::Char('3'), Modifiers::NONE)));
    let mut frame = Frame::new(100, 30, &mut pool);
    app.view(&mut frame);

    let _ = app.update(AppMsg::from(key_event(KeyCode::Char('i'), Modifiers::NONE)));
    assert!(app.screens.i18n_demo.bidi_input_focused());
    assert!(app.screens.i18n_demo.consumes_text_input());

    // Pressing 'q' while typing must insert 'q' and NEVER schedule Cmd::Quit inside Cmd::Batch.
    let before = app.screens.i18n_demo.bidi_input_value().to_string();
    let cmd = app.update(AppMsg::from(key_event(KeyCode::Char('q'), Modifiers::NONE)));
    assert!(
        !cmd_contains_quit(&cmd),
        "typing 'q' into focused BiDi input must not emit Cmd::Quit (even inside Cmd::Batch)"
    );
    assert_ne!(app.screens.i18n_demo.bidi_input_value(), before);
    assert!(app.screens.i18n_demo.bidi_input_value().contains('q'));

    // Esc exits text input focus, after which 'q' DOES trigger Cmd::Quit.
    let _ = app.update(AppMsg::from(key_event(KeyCode::Escape, Modifiers::NONE)));
    assert!(!app.screens.i18n_demo.bidi_input_focused());
    let quit_cmd = app.update(AppMsg::from(key_event(KeyCode::Char('q'), Modifiers::NONE)));
    assert!(
        cmd_contains_quit(&quit_cmd),
        "pressing 'q' after exiting BiDi input must emit Cmd::Quit"
    );

    // When rendered at a compact height (< 12 panel rows), 'i' must not focus the hidden input.
    let mut compact_frame = Frame::new(80, 12, &mut pool);
    app.view(&mut compact_frame);
    let _ = app.update(AppMsg::from(key_event(KeyCode::Char('i'), Modifiers::NONE)));
    assert!(
        !app.screens.i18n_demo.bidi_input_focused(),
        "hidden BiDi input on compact viewport must not steal focus on 'i'"
    );
}

#[test]
fn widget_gallery_section_h_modal_handles_m_arrows_and_mouse_in_app_model() {
    let mut app = AppModel::new();
    app.current_screen = ScreenId::WidgetGallery;
    app.screens.widget_gallery.set_section(7);

    let mut pool = GraphemePool::new();
    let mut frame = Frame::new(140, 45, &mut pool);
    app.view(&mut frame);

    // Right arrow focuses a button inside the open dialog instead of switching gallery section.
    let _ = app.update(AppMsg::from(key_event(KeyCode::Right, Modifiers::NONE)));
    assert_eq!(app.screens.widget_gallery.modal_focused_button(), Some(0));
    let _ = app.update(AppMsg::from(key_event(KeyCode::Right, Modifiers::NONE)));
    assert_eq!(app.screens.widget_gallery.modal_focused_button(), Some(1));

    // Space activates the focused Cancel button.
    let _ = app.update(AppMsg::from(key_event(KeyCode::Char(' '), Modifiers::NONE)));
    assert!(!app.screens.widget_gallery.modal_is_open());
    assert_eq!(
        app.screens.widget_gallery.modal_last_result(),
        Some(&DialogResult::Cancel)
    );

    // Pressing 'm' in AppModel must reopen the modal and clear modal_last_result
    // (NOT toggle global mouse capture).
    let mouse_before = app.mouse_capture_policy;
    let _ = app.update(AppMsg::from(key_event(KeyCode::Char('m'), Modifiers::NONE)));
    assert!(app.screens.widget_gallery.modal_is_open());
    assert_eq!(app.screens.widget_gallery.modal_last_result(), None);
    assert_eq!(app.mouse_capture_policy, mouse_before);

    // Mouse click (Down + Up) on button 0 (OK) inside the rendered modal confirms it.
    let mut frame2 = Frame::new(140, 45, &mut pool);
    app.view(&mut frame2);
    let ok_rect = app
        .screens
        .widget_gallery
        .modal_button_rect(0)
        .expect("OK button hit rect cached from Dialog render");
    let _ = app.update(AppMsg::from(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        ok_rect.x,
        ok_rect.y,
    )));
    let _ = app.update(AppMsg::from(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        ok_rect.x,
        ok_rect.y,
    )));
    assert!(!app.screens.widget_gallery.modal_is_open());
    assert_eq!(
        app.screens.widget_gallery.modal_last_result(),
        Some(&DialogResult::Ok)
    );
}

#[test]
fn drag_drop_modes_empty_target_and_cross_screen_undo_isolation() {
    let mut app = AppModel::new();
    app.current_screen = ScreenId::DragDrop;
    let mut pool = GraphemePool::new();
    let mut frame = Frame::new(100, 30, &mut pool);
    app.view(&mut frame);

    // Switch to CrossContainer, focus right list, then return to SortableList:
    // focused_list must reset to 0 and 'd' must reorder the visible left list.
    app.screens.drag_drop.set_mode(DemoMode::CrossContainer);
    let _ = app.update(AppMsg::from(key_event(KeyCode::Right, Modifiers::NONE)));
    assert_eq!(app.screens.drag_drop.focused_list(), 1);
    app.screens.drag_drop.set_mode(DemoMode::SortableList);
    assert_eq!(app.screens.drag_drop.focused_list(), 0);
    let left_0_before = app.screens.drag_drop.left_item_id(0).unwrap();
    let left_1_before = app.screens.drag_drop.left_item_id(1).unwrap();
    let _ = app.update(AppMsg::from(key_event(KeyCode::Char('d'), Modifiers::NONE)));
    assert_eq!(app.screens.drag_drop.left_item_id(0), Some(left_1_before));
    assert_eq!(app.screens.drag_drop.left_item_id(1), Some(left_0_before));

    // Switch to Dashboard: Ctrl+Z must NOT silently undo DragDrop's history!
    app.current_screen = ScreenId::Dashboard;
    let _ = app.update(AppMsg::from(key_event(KeyCode::Char('z'), Modifiers::CTRL)));
    assert_eq!(
        app.screens.drag_drop.left_item_id(0),
        Some(left_1_before),
        "Ctrl+Z on Dashboard must not mutate DragDrop lists"
    );

    // Return to DragDrop: Ctrl+Z undoes DragDrop cleanly.
    app.current_screen = ScreenId::DragDrop;
    let _ = app.update(AppMsg::from(key_event(KeyCode::Char('z'), Modifiers::CTRL)));
    assert_eq!(app.screens.drag_drop.left_item_id(0), Some(left_0_before));

    // In KeyboardDrag mode: arrows navigate when idle, Space picks up, and dropping
    // into an emptied right list succeeds via the empty-list target slot.
    let mut kb = DragDropDemo::new();
    kb.set_mode(DemoMode::CrossContainer);
    let _ = kb.update(&key_event(KeyCode::Right, Modifiers::NONE));
    while kb.right_list_len() > 0 {
        let _ = kb.update(&key_event(KeyCode::Enter, Modifiers::NONE));
    }
    assert_eq!(kb.right_list_len(), 0);
    kb.set_mode(DemoMode::KeyboardDrag);
    let mut kb_frame = Frame::new(100, 30, &mut pool);
    kb.view(&mut kb_frame, Rect::new(0, 0, 100, 30));

    // Idle navigation: Left switches to left list, Down moves selection.
    let _ = kb.update(&key_event(KeyCode::Left, Modifiers::NONE));
    assert_eq!(kb.focused_list(), 0);
    let _ = kb.update(&key_event(KeyCode::Down, Modifiers::NONE));
    assert_eq!(kb.selected_index(), 1);

    // Pick up item, navigate right to the empty right list slot, render highlight, and drop.
    let picked = kb.left_item_id(1).unwrap();
    let _ = kb.update(&key_event(KeyCode::Char(' '), Modifiers::NONE));
    let _ = kb.update(&key_event(KeyCode::Right, Modifiers::NONE));
    let mut target_frame = Frame::new(100, 30, &mut pool);
    kb.view(&mut target_frame, Rect::new(0, 0, 100, 30));
    let _ = kb.update(&key_event(KeyCode::Enter, Modifiers::NONE));
    assert_eq!(kb.right_list_len(), 1);
    assert_eq!(kb.right_item_id(0), Some(picked));
}
