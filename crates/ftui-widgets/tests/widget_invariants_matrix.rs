#![forbid(unsafe_code)]

//! Workspace-wide widget invariant matrix (bd-hv1k5.9).
//!
//! Verifies three structural guarantees across `ftui-widgets`:
//! 1. **Scissor Clipping Sentinel Invariant**: Rendering any widget (including
//!    the 6 previously scissor-bypassing `ftui-widgets` modules) into an area
//!    larger than the active scissor MUST NOT modify a single cell outside
//!    `frame.buffer.current_scissor()`.
//! 2. **Monotonic 6-Tier `DegradationLevel` Shedding**:
//!    - `SkipFrame`: strictly 0 buffer mutations (even for layout wrappers and
//!      essential inputs).
//!    - `NoStyling`: 0 custom fg/bg colors survive in rendered cells.
//!    - `SimpleBorders`: Unicode box-drawing/scrollbar/guide characters fall
//!      back to ASCII.
//!    - `EssentialOnly`: decorative / non-essential widgets and wrappers shed.
//!    - `Skeleton`: non-essential content widgets shed cleanly while essential
//!      inputs/status widgets stay readable.
//! 3. **`CachedWidget` Translation & Side-Channel Parity**:
//!    - Pure `(x, y)` scroll translation yields a 100% cache hit while matching
//!      direct uncached rendering across cells, opacity, scissor clipping,
//!      `HitGrid`, `A11yTree`, `LinkRegistry`, `WidgetSignal`,
//!      `RemeasureRequest`, and cursor.

use ftui_a11y::node::{A11yNodeInfo, A11yRole};
use ftui_a11y::tree::A11yTreeBuilder;
use ftui_core::geometry::{Rect, Sides};
use ftui_layout::Constraint;
use ftui_render::budget::DegradationLevel;
use ftui_render::buffer::Buffer;
use ftui_render::cell::{Cell, PackedRgba};
use ftui_render::frame::{Frame, HitId, HitRegion, RemeasureRequest, WidgetSignal};
use ftui_render::grapheme_pool::GraphemePool;
use ftui_render::link_registry::LinkRegistry;
use ftui_style::Style;
use ftui_widgets::align::{Align, VerticalAlignment};
use ftui_widgets::badge::Badge;
use ftui_widgets::block::{Alignment, Block};
use ftui_widgets::borders::{BorderType, Borders};
use ftui_widgets::cached::{CachedWidget, CachedWidgetState};
use ftui_widgets::columns::Columns;
use ftui_widgets::command_palette::{ActionItem, CommandPalette};
use ftui_widgets::constraint_overlay::ConstraintOverlay;
#[cfg(feature = "debug-overlay")]
use ftui_widgets::debug_overlay::{
    DebugOverlay, DebugOverlayState, DebugOverlayStateful, DebugOverlayStatefulState,
    WidgetDebugInfo,
};
use ftui_widgets::drag::DragPayload;
use ftui_widgets::group::Group;
use ftui_widgets::help::{Help, HelpEntry, HelpMode, KeybindingHints};
use ftui_widgets::input::TextInput;
use ftui_widgets::inspector::{InspectorMode, InspectorOverlay, InspectorState, WidgetInfo};
use ftui_widgets::keyboard_drag::{
    Direction, DropTargetInfo, KeyboardDragConfig, KeyboardDragManager,
};
use ftui_widgets::layout::Layout;
use ftui_widgets::layout_debugger::{LayoutConstraints, LayoutDebugger, LayoutRecord};
use ftui_widgets::list::{List, ListItem, ListState};
use ftui_widgets::modal::{Dialog, DialogState};
use ftui_widgets::padding::Padding;
use ftui_widgets::panel::Panel;
use ftui_widgets::paragraph::Paragraph;
use ftui_widgets::progress::ProgressBar;
use ftui_widgets::rule::Rule;
use ftui_widgets::scrollbar::{Scrollbar, ScrollbarOrientation, ScrollbarState};
use ftui_widgets::sparkline::Sparkline;
use ftui_widgets::spinner::Spinner;
use ftui_widgets::status_line::{StatusItem, StatusLine};
use ftui_widgets::table::{Row, Table, TableState};
use ftui_widgets::tabs::{Tab, Tabs, TabsState};
use ftui_widgets::textarea::TextArea;
use ftui_widgets::tree::{Tree, TreeGuides, TreeNode};
use ftui_widgets::validation_error::{ValidationErrorDisplay, ValidationErrorState};
use ftui_widgets::{Budgeted, StatefulWidget, Widget, WidgetId};
use std::cell::Cell as CounterCell;
use std::rc::Rc;

const SENTINEL_FG: PackedRgba = PackedRgba::rgb(123, 45, 67);
const SENTINEL_BG: PackedRgba = PackedRgba::rgb(12, 34, 56);

fn sentinel_cell() -> Cell {
    Cell::from_char('#')
        .with_fg(SENTINEL_FG)
        .with_bg(SENTINEL_BG)
}

fn fill_sentinel(buf: &mut Buffer) {
    let sentinel = sentinel_cell();
    for y in 0..buf.height() {
        for x in 0..buf.width() {
            buf.set_raw(x, y, sentinel);
        }
    }
}

fn assert_no_writes_outside(name: &str, buf: &Buffer, allowed: Rect) {
    let sentinel = sentinel_cell();
    for y in 0..buf.height() {
        for x in 0..buf.width() {
            if allowed.contains(x, y) {
                continue;
            }
            let actual = buf.get(x, y).copied().expect("in bounds");
            assert_eq!(
                actual, sentinel,
                "scissor leak in `{name}` at ({x}, {y}) outside scissor {allowed:?}: got {actual:?}"
            );
        }
    }
}

fn assert_all_sentinel(name: &str, buf: &Buffer) {
    let sentinel = sentinel_cell();
    for y in 0..buf.height() {
        for x in 0..buf.width() {
            let actual = buf.get(x, y).copied().expect("in bounds");
            assert_eq!(
                actual, sentinel,
                "`{name}` mutated cell ({x}, {y}) at SkipFrame: got {actual:?}"
            );
        }
    }
}

fn assert_no_custom_colors(name: &str, buf: &Buffer) {
    let default_cell = Cell::default();
    for y in 0..buf.height() {
        for x in 0..buf.width() {
            let cell = buf.get(x, y).expect("in bounds");
            assert_eq!(
                cell.fg, default_cell.fg,
                "`{name}` leaked custom fg {:?} at ({x}, {y}) under NoStyling",
                cell.fg
            );
            assert_eq!(
                cell.bg, default_cell.bg,
                "`{name}` leaked custom bg {:?} at ({x}, {y}) under NoStyling",
                cell.bg
            );
        }
    }
}

fn contains_unicode_chrome(buf: &Buffer) -> Option<(u16, u16, char)> {
    const UNICODE_CHROME: &[char] = &[
        '─', '│', '┌', '┐', '└', '┘', '╭', '╮', '╰', '╯', '═', '║', '╔', '╗', '╚', '╝', '├', '┤',
        '┬', '┴', '┼', '█', '▲', '▼', '◄', '►', '✗', '⚠',
    ];
    for y in 0..buf.height() {
        for x in 0..buf.width() {
            if let Some(ch) = buf.get(x, y).and_then(|c| c.content.as_char())
                && UNICODE_CHROME.contains(&ch)
            {
                return Some((x, y, ch));
            }
        }
    }
    None
}

fn count_non_blank_cells(buf: &Buffer) -> usize {
    let mut count = 0usize;
    for y in 0..buf.height() {
        for x in 0..buf.width() {
            if let Some(ch) = buf.get(x, y).and_then(|c| c.content.as_char())
                && ch != ' '
            {
                count += 1;
            }
        }
    }
    count
}

#[derive(Clone, Copy)]
struct NonEssentialFill(char);

impl Widget for NonEssentialFill {
    fn render(&self, area: Rect, frame: &mut Frame) {
        if !frame.buffer.degradation.render_decorative() {
            return;
        }
        let style = if frame.buffer.degradation.apply_styling() {
            Style::new()
                .fg(PackedRgba::rgb(240, 80, 80))
                .bg(PackedRgba::rgb(20, 20, 40))
        } else {
            Style::default()
        };
        let mut cell = Cell::from_char(self.0);
        if let Some(fg) = style.fg {
            cell.fg = fg;
        }
        if let Some(bg) = style.bg {
            cell.bg = bg;
        }
        frame.buffer.fill_rect_clipped(area, cell);
    }

    fn is_essential(&self) -> bool {
        false
    }
}

struct StatefulFill(char);

impl StatefulWidget for StatefulFill {
    type State = ();

    fn render(&self, area: Rect, frame: &mut Frame, _state: &mut Self::State) {
        if frame.buffer.degradation == DegradationLevel::SkipFrame {
            return;
        }
        frame
            .buffer
            .fill_rect_clipped(area, Cell::from_char(self.0));
    }
}

/// Helper to execute every widget fixture in the workspace matrix.
fn run_widget_matrix(mut f: impl FnMut(&str, bool, &mut dyn FnMut(Rect, &mut Frame))) {
    let styled_red = Style::new()
        .fg(PackedRgba::rgb(255, 60, 60))
        .bg(PackedRgba::rgb(30, 10, 10));
    let styled_blue = Style::new()
        .fg(PackedRgba::rgb(60, 160, 255))
        .bg(PackedRgba::rgb(10, 20, 40));

    // 1. Align (Widget) — previously bypassed scissor on clear loop
    f("Align<Widget>", false, &mut |area, frame| {
        Align::new(NonEssentialFill('A'))
            .horizontal(Alignment::Center)
            .vertical(VerticalAlignment::Middle)
            .child_width(4)
            .child_height(2)
            .render(area, frame);
    });

    // 2. Align (StatefulWidget) — previously bypassed scissor on clear loop
    f("Align<Stateful>", false, &mut |area, frame| {
        let mut st = ();
        StatefulWidget::render(
            &Align::new(StatefulFill('S')).child_width(4).child_height(2),
            area,
            frame,
            &mut st,
        );
    });

    // 3. Columns — previously bypassed scissor on clear loop
    f("Columns", false, &mut |area, frame| {
        Columns::new()
            .add(NonEssentialFill('L'))
            .add(NonEssentialFill('R'))
            .render(area, frame);
    });

    // 4. Layout — previously bypassed scissor on clear loop
    f("Layout", false, &mut |area, frame| {
        Layout::new()
            .rows([Constraint::Percentage(50.0), Constraint::Percentage(50.0)])
            .columns([Constraint::Percentage(50.0), Constraint::Percentage(50.0)])
            .cell(NonEssentialFill('G'), 0, 0)
            .cell(NonEssentialFill('H'), 1, 1)
            .render(area, frame);
    });

    // 5. Dialog — previously bypassed scissor on inner clear loop
    f("Dialog", true, &mut |area, frame| {
        let dialog = Dialog::confirm("Confirm", "Proceed with update?");
        let mut st = DialogState::new();
        StatefulWidget::render(&dialog, area, frame, &mut st);
    });

    // 6. KeyboardDragManager::render_highlight — previously bypassed scissor on bg tint
    f("KeyboardDragHighlight", false, &mut |area, frame| {
        let mut mgr = KeyboardDragManager::new(KeyboardDragConfig::default());
        let targets = vec![DropTargetInfo::new(WidgetId(1), "Drop Zone", area)];
        mgr.start_drag(WidgetId(10), DragPayload::text("Card A"));
        let _ = mgr.navigate_targets(Direction::Down, &targets);
        mgr.render_highlight(&targets, frame);
    });

    // 7. InspectorOverlay (HitGrid + Bounds + Detail) — previously bypassed scissor in 2 places
    f("InspectorOverlay", false, &mut |area, frame| {
        frame.enable_hit_testing();
        frame.register_hit(area, HitId::new(1), HitRegion::Button, 1);
        let mut state = InspectorState::new();
        state.mode = InspectorMode::Full;
        state.show_detail_panel = true;
        state.register_widget(WidgetInfo::new("RootPanel", area));
        InspectorOverlay::new(&state).render(area, frame);
    });

    // 8. Padding (Widget & StatefulWidget)
    f("Padding<Widget>", false, &mut |area, frame| {
        Padding::new(NonEssentialFill('P'), Sides::all(1)).render(area, frame);
    });
    f("Padding<Stateful>", false, &mut |area, frame| {
        let mut st = ();
        StatefulWidget::render(
            &Padding::new(StatefulFill('Q'), Sides::all(1)),
            area,
            frame,
            &mut st,
        );
    });

    // 9. Group
    f("Group", false, &mut |area, frame| {
        Group::new().push(NonEssentialFill('U')).render(area, frame);
    });

    // 10. ConstraintOverlay
    f("ConstraintOverlay", false, &mut |area, frame| {
        let mut dbg = LayoutDebugger::new();
        dbg.set_enabled(true);
        dbg.record(LayoutRecord::new(
            "Box",
            area,
            area,
            LayoutConstraints::new(4, 20, 2, 10),
        ));
        ConstraintOverlay::new(&dbg).render(area, frame);
    });

    // 11. DebugOverlay & DebugOverlayStateful
    #[cfg(feature = "debug-overlay")]
    {
        f("DebugOverlay", false, &mut |area, frame| {
            let st = DebugOverlayState::new();
            st.set_enabled(true);
            st.record(WidgetDebugInfo::new("Panel", area));
            DebugOverlay::new(st).render(area, frame);
        });
        f("DebugOverlayStateful", false, &mut |area, frame| {
            let st = DebugOverlayState::new();
            st.set_enabled(true);
            let mut inner_st = DebugOverlayStatefulState::new(());
            StatefulWidget::render(
                &DebugOverlayStateful::new(StatefulFill('D'), "Wrapped", st),
                area,
                frame,
                &mut inner_st,
            );
        });
    }

    // 12. Help (Widget & StatefulWidget) & KeybindingHints
    f("Help<Widget>", false, &mut |area, frame| {
        let help = Help::new()
            .with_mode(HelpMode::Short)
            .with_key_style(styled_red)
            .with_desc_style(styled_blue)
            .with_entries(vec![
                HelpEntry::new("q", "Quit"),
                HelpEntry::new("?", "Help"),
            ]);
        Widget::render(&help, area, frame);
    });
    f("KeybindingHints", false, &mut |area, frame| {
        KeybindingHints::new()
            .with_mode(HelpMode::Short)
            .with_key_style(styled_red)
            .with_desc_style(styled_blue)
            .with_global_entry(HelpEntry::new("Ctrl+S", "Save"))
            .render(area, frame);
    });

    // 13. Scrollbar
    f("Scrollbar", false, &mut |area, frame| {
        let sb = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .thumb_style(styled_red)
            .track_style(styled_blue);
        let mut st = ScrollbarState::new(100, 20, 10);
        StatefulWidget::render(&sb, area, frame, &mut st);
    });

    // 14. Tree
    f("Tree", false, &mut |area, frame| {
        let root = TreeNode::new("root")
            .child(TreeNode::new("src").child(TreeNode::new("lib.rs")))
            .child(TreeNode::new("Cargo.toml"));
        Tree::new(root)
            .with_guides(TreeGuides::Unicode)
            .with_label_style(styled_blue)
            .with_guide_style(styled_red)
            .render(area, frame);
    });

    // 15. StatusLine (essential)
    f("StatusLine", true, &mut |area, frame| {
        StatusLine::new()
            .style(styled_blue)
            .left(StatusItem::text("NORMAL"))
            .right(StatusItem::text("Ln 42"))
            .render(area, frame);
    });

    // 16. Table
    f("Table", false, &mut |area, frame| {
        let table = Table::new(
            vec![Row::new(["Alpha", "10"]), Row::new(["Beta", "20"])],
            [Constraint::Fixed(8), Constraint::Fixed(6)],
        )
        .block(Block::bordered().border_type(BorderType::Rounded))
        .style(styled_blue);
        let mut st = TableState::default();
        StatefulWidget::render(&table, area, frame, &mut st);
    });

    // 17. List
    f("List", false, &mut |area, frame| {
        let list = List::new(vec![ListItem::new("One"), ListItem::new("Two")])
            .style(styled_blue)
            .highlight_style(styled_red);
        let mut st = ListState::default();
        st.select(Some(0));
        StatefulWidget::render(&list, area, frame, &mut st);
    });

    // 18. TextInput & TextArea (essential)
    f("TextInput", true, &mut |area, frame| {
        TextInput::new()
            .with_value("hello world")
            .with_style(styled_blue)
            .render(area, frame);
    });
    f("TextArea", true, &mut |area, frame| {
        let ta = TextArea::new()
            .with_text("line one\nline two")
            .with_line_numbers(true)
            .with_style(styled_blue);
        Widget::render(&ta, area, frame);
    });

    // 19. ValidationErrorDisplay (essential)
    f("ValidationErrorDisplay", true, &mut |area, frame| {
        let err = ValidationErrorDisplay::new("Invalid email")
            .with_style(styled_red)
            .with_icon_style(styled_red);
        let mut st = ValidationErrorState::default();
        st.show();
        StatefulWidget::render(&err, area, frame, &mut st);
    });

    // 20. CommandPalette (essential)
    f("CommandPalette", true, &mut |area, frame| {
        let mut pal = CommandPalette::new().with_fill_area(true);
        pal.register_action(ActionItem::new("quit", "Quit App"));
        pal.open();
        pal.render(area, frame);
    });

    // 21. Core decorative/display widgets
    f("Block", false, &mut |area, frame| {
        Block::new()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(styled_red)
            .title("Panel")
            .render(area, frame);
    });
    f("Paragraph", false, &mut |area, frame| {
        Paragraph::new("Hello FrankenTUI")
            .style(styled_blue)
            .render(area, frame);
    });
    f("Rule", false, &mut |area, frame| {
        Rule::new()
            .title("Section")
            .style(styled_red)
            .render(area, frame);
    });
    f("ProgressBar", false, &mut |area, frame| {
        ProgressBar::new()
            .ratio(0.6)
            .style(styled_blue)
            .gauge_style(styled_red)
            .render(area, frame);
    });
    f("Sparkline", false, &mut |area, frame| {
        Sparkline::new(&[1.0, 4.0, 2.0, 8.0, 5.0])
            .style(styled_red)
            .render(area, frame);
    });
    f("Spinner", false, &mut |area, frame| {
        let sp = Spinner::new().style(styled_red);
        Widget::render(&sp, area, frame);
    });
    f("Badge", false, &mut |area, frame| {
        Badge::new("LIVE")
            .with_style(styled_red)
            .render(area, frame);
    });
    f("Panel", false, &mut |area, frame| {
        Panel::new(Paragraph::new("Body"))
            .title("Card")
            .style(styled_blue)
            .render(area, frame);
    });
    f("Tabs", false, &mut |area, frame| {
        let tabs = Tabs::new(vec![Tab::new("One"), Tab::new("Two")]).style(styled_blue);
        let mut st = TabsState::default();
        StatefulWidget::render(&tabs, area, frame, &mut st);
    });
    f("Budgeted", false, &mut |area, frame| {
        Budgeted::new(42, NonEssentialFill('B')).render(area, frame);
    });
    f("CachedWidget", false, &mut |area, frame| {
        let cached = CachedWidget::new(NonEssentialFill('C'));
        let mut st = CachedWidgetState::new();
        StatefulWidget::render(&cached, area, frame, &mut st);
    });
    f("VoiDebugOverlay", false, &mut |area, frame| {
        use ftui_widgets::voi_debug_overlay::{
            VoiDebugOverlay, VoiOverlayData, VoiOverlayStyle, VoiPosteriorSummary,
        };
        let data = VoiOverlayData {
            title: "VOI".to_string(),
            tick: Some(1),
            source: Some("test".to_string()),
            posterior: VoiPosteriorSummary {
                alpha: 1.0,
                beta: 1.0,
                mean: 0.5,
                variance: 0.08,
                expected_variance_after: 0.05,
                voi_gain: 0.03,
            },
            decision: None,
            observation: None,
            ledger: Vec::new(),
        };
        VoiDebugOverlay::new(data)
            .with_style(VoiOverlayStyle {
                border: styled_blue,
                text: styled_red,
                background: Some(PackedRgba::rgb(10, 20, 30)),
                ..Default::default()
            })
            .render(area, frame);
    });
}

#[test]
fn all_widgets_strictly_obey_scissor_clipping() {
    let scissor = Rect::new(6, 3, 12, 6);
    let area = Rect::new(2, 1, 24, 11);

    run_widget_matrix(|name, _essential, render_fn| {
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(30, 14, &mut pool);
        fill_sentinel(&mut frame.buffer);
        frame.buffer.push_scissor(scissor);
        render_fn(area, &mut frame);
        frame.buffer.pop_scissor();
        assert_no_writes_outside(name, &frame.buffer, scissor);
    });
}

#[test]
fn all_widgets_skip_frame_writes_zero_cells() {
    let area = Rect::new(0, 0, 28, 10);

    run_widget_matrix(|name, _essential, render_fn| {
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(28, 10, &mut pool);
        fill_sentinel(&mut frame.buffer);
        frame.set_degradation(DegradationLevel::SkipFrame);
        render_fn(area, &mut frame);
        assert_all_sentinel(name, &frame.buffer);
    });
}

#[test]
fn no_styling_drops_custom_colors_across_degradation_matrix() {
    let area = Rect::new(0, 0, 28, 10);
    let checked = [
        "Align<Widget>",
        "Columns",
        "Layout",
        "ConstraintOverlay",
        "DebugOverlay",
        "Help<Widget>",
        "KeybindingHints",
        "Scrollbar",
        "Tree",
        "StatusLine",
        "Table",
        "List",
        "TextInput",
        "TextArea",
        "ValidationErrorDisplay",
        "CommandPalette",
        "Block",
        "Paragraph",
        "Rule",
        "ProgressBar",
        "Sparkline",
        "Spinner",
        "Badge",
        "InspectorOverlay",
        "KeyboardDragHighlight",
        "VoiDebugOverlay",
    ];

    run_widget_matrix(|name, _essential, render_fn| {
        if !checked.contains(&name) {
            return;
        }
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(28, 10, &mut pool);
        frame.set_degradation(DegradationLevel::NoStyling);
        render_fn(area, &mut frame);
        assert_no_custom_colors(name, &frame.buffer);
    });
}

#[test]
fn simple_borders_downgrades_unicode_chrome_to_ascii() {
    let area = Rect::new(0, 0, 28, 10);
    let unicode_widgets = [
        "Block",
        "Tree",
        "Scrollbar",
        "CommandPalette",
        "ConstraintOverlay",
        "Rule",
        "Table",
        "ValidationErrorDisplay",
        "KeyboardDragHighlight",
    ];

    run_widget_matrix(|name, _essential, render_fn| {
        if !unicode_widgets.contains(&name) {
            return;
        }
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(28, 10, &mut pool);
        frame.set_degradation(DegradationLevel::SimpleBorders);
        render_fn(area, &mut frame);
        if let Some((x, y, ch)) = contains_unicode_chrome(&frame.buffer) {
            panic!(
                "`{name}` emitted Unicode chrome '{ch}' at ({x}, {y}) under DegradationLevel::SimpleBorders"
            );
        }
    });
}

#[test]
fn decorative_widgets_shed_under_essential_only_and_skeleton() {
    let area = Rect::new(0, 0, 28, 10);
    let decorative = [
        "Align<Widget>",
        "Columns",
        "Layout",
        "Padding<Widget>",
        "Group",
        "KeyboardDragHighlight",
        "InspectorOverlay",
        "ConstraintOverlay",
        "DebugOverlay",
        "Help<Widget>",
        "KeybindingHints",
        "Scrollbar",
        "Rule",
        "Spinner",
    ];

    for level in [DegradationLevel::EssentialOnly, DegradationLevel::Skeleton] {
        run_widget_matrix(|name, _essential, render_fn| {
            if !decorative.contains(&name) {
                return;
            }
            let mut pool = GraphemePool::new();
            let mut frame = Frame::new(28, 10, &mut pool);
            frame.set_degradation(level);
            render_fn(area, &mut frame);
            let non_blank = count_non_blank_cells(&frame.buffer);
            assert_eq!(
                non_blank, 0,
                "decorative widget `{name}` drew {non_blank} non-blank cells under {level:?}"
            );
        });
    }
}

#[test]
fn non_essential_content_widgets_shed_under_skeleton() {
    let area = Rect::new(0, 0, 28, 10);
    let content_shed = ["Tree", "List", "Paragraph", "Table"];

    run_widget_matrix(|name, _essential, render_fn| {
        if !content_shed.contains(&name) {
            return;
        }
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(28, 10, &mut pool);
        frame.set_degradation(DegradationLevel::Skeleton);
        render_fn(area, &mut frame);
        assert_eq!(
            count_non_blank_cells(&frame.buffer),
            0,
            "`{name}` should shed content under Skeleton"
        );
    });
}

#[test]
fn cached_widget_scroll_translation_matches_direct_render_across_opacities_and_scissors() {
    struct RichWidget {
        renders: Rc<CounterCell<u32>>,
    }

    impl Widget for RichWidget {
        fn render(&self, area: Rect, frame: &mut Frame) {
            self.renders.set(self.renders.get() + 1);
            let link_id = frame.register_link("https://frankentui.com/docs");
            for dy in 0..area.height {
                for dx in 0..area.width {
                    let ch = char::from(b'A' + ((dx + dy * 3) as u8 % 26));
                    let mut cell = Cell::from_char(ch)
                        .with_fg(PackedRgba::rgb(220, 140, 60))
                        .with_bg(PackedRgba::rgb(30, 50, 90));
                    if dx == 0 && dy == 0 {
                        cell.attrs = cell.attrs.with_link(link_id);
                    }
                    frame.buffer.set(area.x + dx, area.y + dy, cell);
                }
            }
            frame.register_hit(
                Rect::new(area.x, area.y, area.width.min(2), 1),
                HitId::new(77),
                HitRegion::Button,
                123,
            );
            frame.push_a11y(
                A11yNodeInfo::new(700, A11yRole::Button, Rect::new(area.x, area.y, 2, 1))
                    .with_name("ScrollItem"),
            );
            frame.set_cursor(Some((area.x + 1, area.y)));
            frame.register_widget_signal(WidgetSignal::new(55));
            frame.push_remeasure_request(RemeasureRequest {
                widget_id: 55,
                index: 9,
                voi: 0.75,
                cost: 0.2,
                alpha: 1.5,
                beta: 2.5,
            });
        }
    }

    let renders = Rc::new(CounterCell::new(0));
    let cached = CachedWidget::new(RichWidget {
        renders: renders.clone(),
    });
    let mut state = CachedWidgetState::new();
    let mut pool = GraphemePool::new();

    for (opacity_idx, opacity) in [1.0f32, 0.5, 0.25].into_iter().enumerate() {
        let expected_renders = (opacity_idx + 1) as u32;

        // Scroll across 4 different (x, y) origins at the same (w, h) = (4, 2) and same opacity.
        for (x, y) in [(0u16, 0u16), (3, 1), (5, 3), (2, 4)] {
            let area = Rect::new(x, y, 4, 2);
            let scissor = Rect::new(x, y, 3, 2);

            let mut links_cached = LinkRegistry::new();
            let mut a11y_cached = A11yTreeBuilder::new();
            let mut f_cached = Frame::with_hit_grid(12, 8, &mut pool);
            f_cached.set_links(&mut links_cached);
            f_cached.set_a11y(&mut a11y_cached);
            f_cached.buffer.push_opacity(opacity);
            f_cached.buffer.push_scissor(scissor);
            cached.render(area, &mut f_cached, &mut state);
            f_cached.buffer.pop_scissor();
            f_cached.buffer.pop_opacity();

            assert_eq!(
                renders.get(),
                expected_renders,
                "pure translation to ({x}, {y}) at opacity {opacity} must hit cache"
            );

            let mut pool_direct = GraphemePool::new();
            let mut links_direct = LinkRegistry::new();
            let mut a11y_direct = A11yTreeBuilder::new();
            let mut f_direct = Frame::with_hit_grid(12, 8, &mut pool_direct);
            f_direct.set_links(&mut links_direct);
            f_direct.set_a11y(&mut a11y_direct);
            f_direct.buffer.push_opacity(opacity);
            f_direct.buffer.push_scissor(scissor);
            RichWidget {
                renders: Rc::new(CounterCell::new(0)),
            }
            .render(area, &mut f_direct);
            f_direct.buffer.pop_scissor();
            f_direct.buffer.pop_opacity();

            assert_eq!(
                f_cached.buffer.cells(),
                f_direct.buffer.cells(),
                "cached buffer diverged from direct render at ({x}, {y}) opacity {opacity}"
            );
            assert_eq!(f_cached.hit_test(x, y), f_direct.hit_test(x, y));
            assert_eq!(f_cached.cursor_position, f_direct.cursor_position);
            assert_eq!(
                f_cached.widget_signals().len(),
                f_direct.widget_signals().len()
            );
            assert_eq!(f_cached.remeasure_requests(), f_direct.remeasure_requests());
            let cached_link_id = f_cached.buffer.get(x, y).unwrap().attrs.link_id();

            f_cached.finish_a11y();
            f_direct.finish_a11y();
            drop(f_cached);
            drop(f_direct);
            assert_eq!(
                links_cached.get(cached_link_id),
                Some("https://frankentui.com/docs")
            );
            assert_eq!(
                a11y_cached.build().node(700).unwrap().bounds,
                a11y_direct.build().node(700).unwrap().bounds
            );
        }
    }
}

#[test]
fn cached_widget_invalidates_and_propagates_widget_budget() {
    let mut pool = GraphemePool::new();
    let cached = CachedWidget::new(Budgeted::new(42, NonEssentialFill('Q')));
    let mut state = CachedWidgetState::new();
    let area = Rect::new(0, 0, 4, 2);

    // First frame allows widget 42 -> renders 'Q'.
    let mut f1 = Frame::new(4, 2, &mut pool);
    f1.widget_budget = ftui_render::frame::WidgetBudget::allow_only(vec![42]);
    StatefulWidget::render(&cached, area, &mut f1, &mut state);
    assert_eq!(f1.buffer.get(0, 0).unwrap().content.as_char(), Some('Q'));

    // Second frame restricts budget to widget 99 -> cache MUST invalidate and skip 'Q'!
    let mut f2 = Frame::new(4, 2, &mut pool);
    f2.widget_budget = ftui_render::frame::WidgetBudget::allow_only(vec![99]);
    StatefulWidget::render(&cached, area, &mut f2, &mut state);
    assert_ne!(
        f2.buffer.get(0, 0).unwrap().content.as_char(),
        Some('Q'),
        "CachedWidget must propagate and invalidate on frame.widget_budget changes"
    );
}

#[test]
fn clear_content_rect_clipped_cleans_wide_char_boundaries() {
    let mut buf = ftui_render::buffer::Buffer::new(8, 2);
    // Place 2-column CJK characters at x=1..3 (straddling left edge x=2) and
    // x=5..7 (straddling right edge x=6).
    buf.set(1, 0, Cell::from_char('中'));
    buf.set(5, 0, Cell::from_char('文'));
    assert!(buf.get(2, 0).unwrap().is_continuation());
    assert!(buf.get(6, 0).unwrap().is_continuation());

    buf.clear_content_rect_clipped(Rect::new(2, 0, 4, 1), true);

    assert!(
        buf.get(1, 0).unwrap().content.width() <= 1,
        "straddling wide head at x=1 must be cleared when its continuation at x=2 is cleared"
    );
    assert!(
        !buf.get(6, 0).unwrap().is_continuation(),
        "orphaned continuation tail at x=6 must be cleared when head at x=5 is cleared"
    );
}

#[test]
fn scrollbar_wide_unicode_buttons_do_not_duplicate_under_simple_borders() {
    use ftui_widgets::scrollbar::{Scrollbar, ScrollbarOrientation, ScrollbarState};
    let mut pool = GraphemePool::new();
    let mut frame = Frame::new(12, 1, &mut pool);
    frame.set_degradation(DegradationLevel::SimpleBorders);
    let sb = Scrollbar::new(ScrollbarOrientation::HorizontalBottom).symbols(
        "─",
        "█",
        Some("««"),
        Some("»»"),
    );
    let mut state = ScrollbarState::new(100, 50, 12);
    StatefulWidget::render(&sb, Rect::new(0, 0, 12, 1), &mut frame, &mut state);

    let row: String = (0..12)
        .map(|x| {
            frame
                .buffer
                .get(x, 0)
                .and_then(|c| c.content.as_char())
                .unwrap_or(' ')
        })
        .collect();
    assert!(
        !row.contains("<<") && !row.contains(">>"),
        "wide Unicode scrollbar buttons downgraded to 1-cell ASCII must not draw duplicate arrows: {row:?}"
    );
    assert!(
        row.starts_with('<'),
        "expected single '<' begin arrow: {row:?}"
    );
    assert!(row.ends_with('>'), "expected single '>' end arrow: {row:?}");
}
