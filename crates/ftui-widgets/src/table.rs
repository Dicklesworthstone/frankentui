use crate::block::{Alignment, Block};
use crate::mouse::MouseResult;
use crate::undo_support::{TableUndoExt, UndoSupport, UndoWidgetId};
use crate::{
    MeasurableWidget, SizeConstraints, StatefulWidget, Widget, apply_style, clear_text_area,
    set_style_area,
};
use ftui_core::event::{MouseButton, MouseEvent, MouseEventKind};
use ftui_core::geometry::{Rect, Size};
use ftui_core::hover_stabilizer::{HoverStabilizer, HoverStabilizerConfig};
use ftui_layout::{Constraint, Flex};
use ftui_render::buffer::Buffer;
use ftui_render::cell::Cell;
use ftui_render::frame::{Frame, HitId, HitRegion};
use ftui_style::{
    Style, StyleSheet, TableEffectResolver, TableEffectScope, TableEffectTarget, TablePresetId,
    TableSection, TableTheme,
};
use ftui_text::{Line, Span, Text};
use std::any::Any;

fn text_into_owned(text: Text<'_>) -> Text<'static> {
    Text::from_lines(
        text.into_iter()
            .map(|line| Line::from_spans(line.into_iter().map(Span::into_owned))),
    )
}

/// A row in a table.
#[derive(Debug, Clone, Default)]
pub struct Row {
    cells: Vec<Text<'static>>,
    height: u16,
    style: Style,
    bottom_margin: u16,
}

impl Row {
    /// Create a new row from an iterator of cell contents.
    #[must_use]
    pub fn new<'a>(cells: impl IntoIterator<Item = impl Into<Text<'a>>>) -> Self {
        Self {
            cells: cells
                .into_iter()
                .map(|c| text_into_owned(c.into()))
                .collect(),
            height: 1,
            style: Style::default(),
            bottom_margin: 0,
        }
    }

    /// Set the row height in lines.
    ///
    /// Values below 1 clamp to a single visible line so rows always consume
    /// vertical space deterministically.
    #[must_use]
    pub fn height(mut self, height: u16) -> Self {
        self.height = height.max(1);
        self
    }

    /// Set the row style.
    #[must_use]
    pub fn style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }

    /// Set the bottom margin after this row.
    #[must_use]
    pub fn bottom_margin(mut self, margin: u16) -> Self {
        self.bottom_margin = margin;
        self
    }
}

/// Text truncation policy for table columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Truncate {
    /// Hard clip at column boundary without ellipsis.
    #[default]
    Clip,
    /// Truncate with an ellipsis (`…` or `...` for ASCII themes) when text exceeds column width.
    Ellipsis,
    /// Wrap text across multiple lines up to `TableTheme::row_height` lines.
    Wrap,
}

/// Layout and formatting specifications for an individual table column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ColumnSpec {
    /// Truncation policy for cells in this column.
    pub truncation: Truncate,
    /// Text alignment within the column.
    pub alignment: Alignment,
}

impl ColumnSpec {
    /// Create a new column specification.
    #[must_use]
    pub const fn new(truncation: Truncate, alignment: Alignment) -> Self {
        Self {
            truncation,
            alignment,
        }
    }
}

/// A widget to display data in a table.
#[derive(Debug, Clone, Default)]
pub struct Table<'a> {
    rows: Vec<Row>,
    widths: Vec<Constraint>,
    column_specs: Vec<ColumnSpec>,
    header: Option<Row>,
    block: Option<Block<'a>>,
    style: Style,
    highlight_style: Style,
    theme: TableTheme,
    theme_phase: f32,
    column_spacing: Option<u16>,
    cell_padding: Option<u8>,
    use_theme_padding: bool,
    /// Optional hit ID for mouse interaction.
    /// When set, each table row registers a hit region with the hit grid.
    hit_id: Option<HitId>,
    /// Optional data hash to enable caching of filtered and sorted indices.
    data_hash: Option<u64>,
}

impl<'a> Table<'a> {
    /// Create a new table with the given rows and column width constraints.
    #[must_use]
    pub fn new(
        rows: impl IntoIterator<Item = Row>,
        widths: impl IntoIterator<Item = Constraint>,
    ) -> Self {
        let rows: Vec<Row> = rows.into_iter().collect();
        let widths: Vec<Constraint> = widths.into_iter().collect();

        Self {
            rows,
            widths,
            column_specs: Vec::new(),
            header: None,
            block: None,
            style: Style::default(),
            highlight_style: Style::default(),
            theme: TableTheme::default(),
            theme_phase: 0.0,
            column_spacing: None,
            cell_padding: None,
            use_theme_padding: false,
            hit_id: None,
            data_hash: None,
        }
    }

    /// Set the specification for a column by index.
    #[must_use]
    pub fn with_column_spec(mut self, col: usize, spec: ColumnSpec) -> Self {
        if col >= self.column_specs.len() {
            self.column_specs.resize(col + 1, ColumnSpec::default());
        }
        self.column_specs[col] = spec;
        self
    }

    /// Set the truncation mode for a column by index.
    #[must_use]
    pub fn with_column_truncation(mut self, col: usize, truncation: Truncate) -> Self {
        if col >= self.column_specs.len() {
            self.column_specs.resize(col + 1, ColumnSpec::default());
        }
        self.column_specs[col].truncation = truncation;
        self
    }

    /// Set the text alignment for a column by index.
    #[must_use]
    pub fn with_column_alignment(mut self, col: usize, alignment: Alignment) -> Self {
        if col >= self.column_specs.len() {
            self.column_specs.resize(col + 1, ColumnSpec::default());
        }
        self.column_specs[col].alignment = alignment;
        self
    }

    /// Set an explicit data hash to enable caching of filtered and sorted indices.
    ///
    /// This is highly recommended for large tables. When provided, the table widget
    /// will cache the result of filtering and sorting in the `TableState`, skipping
    /// expensive O(N) re-evaluation on frames where the hash, filter, and sort
    /// parameters have not changed.
    #[must_use]
    pub fn data_hash(mut self, hash: u64) -> Self {
        self.data_hash = Some(hash);
        self
    }

    /// Set the header row.
    #[must_use]
    pub fn header(mut self, header: Row) -> Self {
        self.header = Some(header);
        self
    }

    /// Set the surrounding block.
    #[must_use]
    pub fn block(mut self, block: Block<'a>) -> Self {
        self.block = Some(block);
        self
    }

    /// Set the base table style.
    #[must_use]
    pub fn style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }

    /// Set the style for the selected row.
    #[must_use]
    pub fn highlight_style(mut self, style: Style) -> Self {
        self.highlight_style = style;
        self
    }

    /// Set the table theme (base/states/effects).
    #[must_use]
    pub fn theme(mut self, theme: TableTheme) -> Self {
        self.theme = theme;
        self
    }

    /// Get a reference to the table theme.
    #[must_use]
    pub const fn table_theme(&self) -> &TableTheme {
        &self.theme
    }

    /// Apply styles from a [`StyleSheet`] using the default prefix `"table"`.
    ///
    /// Looks up styles with names like `"table.border"`, `"table.header"`, `"table.row"`,
    /// `"table.row_alt"`, `"table.row_selected"`, `"table.row_hover"`, and `"table.divider"`.
    /// Only roles defined in the stylesheet will override the current theme's styles.
    #[must_use]
    pub fn with_stylesheet(self, sheet: &StyleSheet) -> Self {
        self.with_stylesheet_prefix(sheet, crate::style_names::TABLE_PREFIX)
    }

    /// Apply styles from a [`StyleSheet`] using a custom prefix.
    ///
    /// For each standard role (`border`, `header`, `row`, `row_alt`, `row_selected`,
    /// `row_hover`, `divider`), if `{prefix}.{role}` is defined in the stylesheet,
    /// it replaces that style in the table's theme.
    #[must_use]
    pub fn with_stylesheet_prefix(mut self, sheet: &StyleSheet, prefix: &str) -> Self {
        if let Some(s) = sheet.get(&format!("{prefix}.{}", crate::style_names::TABLE_BORDER)) {
            self.theme.border = s;
        }
        if let Some(s) = sheet.get(&format!("{prefix}.{}", crate::style_names::TABLE_HEADER)) {
            self.theme.header = s;
        }
        if let Some(s) = sheet.get(&format!("{prefix}.{}", crate::style_names::TABLE_ROW)) {
            self.theme.row = s;
        }
        if let Some(s) = sheet.get(&format!("{prefix}.{}", crate::style_names::TABLE_ROW_ALT)) {
            self.theme.row_alt = s;
        }
        if let Some(s) = sheet.get(&format!(
            "{prefix}.{}",
            crate::style_names::TABLE_ROW_SELECTED
        )) {
            self.theme.row_selected = s;
        }
        if let Some(s) = sheet.get(&format!("{prefix}.{}", crate::style_names::TABLE_ROW_HOVER)) {
            self.theme.row_hover = s;
        }
        if let Some(s) = sheet.get(&format!("{prefix}.{}", crate::style_names::TABLE_DIVIDER)) {
            self.theme.divider = s;
        }
        self
    }

    /// Set the explicit animation phase for theme effects.
    ///
    /// Phase is deterministic and should be supplied by the caller (e.g. from tick count).
    #[must_use]
    pub fn theme_phase(mut self, phase: f32) -> Self {
        self.theme_phase = phase;
        self
    }

    /// Set the spacing between columns, overriding [`TableTheme::column_gap`].
    #[must_use]
    pub fn column_spacing(mut self, spacing: u16) -> Self {
        self.column_spacing = Some(spacing);
        self
    }

    /// Set horizontal cell padding (in cells on both left and right of each column),
    /// overriding [`TableTheme::padding`].
    #[must_use]
    pub fn cell_padding(mut self, padding: u8) -> Self {
        self.cell_padding = Some(padding);
        self
    }

    /// Opt in to applying [`TableTheme::padding`] as horizontal cell inset on each column.
    #[must_use]
    pub fn use_theme_padding(mut self, enabled: bool) -> Self {
        self.use_theme_padding = enabled;
        self
    }

    #[inline]
    fn effective_column_spacing(&self) -> u16 {
        self.column_spacing
            .unwrap_or(u16::from(self.theme.column_gap))
    }

    #[inline]
    fn effective_cell_padding(&self) -> u16 {
        u16::from(self.cell_padding.unwrap_or(if self.use_theme_padding {
            self.theme.padding
        } else {
            0
        }))
    }

    /// Set a hit ID for mouse interaction.
    ///
    /// When set, each table row will register a hit region with the frame's
    /// hit grid (if enabled). The hit data will be the row's index, allowing
    /// click handlers to determine which row was clicked.
    #[must_use]
    pub fn hit_id(mut self, id: HitId) -> Self {
        self.hit_id = Some(id);
        self
    }

    fn filtered_and_sorted_indices(&self, state: &mut TableState) -> std::sync::Arc<[usize]> {
        if let Some(hash) = self.data_hash
            && let Some((cached_hash, cached_filter, cached_sort_col, cached_sort_asc, indices)) =
                &state.cached_display_indices
            && *cached_hash == hash
            && *cached_filter == state.filter
            && *cached_sort_col == state.sort_column
            && *cached_sort_asc == state.sort_ascending
        {
            return std::sync::Arc::clone(indices);
        }

        let mut indices: Vec<usize> = (0..self.rows.len()).collect();

        // 1. Filter
        if !state.filter.trim().is_empty() {
            let query = state.filter.trim().to_lowercase();
            indices.retain(|&i| {
                let row = &self.rows[i];
                row.cells.iter().any(|cell| {
                    // Optimization: check single-span content directly to avoid allocation
                    // from to_plain_text().
                    if let Some(line) = cell.lines().first()
                        && cell.lines().len() == 1
                        && line.spans().len() == 1
                    {
                        return crate::contains_ignore_case(&line.spans()[0].content, &query);
                    }
                    crate::contains_ignore_case(&cell.to_plain_text(), &query)
                })
            });
        }

        // 2. Sort
        if let Some(col_idx) = state.sort_column {
            use std::borrow::Cow;
            let mut sort_keys: Vec<(usize, Cow<str>)> = indices
                .iter()
                .map(|&i| {
                    let cell_text = self.rows[i].cells.get(col_idx);
                    let key = match cell_text {
                        Some(text) => {
                            // Optimization: Borrow content directly if simple (1 line, 1 span)
                            if let Some(line) = text.lines().first() {
                                if text.lines().len() == 1 && line.spans().len() == 1 {
                                    Cow::Borrowed(line.spans()[0].content.as_ref())
                                } else {
                                    Cow::Owned(text.to_plain_text())
                                }
                            } else {
                                Cow::Borrowed("")
                            }
                        }
                        None => Cow::Borrowed(""),
                    };
                    (i, key)
                })
                .collect();

            if state.sort_ascending {
                sort_keys.sort_unstable_by(|a, b| a.1.cmp(&b.1));
            } else {
                sort_keys.sort_unstable_by(|a, b| b.1.cmp(&a.1));
            }

            indices = sort_keys.into_iter().map(|(i, _)| i).collect();
        }

        let arc_indices: std::sync::Arc<[usize]> = indices.into();

        if let Some(hash) = self.data_hash {
            state.cached_display_indices = Some((
                hash,
                state.filter.clone(),
                state.sort_column,
                state.sort_ascending,
                std::sync::Arc::clone(&arc_indices),
            ));
        }

        arc_indices
    }

    fn requires_measurement(constraints: &[Constraint]) -> bool {
        constraints.iter().any(|c| {
            matches!(
                c,
                Constraint::FitContent | Constraint::FitContentBounded { .. } | Constraint::FitMin
            )
        })
    }

    fn compute_intrinsic_widths(
        rows: &[Row],
        header: Option<&Row>,
        col_count: usize,
        cell_padding: u16,
    ) -> Vec<u16> {
        if col_count == 0 {
            return Vec::new();
        }

        let pad_extra = cell_padding.saturating_mul(2);
        let mut col_widths: Vec<u16> = vec![0; col_count];

        if let Some(header) = header {
            for (i, cell) in header.cells.iter().enumerate().take(col_count) {
                let cell_width = (cell
                    .lines()
                    .iter()
                    .take(header.height as usize)
                    .map(|l| l.width())
                    .max()
                    .unwrap_or(0)
                    .min(u16::MAX as usize) as u16)
                    .saturating_add(pad_extra);
                col_widths[i] = col_widths[i].max(cell_width);
            }
        }

        for row in rows {
            for (i, cell) in row.cells.iter().enumerate().take(col_count) {
                let cell_width = (cell
                    .lines()
                    .iter()
                    .take(row.height as usize)
                    .map(|l| l.width())
                    .max()
                    .unwrap_or(0)
                    .min(u16::MAX as usize) as u16)
                    .saturating_add(pad_extra);
                col_widths[i] = col_widths[i].max(cell_width);
            }
        }

        col_widths
    }
}

impl<'a> Widget for Table<'a> {
    fn render(&self, area: Rect, frame: &mut Frame) {
        let mut state = TableState::default();
        StatefulWidget::render(self, area, frame, &mut state);
    }
}

impl ftui_a11y::Accessible for Table<'_> {
    fn accessibility_nodes(&self, area: Rect) -> Vec<ftui_a11y::node::A11yNodeInfo> {
        use ftui_a11y::node::{A11yNodeInfo, A11yRole};

        let base_id = crate::a11y_node_id(area);
        let row_count = self.rows.len();
        let col_count = self.widths.len();

        let title = self
            .block
            .as_ref()
            .and_then(|b| b.title_text())
            .unwrap_or_default();

        let mut table_node = A11yNodeInfo::new(base_id, A11yRole::Table, area)
            .with_description(format!("{row_count} rows, {col_count} columns"));
        if !title.is_empty() {
            table_node = table_node.with_name(title);
        }

        vec![table_node]
    }
}

pub type CachedTableDisplayIndices = (u64, String, Option<usize>, bool, std::sync::Arc<[usize]>);

/// Mutable state for a [`Table`] widget.
#[derive(Debug, Clone, Default)]
pub struct TableState {
    /// Unique ID for undo tracking.
    #[allow(dead_code)]
    undo_id: UndoWidgetId,
    /// Index of the currently selected row, if any.
    pub selected: Option<usize>,
    /// Index of the currently hovered row, if any.
    pub hovered: Option<usize>,
    /// Optional CUSUM hover stabilizer for jitter-resistant row hover.
    hover_stabilizer: Option<HoverStabilizer>,
    /// Scroll offset (first visible row index).
    pub offset: usize,
    /// Optional persistence ID for state saving/restoration.
    /// When set, this state can be persisted via the [`Stateful`] trait.
    persistence_id: Option<String>,
    /// Current sort column (for undo support).
    pub sort_column: Option<usize>,
    /// Sort ascending (for undo support).
    pub sort_ascending: bool,
    /// Filter text (for undo support).
    pub filter: String,
    /// Cache for stable layout resizing (temporal coherence).
    coherence: ftui_layout::CoherenceCache,
    /// Cached display indices (data_hash, filter, sort_column, sort_ascending, indices)
    #[doc(hidden)]
    pub cached_display_indices: Option<CachedTableDisplayIndices>,
    /// Cached intrinsic column widths (data_hash, widths)
    #[doc(hidden)]
    pub cached_intrinsic_widths: Option<(u64, std::sync::Arc<[u16]>)>,
}

impl TableState {
    /// Set the selected row index.
    pub fn select(&mut self, index: Option<usize>) {
        self.selected = index;
    }

    /// Create a new TableState with a persistence ID for state saving. Without
    /// one the table has no [`StateKey`](crate::stateful::StateKey) and its
    /// state is not persisted.
    #[must_use]
    pub fn with_persistence_id(mut self, id: impl Into<String>) -> Self {
        self.persistence_id = Some(id.into());
        self
    }

    /// Get the persistence ID, if set.
    #[must_use = "use the persistence id (if any)"]
    pub fn persistence_id(&self) -> Option<&str> {
        self.persistence_id.as_deref()
    }

    /// Route hover through a CUSUM hover stabilizer
    /// ([`ftui_core::hover_stabilizer`]) so one-cell pointer jitter across a
    /// row boundary keeps the hovered row while a decisive move still
    /// switches within a frame. Without it, `hovered` follows the raw hit
    /// test on every mouse move.
    #[must_use]
    pub fn with_hover_stabilizer(mut self, config: HoverStabilizerConfig) -> Self {
        self.hover_stabilizer = Some(HoverStabilizer::new(config));
        self
    }

    /// The hover stabilizer, if one is attached (diagnostics such as
    /// [`HoverStabilizer::switch_count`]).
    #[must_use]
    pub fn hover_stabilizer(&self) -> Option<&HoverStabilizer> {
        self.hover_stabilizer.as_ref()
    }
}

// ============================================================================
// Stateful Persistence Implementation
// ============================================================================

/// Persistable state for a [`TableState`].
///
/// This struct contains only the fields that should be persisted across
/// sessions. Derived/cached values are not included.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(
    feature = "state-persistence",
    derive(serde::Serialize, serde::Deserialize)
)]
pub struct TablePersistState {
    /// Selected row index.
    pub selected: Option<usize>,
    /// Scroll offset (first visible row).
    pub offset: usize,
    /// Current sort column index.
    pub sort_column: Option<usize>,
    /// Sort direction (true = ascending, false = descending).
    pub sort_ascending: bool,
    /// Active filter text.
    pub filter: String,
}

impl crate::stateful::Stateful for TableState {
    type State = TablePersistState;

    fn state_key(&self) -> Option<crate::stateful::StateKey> {
        // No persistence_id, no identity: two unnamed tables must not share one.
        self.persistence_id
            .as_deref()
            .map(|id| crate::stateful::StateKey::new("Table", id))
    }

    fn save_state(&self) -> TablePersistState {
        TablePersistState {
            selected: self.selected,
            offset: self.offset,
            sort_column: self.sort_column,
            sort_ascending: self.sort_ascending,
            filter: self.filter.clone(),
        }
    }

    fn restore_state(&mut self, state: TablePersistState) {
        // Restore values directly; clamping to valid ranges happens during render
        self.selected = state.selected;
        self.hovered = None;
        self.offset = state.offset;
        self.sort_column = state.sort_column;
        self.sort_ascending = state.sort_ascending;
        self.filter = state.filter;
    }
}

// ============================================================================
// Undo Support Implementation
// ============================================================================

/// Snapshot of TableState for undo.
#[derive(Debug, Clone)]
pub struct TableStateSnapshot {
    selected: Option<usize>,
    offset: usize,
    sort_column: Option<usize>,
    sort_ascending: bool,
    filter: String,
}

impl UndoSupport for TableState {
    fn undo_widget_id(&self) -> UndoWidgetId {
        self.undo_id
    }

    fn create_snapshot(&self) -> Box<dyn Any + Send> {
        Box::new(TableStateSnapshot {
            selected: self.selected,
            offset: self.offset,
            sort_column: self.sort_column,
            sort_ascending: self.sort_ascending,
            filter: self.filter.clone(),
        })
    }

    fn restore_snapshot(&mut self, snapshot: &dyn Any) -> bool {
        if let Some(snap) = snapshot.downcast_ref::<TableStateSnapshot>() {
            self.selected = snap.selected;
            self.hovered = None;
            self.offset = snap.offset;
            self.sort_column = snap.sort_column;
            self.sort_ascending = snap.sort_ascending;
            self.filter = snap.filter.clone();
            true
        } else {
            false
        }
    }
}

impl TableUndoExt for TableState {
    fn sort_state(&self) -> (Option<usize>, bool) {
        (self.sort_column, self.sort_ascending)
    }

    fn set_sort_state(&mut self, column: Option<usize>, ascending: bool) {
        self.sort_column = column;
        self.sort_ascending = ascending;
    }

    fn filter_text(&self) -> &str {
        &self.filter
    }

    fn set_filter_text(&mut self, filter: &str) {
        self.filter = filter.to_string();
    }
}

impl TableState {
    /// Get the undo widget ID.
    ///
    /// This can be used to associate undo commands with this state instance.
    #[must_use]
    pub fn undo_id(&self) -> UndoWidgetId {
        self.undo_id
    }

    /// Get the current sort column.
    #[must_use = "use the sort column (if any)"]
    pub fn sort_column(&self) -> Option<usize> {
        self.sort_column
    }

    /// Get whether the sort is ascending.
    #[must_use]
    pub fn sort_ascending(&self) -> bool {
        self.sort_ascending
    }

    /// Set the sort state.
    pub fn set_sort(&mut self, column: Option<usize>, ascending: bool) {
        self.sort_column = column;
        self.sort_ascending = ascending;
    }

    /// Get the filter text.
    #[must_use]
    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// Set the filter text.
    pub fn set_filter(&mut self, filter: impl Into<String>) {
        self.filter = filter.into();
    }

    /// Handle a mouse event for this table.
    ///
    /// # Hit data convention
    ///
    /// The hit data (`u64`) encodes the row index. When the table renders with
    /// a `hit_id`, each visible row registers `HitRegion::Content` with
    /// `data = row_index as u64`.
    ///
    /// # Arguments
    ///
    /// * `event` — the mouse event from the terminal
    /// * `hit` — result of `frame.hit_test(event.x, event.y)`, if available
    /// * `expected_id` — the `HitId` this table was rendered with
    /// * `row_count` — total number of rows in the table
    pub fn handle_mouse(
        &mut self,
        event: &MouseEvent,
        hit: Option<(HitId, HitRegion, u64)>,
        expected_id: HitId,
        row_count: usize,
    ) -> MouseResult {
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some((id, HitRegion::Content, data)) = hit
                    && id == expected_id
                {
                    let index = data as usize;
                    if index < row_count {
                        // Deterministic "double click": second click on the already-selected row activates.
                        if self.selected == Some(index) {
                            return MouseResult::Activated(index);
                        }
                        self.select(Some(index));
                        return MouseResult::Selected(index);
                    }
                }
                MouseResult::Ignored
            }
            MouseEventKind::Moved => {
                let hit_index = match hit {
                    Some((id, HitRegion::Content, data))
                        if id == expected_id && (data as usize) < row_count =>
                    {
                        Some(data as usize)
                    }
                    _ => None,
                };
                let next = match self.hover_stabilizer.as_mut() {
                    Some(stabilizer) => stabilizer
                        .update(
                            hit_index.map(|index| index as u64),
                            (event.x, event.y),
                            web_time::Instant::now(),
                        )
                        .map(|target| target as usize),
                    None => hit_index,
                };
                let changed = self.hovered != next;
                self.hovered = next;
                if changed {
                    MouseResult::HoverChanged
                } else {
                    MouseResult::Ignored
                }
            }
            MouseEventKind::ScrollUp => {
                self.scroll_up(3);
                MouseResult::Scrolled
            }
            MouseEventKind::ScrollDown => {
                self.scroll_down(3, row_count);
                MouseResult::Scrolled
            }
            _ => MouseResult::Ignored,
        }
    }

    /// Scroll the table up by the given number of rows.
    pub fn scroll_up(&mut self, rows: usize) {
        self.offset = self.offset.saturating_sub(rows);
    }

    /// Scroll the table down by the given number of rows.
    ///
    /// Clamps so that the last row can still appear at the top of the viewport.
    pub fn scroll_down(&mut self, rows: usize, row_count: usize) {
        self.offset = self
            .offset
            .saturating_add(rows)
            .min(row_count.saturating_sub(1));
    }
}

impl<'a> StatefulWidget for Table<'a> {
    type State = TableState;

    fn render(&self, area: Rect, frame: &mut Frame, state: &mut Self::State) {
        #[cfg(feature = "tracing")]
        let _widget_span = tracing::debug_span!(
            "widget_render",
            widget = "Table",
            x = area.x,
            y = area.y,
            w = area.width,
            h = area.height
        )
        .entered();

        if area.is_empty()
            || frame.buffer.degradation == ftui_render::budget::DegradationLevel::SkipFrame
        {
            return;
        }

        let a11y_table_id = if frame.a11y_enabled() {
            let bounds = area.intersection(&frame.buffer.current_scissor());
            if bounds.is_empty() {
                None
            } else {
                let base_id = crate::a11y_node_id(area);
                let title = self
                    .block
                    .as_ref()
                    .and_then(|b| b.title_text())
                    .unwrap_or_default();
                let mut table_node = ftui_a11y::node::A11yNodeInfo::new(
                    base_id,
                    ftui_a11y::node::A11yRole::Table,
                    bounds,
                )
                .with_description(format!(
                    "{} rows, {} columns",
                    self.rows.len(),
                    self.widths.len()
                ));
                if !title.is_empty() {
                    table_node = table_node.with_name(title);
                }
                frame.push_a11y(table_node);
                Some(base_id)
            }
        } else {
            None
        };

        let apply_styling = frame.buffer.degradation.apply_styling();
        let theme = &self.theme;
        let effects_enabled = apply_styling && !theme.effects.is_empty();
        let has_column_effects = effects_enabled && theme_has_column_effects(theme);
        let effect_resolver = theme.effect_resolver();
        let effects = if effects_enabled {
            Some((&effect_resolver, self.theme_phase))
        } else {
            None
        };

        // Render block if present
        let table_area = match &self.block {
            Some(b) => {
                let mut block = b.clone();
                if apply_styling {
                    block = block.border_style(theme.border);
                }
                crate::render_block_without_a11y(&block, area, frame);
                block.inner(area)
            }
            None => area,
        };

        if table_area.is_empty() || !frame.buffer.degradation.render_content() {
            return;
        }

        // Push scissor to prevent rows from spilling out of the table area.
        // This is critical for rows with height > 1 that are partially visible at the bottom.
        frame.buffer.push_scissor(table_area);

        // Clear the full owned viewport up front so empty tables, shorter rows,
        // and shorter headers cannot leak prior buffer content.
        let fill_style = if apply_styling {
            self.style.merge(&theme.row)
        } else {
            Style::default()
        };
        clear_text_area(frame, table_area, fill_style);

        let header_height = self
            .header
            .as_ref()
            .map(|h| h.height.saturating_add(h.bottom_margin))
            .unwrap_or(0);

        if header_height > table_area.height {
            frame.buffer.pop_scissor();
            return;
        }

        // Calculate column widths
        let col_spacing = self.effective_column_spacing();
        let cell_padding = self.effective_cell_padding();
        let pad_extra = cell_padding.saturating_mul(2);
        let flex = Flex::horizontal()
            .constraints(self.widths.iter().copied())
            .gap(col_spacing);

        let intrinsic_col_widths: Option<std::sync::Arc<[u16]>> =
            if Self::requires_measurement(&self.widths) {
                if let Some(hash) = self.data_hash {
                    let cache_key = hash.rotate_left(8) ^ u64::from(cell_padding);
                    if let Some((cached_hash, ref widths)) = state.cached_intrinsic_widths
                        && cached_hash == cache_key
                        && widths.len() == self.widths.len()
                    {
                        Some(widths.clone())
                    } else {
                        let widths: std::sync::Arc<[u16]> = Self::compute_intrinsic_widths(
                            &self.rows,
                            None,
                            self.widths.len(),
                            cell_padding,
                        )
                        .into();
                        state.cached_intrinsic_widths = Some((cache_key, widths.clone()));
                        Some(widths)
                    }
                } else {
                    Some(
                        Self::compute_intrinsic_widths(
                            &self.rows,
                            None,
                            self.widths.len(),
                            cell_padding,
                        )
                        .into(),
                    )
                }
            } else {
                None
            };

        let arena = frame.arena();
        let col_area = Rect::new(table_area.x, table_area.y, table_area.width, 1);
        let measurer = |idx: usize, _: u16| {
            let row_width = intrinsic_col_widths
                .as_deref()
                .and_then(|w| w.get(idx).copied())
                .unwrap_or(0);
            let header_width = self
                .header
                .as_ref()
                .and_then(|h| h.cells.get(idx))
                .map(|c| (c.width().min(u16::MAX as usize) as u16).saturating_add(pad_extra))
                .unwrap_or(0);
            ftui_layout::LayoutSizeHint::exact(row_width.max(header_width))
        };

        // Solve column widths across table area
        let column_rects_owned;
        let solved_column_rects: &[Rect] = if let Some(arena) = arena {
            flex.split_with_measurer_stably_in(arena, col_area, measurer, &mut state.coherence)
        } else {
            column_rects_owned =
                flex.split_with_measurer_stably(col_area, measurer, &mut state.coherence);
            &column_rects_owned
        };
        let mirrored_column_rects: Vec<Rect>;
        let column_rects: &[Rect] = if frame.text_direction.is_rtl() {
            mirrored_column_rects = solved_column_rects
                .iter()
                .map(|r| {
                    let rel_x = r.x.saturating_sub(table_area.x);
                    let mirrored_x = table_area
                        .right()
                        .saturating_sub(rel_x.saturating_add(r.width));
                    Rect::new(mirrored_x, r.y, r.width, r.height)
                })
                .collect();
            &mirrored_column_rects
        } else {
            solved_column_rects
        };

        // Viewport geometry for rows (below the header).
        let rows_height = table_area.height.saturating_sub(header_height);
        let rows_top = table_area.y.saturating_add(header_height);
        let rows_max_y = table_area.bottom();

        // Calculate display indices (filtered & sorted)
        let display_indices_owned;
        let display_indices: &[usize] = if let Some(arena) = arena
            && self.data_hash.is_none()
            && state.filter.trim().is_empty()
            && state.sort_column.is_none()
        {
            arena.alloc_iter(0..self.rows.len())
        } else {
            display_indices_owned = self.filtered_and_sorted_indices(state);
            &display_indices_owned
        };
        let row_count = display_indices.len();

        // Clamp offset to valid range
        if row_count == 0 {
            state.offset = 0;
        } else {
            state.offset = state.offset.min(row_count.saturating_sub(1));

            // If we're scrolled near the end and the viewport grows, keep the bottom
            // visible and pull the offset back to fill the viewport with as much
            // context as fits (avoids rendering a mostly-empty table).
            let available_height = rows_height;
            let mut accumulated = 0u16;
            let mut bottom_offset = row_count.saturating_sub(1);
            for i in (0..row_count).rev() {
                let row = &self.rows[display_indices[i]];
                let eff_h = effective_row_height(
                    row,
                    column_rects,
                    &self.column_specs,
                    theme.row_height,
                    cell_padding,
                );
                let total_row_height = if i == row_count - 1 {
                    eff_h
                } else {
                    eff_h.saturating_add(row.bottom_margin)
                };

                if total_row_height > available_height.saturating_sub(accumulated) {
                    break;
                }

                accumulated = accumulated.saturating_add(total_row_height);
                bottom_offset = i;
            }

            state.offset = state.offset.min(bottom_offset);
        }

        // Ensure selection is valid and present in current filtered view
        if let Some(selected) = state.selected {
            if display_indices.is_empty() {
                state.selected = None;
            } else if !display_indices.contains(&selected) {
                state.selected = display_indices.first().copied();
            }
        }

        // Ensure visible range includes selected item
        if let Some(selected) = state.selected
            && let Some(selected_display_idx) =
                display_indices.iter().position(|&idx| idx == selected)
        {
            if selected_display_idx < state.offset {
                state.offset = selected_display_idx;
            } else {
                // Check if selected is visible; if not, scroll down
                let mut current_y = rows_top;
                let max_y = rows_max_y;
                let mut last_visible = state.offset;

                for (i, &row_idx) in display_indices.iter().enumerate().skip(state.offset) {
                    let row = &self.rows[row_idx];
                    let eff_h = effective_row_height(
                        row,
                        column_rects,
                        &self.column_specs,
                        theme.row_height,
                        cell_padding,
                    );
                    if eff_h > max_y.saturating_sub(current_y) {
                        break;
                    }
                    current_y = current_y
                        .saturating_add(eff_h)
                        .saturating_add(row.bottom_margin);
                    last_visible = i;
                }

                if selected_display_idx > last_visible {
                    let mut new_offset = selected_display_idx;
                    let mut accumulated_height: u16 = 0;
                    let available_height = rows_height;

                    for i in (0..=selected_display_idx).rev() {
                        let row = &self.rows[display_indices[i]];
                        let eff_h = effective_row_height(
                            row,
                            column_rects,
                            &self.column_specs,
                            theme.row_height,
                            cell_padding,
                        );
                        let total_row_height = if i == selected_display_idx {
                            eff_h
                        } else {
                            eff_h.saturating_add(row.bottom_margin)
                        };

                        if total_row_height > available_height.saturating_sub(accumulated_height) {
                            if i == selected_display_idx {
                                new_offset = selected_display_idx;
                            } else {
                                new_offset = i + 1;
                            }
                            break;
                        }

                        accumulated_height = accumulated_height.saturating_add(total_row_height);
                        new_offset = i;
                    }
                    state.offset = new_offset;
                }
            }
        }

        #[cfg(feature = "tracing")]
        let table_span = tracing::debug_span!(
            "table.render",
            total_rows = self.rows.len(),
            visible_rows = row_count,
            offset = state.offset,
            viewport_height = rows_height,
            rendered_rows = tracing::field::Empty,
        );
        #[cfg(feature = "tracing")]
        let _table_span_guard = table_span.clone().entered();

        let mut y = table_area.y;
        let max_y = table_area.bottom();
        let divider_char = divider_char(
            self.block.as_ref(),
            frame.buffer.degradation.use_unicode_borders(),
        );

        // Render header
        if let Some(header) = &self.header {
            if y >= max_y {
                frame.buffer.pop_scissor();
                return;
            }
            let row_area = Rect::new(table_area.x, y, table_area.width, header.height);
            // Include bottom margin for dividers to avoid gaps
            let divider_area = Rect::new(
                table_area.x,
                y,
                table_area.width,
                header.height.saturating_add(header.bottom_margin),
            );

            let header_style = if apply_styling {
                let mut style = self.style;
                style = theme.header.merge(&style);
                header.style.merge(&style)
            } else {
                Style::default()
            };

            clear_text_area(frame, row_area, header_style);

            if apply_styling && let Some((resolver, phase)) = effects {
                for (col_idx, rect) in column_rects.iter().enumerate() {
                    let cell_area = Rect::new(rect.x, y, rect.width, header.height);
                    let scope = TableEffectScope {
                        section: TableSection::Header,
                        row: None,
                        column: Some(col_idx),
                    };
                    let style = resolver.resolve(header_style, scope, phase);
                    set_style_area(&mut frame.buffer, cell_area, style);
                }
            }

            let divider_style = if apply_styling {
                theme.divider.merge(&header_style)
            } else {
                Style::default()
            };
            draw_vertical_dividers(
                &mut frame.buffer,
                divider_area,
                column_rects,
                divider_char,
                divider_style,
            );

            render_row(
                header,
                column_rects,
                frame,
                y,
                header_style,
                TableSection::Header,
                None,
                effects,
                effects.is_some(),
                &self.column_specs,
                header.height,
                theme.preset_id,
                cell_padding,
            );

            // Draw sort indicator
            if let Some(col) = state.sort_column
                && col < column_rects.len()
            {
                let rect = column_rects[col];
                let symbol = if state.sort_ascending { "▲" } else { "▼" };
                // Draw at end of cell (inside horizontal padding)
                let right_edge = rect.right().saturating_sub(cell_padding);
                let x = right_edge.saturating_sub(1);
                if x >= rect.x.saturating_add(cell_padding) {
                    crate::draw_text_span(frame, x, y, symbol, header_style, right_edge);
                }
            }

            y = y
                .saturating_add(header.height)
                .saturating_add(header.bottom_margin);
        }

        // Render rows
        if row_count == 0 {
            #[cfg(feature = "tracing")]
            table_span.record("rendered_rows", 0_u64);
            frame.buffer.pop_scissor();
            return;
        }

        let mut rendered_rows = 0usize;
        for (i, &row_idx) in display_indices.iter().enumerate().skip(state.offset) {
            if y >= max_y {
                break;
            }

            let row = &self.rows[row_idx];
            let eff_height = effective_row_height(
                row,
                column_rects,
                &self.column_specs,
                theme.row_height,
                cell_padding,
            );
            let is_selected = state.selected == Some(row_idx);
            let is_hovered = state.hovered == Some(row_idx);
            let row_area = Rect::new(table_area.x, y, table_area.width, eff_height);
            // Include bottom margin for dividers
            let divider_area = Rect::new(
                table_area.x,
                y,
                table_area.width,
                eff_height.saturating_add(row.bottom_margin),
            );

            let row_style = if apply_styling {
                // 1. Base: Table style
                let mut style = self.style;
                // 2. Theme Stripe
                let stripe = if theme.stripe_period > 0
                    && (i % (theme.stripe_period as usize)) == (theme.stripe_period as usize - 1)
                {
                    theme.row_alt
                } else {
                    theme.row
                };
                style = stripe.merge(&style);
                // 3. Row Specific
                style = row.style.merge(&style);
                // 4. Theme Hover
                if is_hovered {
                    style = theme.row_hover.merge(&style);
                }
                // 5. Theme Selection
                if is_selected {
                    style = theme.row_selected.merge(&style);
                }
                // 6. Manual Highlight
                if is_selected {
                    style = self.highlight_style.merge(&style);
                }
                style
            } else {
                Style::default()
            };

            clear_text_area(frame, row_area, row_style);

            if apply_styling && let Some((resolver, phase)) = effects {
                if has_column_effects {
                    for (col_idx, rect) in column_rects.iter().enumerate() {
                        let cell_area = Rect::new(rect.x, y, rect.width, eff_height);
                        let scope = TableEffectScope {
                            section: TableSection::Body,
                            row: Some(i),
                            column: Some(col_idx),
                        };
                        let style = resolver.resolve(row_style, scope, phase);
                        set_style_area(&mut frame.buffer, cell_area, style);
                    }
                } else {
                    let scope = TableEffectScope::row(TableSection::Body, i);
                    let style = resolver.resolve(row_style, scope, phase);
                    set_style_area(&mut frame.buffer, row_area, style);
                }
            }

            let divider_style = if apply_styling {
                theme.divider.merge(&row_style)
            } else {
                Style::default()
            };
            draw_vertical_dividers(
                &mut frame.buffer,
                divider_area,
                column_rects,
                divider_char,
                divider_style,
            );

            render_row(
                row,
                column_rects,
                frame,
                y,
                row_style,
                TableSection::Body,
                Some(i),
                effects,
                has_column_effects,
                &self.column_specs,
                eff_height,
                theme.preset_id,
                cell_padding,
            );

            // Register hit region for this row (if hit testing enabled)
            if let Some(id) = self.hit_id {
                // Register the original row_idx so click handlers know the actual data item
                frame.register_hit(row_area, id, HitRegion::Content, row_idx as u64);
            }

            if let Some(parent_id) = a11y_table_id {
                let row_bounds = row_area.intersection(&frame.buffer.current_scissor());
                if !row_bounds.is_empty() {
                    let row_label: String = row
                        .cells
                        .iter()
                        .filter_map(|cell| {
                            cell.lines()
                                .first()
                                .map(|line| line.to_plain_text())
                                .filter(|text| !text.trim().is_empty())
                        })
                        .collect::<Vec<_>>()
                        .join(" | ");
                    let mut row_node = ftui_a11y::node::A11yNodeInfo::new(
                        parent_id.wrapping_add(1).wrapping_add(row_idx as u64),
                        ftui_a11y::node::A11yRole::TableRow,
                        row_bounds,
                    )
                    .with_parent(parent_id);
                    if !row_label.is_empty() {
                        row_node = row_node.with_name(row_label);
                    }
                    row_node.state.selected = is_selected;
                    frame.push_a11y(row_node);
                }
            }

            rendered_rows = rendered_rows.saturating_add(1);
            y = y
                .saturating_add(eff_height)
                .saturating_add(row.bottom_margin);
        }

        #[cfg(feature = "tracing")]
        table_span.record("rendered_rows", rendered_rows as u64);
        frame.buffer.pop_scissor();
    }
}

/// Compute effective row height taking into account any wrapped columns,
/// capped at `theme_row_height` (or `row.height` if already larger).
fn effective_row_height(
    row: &Row,
    col_rects: &[Rect],
    column_specs: &[ColumnSpec],
    theme_row_height: u8,
    cell_padding: u16,
) -> u16 {
    let mut h = row.height;
    let pad_total = cell_padding.saturating_mul(2);
    for (col_idx, cell) in row.cells.iter().enumerate() {
        let spec = column_specs.get(col_idx).copied().unwrap_or_default();
        if spec.truncation == Truncate::Wrap && col_idx < col_rects.len() {
            let col_w = col_rects[col_idx].width.saturating_sub(pad_total) as usize;
            if col_w > 0 {
                let mut cell_lines = 0usize;
                for line in cell.lines() {
                    let wrapped = line.wrap(col_w, ftui_text::WrapMode::WordChar);
                    cell_lines = cell_lines.saturating_add(wrapped.len().max(1));
                }
                h = h.max(u16::try_from(cell_lines).unwrap_or(u16::MAX));
            }
        }
    }
    let max_h = (theme_row_height as u16).max(row.height);
    h.min(max_h)
}

#[allow(clippy::too_many_arguments)]
fn render_row(
    row: &Row,
    col_rects: &[Rect],
    frame: &mut Frame,
    y: u16,
    base_style: Style,
    section: TableSection,
    row_idx: Option<usize>,
    effects: Option<(&TableEffectResolver<'_>, f32)>,
    column_effects: bool,
    column_specs: &[ColumnSpec],
    rendered_height: u16,
    preset_id: Option<TablePresetId>,
    cell_padding: u16,
) {
    let apply_styling = frame.buffer.degradation.apply_styling();
    let row_effect_base = if apply_styling {
        if let Some((resolver, phase)) = effects {
            if !column_effects {
                let scope = TableEffectScope {
                    section,
                    row: row_idx,
                    column: None,
                };
                Some(resolver.resolve(base_style, scope, phase))
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    let is_ascii_theme = preset_id == Some(TablePresetId::TerminalClassic);
    let (ellipsis_str, ellipsis_width) = if is_ascii_theme {
        ("...", 3)
    } else {
        ("…", 1)
    };
    let pad_total = cell_padding.saturating_mul(2);

    for (col_idx, cell_text) in row.cells.iter().enumerate() {
        if col_idx >= col_rects.len() {
            break;
        }
        let rect = col_rects[col_idx];
        if rect.width <= pad_total {
            continue;
        }
        let cell_area = Rect::new(
            rect.x.saturating_add(cell_padding),
            y,
            rect.width.saturating_sub(pad_total),
            rendered_height,
        );
        if cell_area.width == 0 {
            continue;
        }
        let scope = if effects.is_some() {
            Some(TableEffectScope {
                section,
                row: row_idx,
                column: if column_effects { Some(col_idx) } else { None },
            })
        } else {
            None
        };
        let column_effect_base = if apply_styling && column_effects {
            if let (Some((resolver, phase)), Some(scope)) = (effects, scope) {
                Some(resolver.resolve(base_style, scope, phase))
            } else {
                None
            }
        } else {
            None
        };

        let spec = column_specs.get(col_idx).copied().unwrap_or_default();
        let max_w = cell_area.width as usize;

        match spec.truncation {
            Truncate::Wrap => {
                let mut line_idx = 0usize;
                let max_lines = rendered_height as usize;
                for line in cell_text.lines() {
                    if line_idx >= max_lines {
                        break;
                    }
                    let wrapped = line.wrap(max_w, ftui_text::WrapMode::WordChar);
                    if wrapped.is_empty() {
                        line_idx += 1;
                    } else {
                        for wline in wrapped {
                            if line_idx >= max_lines {
                                break;
                            }
                            let line_width = wline
                                .spans()
                                .iter()
                                .map(|s| ftui_core::text_width::display_width(&s.content))
                                .sum::<usize>();
                            render_cell_spans(
                                wline.spans(),
                                line_width,
                                cell_area,
                                cell_area.y.saturating_add(line_idx as u16),
                                spec.alignment,
                                apply_styling,
                                base_style,
                                effects,
                                scope,
                                column_effect_base,
                                row_effect_base,
                                frame,
                            );
                            line_idx += 1;
                        }
                    }
                }
            }
            Truncate::Ellipsis => {
                for (line_idx, line) in cell_text
                    .lines()
                    .iter()
                    .take(rendered_height as usize)
                    .enumerate()
                {
                    let line_y = cell_area.y.saturating_add(line_idx as u16);
                    let line_width = line
                        .spans()
                        .iter()
                        .map(|s| ftui_core::text_width::display_width(&s.content))
                        .sum::<usize>();
                    if line_width <= max_w {
                        render_cell_spans(
                            line.spans(),
                            line_width,
                            cell_area,
                            line_y,
                            spec.alignment,
                            apply_styling,
                            base_style,
                            effects,
                            scope,
                            column_effect_base,
                            row_effect_base,
                            frame,
                        );
                    } else if max_w <= ellipsis_width {
                        let s = if is_ascii_theme {
                            &ellipsis_str[..max_w.min(ellipsis_str.len())]
                        } else if max_w >= 1 {
                            "…"
                        } else {
                            ""
                        };
                        let spans = [Span::raw(s)];
                        render_cell_spans(
                            &spans,
                            ftui_core::text_width::display_width(s),
                            cell_area,
                            line_y,
                            spec.alignment,
                            apply_styling,
                            base_style,
                            effects,
                            scope,
                            column_effect_base,
                            row_effect_base,
                            frame,
                        );
                    } else {
                        let budget = max_w - ellipsis_width;
                        let mut truncated_spans: ftui_layout::smallvec::SmallVec<[Span<'_>; 4]> =
                            ftui_layout::smallvec::SmallVec::new();
                        let mut used = 0usize;
                        let mut hit_limit = false;
                        for span in line.spans() {
                            let content: &str = span.content.as_ref();
                            let mut end_byte = 0usize;
                            for (byte_idx, g) in
                                unicode_segmentation::UnicodeSegmentation::grapheme_indices(
                                    content, true,
                                )
                            {
                                let gw = ftui_core::text_width::grapheme_width(g);
                                if gw == 0 {
                                    end_byte = byte_idx + g.len();
                                    continue;
                                }
                                if used + gw > budget {
                                    hit_limit = true;
                                    break;
                                }
                                end_byte = byte_idx + g.len();
                                used += gw;
                            }
                            if end_byte > 0 {
                                let mut s = Span::styled(
                                    &content[..end_byte],
                                    span.style.unwrap_or_default(),
                                );
                                s.link = span.link.clone();
                                truncated_spans.push(s);
                            }
                            if hit_limit {
                                break;
                            }
                        }
                        let last_style = truncated_spans
                            .last()
                            .and_then(|s| s.style)
                            .unwrap_or(base_style);
                        truncated_spans.push(Span::styled(ellipsis_str, last_style));
                        render_cell_spans(
                            &truncated_spans,
                            used + ellipsis_width,
                            cell_area,
                            line_y,
                            spec.alignment,
                            apply_styling,
                            base_style,
                            effects,
                            scope,
                            column_effect_base,
                            row_effect_base,
                            frame,
                        );
                    }
                }
            }
            Truncate::Clip => {
                for (line_idx, line) in cell_text
                    .lines()
                    .iter()
                    .take(rendered_height as usize)
                    .enumerate()
                {
                    let line_width = line
                        .spans()
                        .iter()
                        .map(|s| ftui_core::text_width::display_width(&s.content))
                        .sum::<usize>();
                    render_cell_spans(
                        line.spans(),
                        line_width,
                        cell_area,
                        cell_area.y.saturating_add(line_idx as u16),
                        spec.alignment,
                        apply_styling,
                        base_style,
                        effects,
                        scope,
                        column_effect_base,
                        row_effect_base,
                        frame,
                    );
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_cell_spans(
    spans: &[Span<'_>],
    line_width: usize,
    cell_area: Rect,
    line_y: u16,
    alignment: Alignment,
    apply_styling: bool,
    base_style: Style,
    effects: Option<(&TableEffectResolver<'_>, f32)>,
    scope: Option<TableEffectScope>,
    column_effect_base: Option<Style>,
    row_effect_base: Option<Style>,
    frame: &mut Frame,
) {
    let left_offset = match alignment {
        Alignment::Left => 0,
        Alignment::Center => (cell_area.width as usize).saturating_sub(line_width) / 2,
        Alignment::Right => (cell_area.width as usize).saturating_sub(line_width),
    };

    let mut x = cell_area.x.saturating_add(left_offset as u16);

    for span in spans {
        let mut span_style = if apply_styling {
            match span.style {
                Some(s) => s.merge(&base_style),
                None => base_style,
            }
        } else {
            Style::default()
        };

        if let (Some((resolver, phase)), Some(scope)) = (effects, scope) {
            if span.style.is_none() {
                if let Some(base_effect) = column_effect_base.or(row_effect_base) {
                    span_style = base_effect;
                } else {
                    span_style = resolver.resolve(span_style, scope, phase);
                }
            } else {
                span_style = resolver.resolve(span_style, scope, phase);
            }
        }

        x = crate::draw_text_span_with_link(
            frame,
            x,
            line_y,
            &span.content,
            span_style,
            cell_area.right(),
            span.link.as_deref(),
        );
        if x >= cell_area.right() {
            break;
        }
    }
}

fn theme_has_column_effects(theme: &TableTheme) -> bool {
    theme.effects.iter().any(|rule| {
        matches!(
            rule.target,
            TableEffectTarget::Column(_) | TableEffectTarget::ColumnRange { .. }
        )
    })
}

fn divider_char(block: Option<&Block<'_>>, use_unicode_borders: bool) -> char {
    if !use_unicode_borders {
        return crate::borders::BorderSet::ASCII.vertical;
    }
    block
        .map(|b| b.border_set().vertical)
        .unwrap_or(crate::borders::BorderSet::SQUARE.vertical)
}

fn draw_vertical_dividers(
    buf: &mut Buffer,
    row_area: Rect,
    col_rects: &[Rect],
    divider_char: char,
    style: Style,
) {
    if col_rects.len() < 2 || row_area.is_empty() {
        return;
    }

    for pair in col_rects.windows(2) {
        let (left, right) = if pair[0].x <= pair[1].x {
            (pair[0], pair[1])
        } else {
            (pair[1], pair[0])
        };
        let gap = right.x.saturating_sub(left.right());
        if gap == 0 {
            continue;
        }
        let x = left.right();
        if x >= row_area.right() {
            continue;
        }
        let mut cell = Cell::from_char(divider_char);
        apply_style(&mut cell, style);
        for y in row_area.y..row_area.bottom() {
            buf.set_fast(x, y, cell);
        }
    }
}

impl MeasurableWidget for Table<'_> {
    fn measure(&self, _available: Size) -> SizeConstraints {
        if self.rows.is_empty() && self.header.is_none() {
            return SizeConstraints::ZERO;
        }

        let col_count = self.widths.len();
        if col_count == 0 {
            return SizeConstraints::ZERO;
        }

        let cell_padding = self.effective_cell_padding();
        let pad_extra = cell_padding.saturating_mul(2);
        let row_widths = Self::compute_intrinsic_widths(&self.rows, None, col_count, cell_padding);

        // Total width = sum of max(row_width, header_width) + column spacing
        let separator_width = if col_count > 1 {
            ((col_count - 1) as u16).saturating_mul(self.effective_column_spacing())
        } else {
            0
        };

        let mut summed_col_width = 0u16;
        for (i, &r_w) in row_widths.iter().enumerate() {
            let h_w = self
                .header
                .as_ref()
                .and_then(|h| h.cells.get(i))
                .map(|c| (c.width().min(u16::MAX as usize) as u16).saturating_add(pad_extra))
                .unwrap_or(0);
            summed_col_width = summed_col_width.saturating_add(r_w.max(h_w));
        }

        let content_width = summed_col_width.saturating_add(separator_width);

        // Total height = header height + row heights + margins
        // Use saturating arithmetic to prevent overflow with many rows
        let header_height = self
            .header
            .as_ref()
            .map(|h| h.height.saturating_add(h.bottom_margin))
            .unwrap_or(0);

        let rows_height: u16 = self.rows.iter().fold(0u16, |acc, r| {
            acc.saturating_add(r.height.saturating_add(r.bottom_margin))
        });

        let content_height = header_height.saturating_add(rows_height);

        // Add block overhead if present
        let (block_width, block_height) = self
            .block
            .as_ref()
            .map(|b| {
                let inner = b.inner(Rect::new(0, 0, 100, 100));
                let w_overhead = 100u16.saturating_sub(inner.width);
                let h_overhead = 100u16.saturating_sub(inner.height);
                (w_overhead, h_overhead)
            })
            .unwrap_or((0, 0));

        let total_width = content_width.saturating_add(block_width);
        let total_height = content_height.saturating_add(block_height);
        let min_width = u16::try_from(col_count)
            .unwrap_or(u16::MAX)
            .saturating_add(block_width)
            .min(total_width);
        let min_height = header_height
            .max(1)
            .saturating_add(block_height)
            .min(total_height);

        SizeConstraints {
            min: Size::new(min_width, min_height),
            preferred: Size::new(total_width, total_height),
            max: Some(Size::new(total_width, total_height)), // Fixed content size
        }
    }

    fn has_intrinsic_size(&self) -> bool {
        !self.rows.is_empty() || self.header.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ftui_render::buffer::Buffer;
    use ftui_render::cell::PackedRgba;
    use ftui_render::grapheme_pool::GraphemePool;
    use ftui_text::{Line, Span};
    #[cfg(feature = "tracing")]
    use std::sync::{Arc, Mutex};
    #[cfg(feature = "tracing")]
    use tracing::Subscriber;
    #[cfg(feature = "tracing")]
    use tracing_subscriber::Layer;
    #[cfg(feature = "tracing")]
    use tracing_subscriber::layer::{Context, SubscriberExt};

    fn cell_char(buf: &Buffer, x: u16, y: u16) -> Option<char> {
        buf.get(x, y).and_then(|c| c.content.as_char())
    }

    fn cell_fg(buf: &Buffer, x: u16, y: u16) -> Option<PackedRgba> {
        buf.get(x, y).map(|c| c.fg)
    }

    fn row_text(buf: &Buffer, y: u16) -> String {
        let width = buf.width();
        let mut actual = String::new();
        for x in 0..width {
            let ch = buf
                .get(x, y)
                .and_then(|cell| cell.content.as_char())
                .unwrap_or(' ');
            actual.push(ch);
        }
        actual.trim().to_string()
    }

    fn raw_row_text(buf: &Buffer, y: u16) -> String {
        let width = buf.width();
        let mut actual = String::new();
        for x in 0..width {
            let ch = buf
                .get(x, y)
                .and_then(|cell| cell.content.as_char())
                .unwrap_or(' ');
            actual.push(ch);
        }
        actual
    }

    #[cfg(feature = "tracing")]
    #[derive(Debug, Default)]
    struct TableTraceState {
        span_count: usize,
        has_total_rows_field: bool,
        has_rendered_rows_field: bool,
        total_rows: Vec<u64>,
        rendered_rows: Vec<u64>,
    }

    #[cfg(feature = "tracing")]
    struct TableTraceCapture {
        state: Arc<Mutex<TableTraceState>>,
    }

    #[cfg(feature = "tracing")]
    #[derive(Default)]
    struct TableRenderVisitor {
        total_rows: Option<u64>,
        rendered_rows: Option<u64>,
    }

    #[cfg(feature = "tracing")]
    impl tracing::field::Visit for TableRenderVisitor {
        fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
            match field.name() {
                "total_rows" => self.total_rows = Some(value),
                "rendered_rows" => self.rendered_rows = Some(value),
                _ => {}
            }
        }

        fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
            if let Ok(value) = u64::try_from(value) {
                self.record_u64(field, value);
            }
        }

        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            let value = format!("{value:?}");
            if let Ok(parsed) = value.parse::<u64>() {
                self.record_u64(field, parsed);
            }
        }
    }

    #[cfg(feature = "tracing")]
    impl<S> Layer<S> for TableTraceCapture
    where
        S: Subscriber + for<'lookup> tracing_subscriber::registry::LookupSpan<'lookup>,
    {
        fn on_new_span(
            &self,
            attrs: &tracing::span::Attributes<'_>,
            _id: &tracing::Id,
            _ctx: Context<'_, S>,
        ) {
            if attrs.metadata().name() != "table.render" {
                return;
            }

            let mut visitor = TableRenderVisitor::default();
            attrs.record(&mut visitor);
            let fields = attrs.metadata().fields();

            let mut state = self.state.lock().expect("table trace state lock");
            state.span_count += 1;
            state.has_total_rows_field |= fields.field("total_rows").is_some();
            state.has_rendered_rows_field |= fields.field("rendered_rows").is_some();
            if let Some(total_rows) = visitor.total_rows {
                state.total_rows.push(total_rows);
            }
            if let Some(rendered_rows) = visitor.rendered_rows {
                state.rendered_rows.push(rendered_rows);
            }
        }

        fn on_record(
            &self,
            id: &tracing::Id,
            values: &tracing::span::Record<'_>,
            ctx: Context<'_, S>,
        ) {
            let Some(span_ref) = ctx.span(id) else {
                return;
            };
            if span_ref.metadata().name() != "table.render" {
                return;
            }

            let mut visitor = TableRenderVisitor::default();
            values.record(&mut visitor);

            let mut state = self.state.lock().expect("table trace state lock");
            if let Some(total_rows) = visitor.total_rows {
                state.total_rows.push(total_rows);
            }
            if let Some(rendered_rows) = visitor.rendered_rows {
                state.rendered_rows.push(rendered_rows);
            }
        }
    }

    // --- Row builder tests ---

    #[test]
    fn row_new_from_strings() {
        let row = Row::new(["A", "B", "C"]);
        assert_eq!(row.cells.len(), 3);
        assert_eq!(row.height, 1);
        assert_eq!(row.bottom_margin, 0);
    }

    #[test]
    fn row_builder_methods() {
        let row = Row::new(["X"])
            .height(3)
            .bottom_margin(1)
            .style(Style::new().bold());
        assert_eq!(row.height, 3);
        assert_eq!(row.bottom_margin, 1);
        assert!(row.style.has_attr(ftui_style::StyleFlags::BOLD));
    }

    #[test]
    fn row_height_zero_clamps_to_one() {
        let row = Row::new(["X"]).height(0);
        assert_eq!(row.height, 1);
    }

    // --- TableState tests ---

    #[test]
    fn table_state_default() {
        let state = TableState::default();
        assert_eq!(state.selected, None);
        assert_eq!(state.offset, 0);
    }

    #[test]
    fn table_state_select() {
        let mut state = TableState::default();
        state.select(Some(5));
        assert_eq!(state.selected, Some(5));
        assert_eq!(state.offset, 0);
    }

    #[test]
    fn table_state_deselect_preserves_offset() {
        let mut state = TableState {
            offset: 10,
            ..Default::default()
        };
        state.select(Some(3));
        assert_eq!(state.selected, Some(3));
        state.select(None);
        assert_eq!(state.selected, None);
        assert_eq!(state.offset, 10);
    }

    #[test]
    fn table_state_scroll_down_is_overflow_safe() {
        // Ensure `scroll_down` cannot wrap on invalid persisted offsets.
        let mut state = TableState {
            offset: usize::MAX - 1,
            ..Default::default()
        };
        state.scroll_down(10, 100);
        assert_eq!(state.offset, 99);
    }

    // --- Table rendering tests ---

    #[test]
    fn render_zero_area() {
        let table = Table::new([Row::new(["A"])], [Constraint::Fixed(5)]);
        let area = Rect::new(0, 0, 0, 0);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(1, 1, &mut pool);
        Widget::render(&table, area, &mut frame);
        // Should not panic
    }

    #[test]
    fn render_empty_rows() {
        let table = Table::new(Vec::<Row>::new(), [Constraint::Fixed(5)]);
        let area = Rect::new(0, 0, 10, 5);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 5, &mut pool);
        Widget::render(&table, area, &mut frame);
        // Should not panic; no content rendered
    }

    #[test]
    fn render_empty_rows_clears_stale_viewport() {
        let table = Table::new(Vec::<Row>::new(), [Constraint::Fixed(5)]);
        let area = Rect::new(0, 0, 10, 3);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 3, &mut pool);
        frame.buffer.fill(area, Cell::from_char('X'));

        Widget::render(&table, area, &mut frame);

        assert_eq!(raw_row_text(&frame.buffer, 0), "          ");
        assert_eq!(raw_row_text(&frame.buffer, 1), "          ");
        assert_eq!(raw_row_text(&frame.buffer, 2), "          ");
    }

    #[test]
    fn render_single_row_single_column() {
        let table = Table::new([Row::new(["Hello"])], [Constraint::Fixed(10)]);
        let area = Rect::new(0, 0, 10, 3);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 3, &mut pool);
        Widget::render(&table, area, &mut frame);

        assert_eq!(cell_char(&frame.buffer, 0, 0), Some('H'));
        assert_eq!(cell_char(&frame.buffer, 1, 0), Some('e'));
        assert_eq!(cell_char(&frame.buffer, 4, 0), Some('o'));
    }

    #[test]
    fn render_shorter_cell_clears_stale_suffix() {
        let area = Rect::new(0, 0, 10, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 1, &mut pool);

        let long = Table::new([Row::new(["Hello"])], [Constraint::Fixed(10)]);
        Widget::render(&long, area, &mut frame);

        let short = Table::new([Row::new(["Hi"])], [Constraint::Fixed(10)]);
        Widget::render(&short, area, &mut frame);

        assert_eq!(raw_row_text(&frame.buffer, 0), "Hi        ");
    }

    #[test]
    fn render_multiple_rows() {
        let table = Table::new(
            [Row::new(["AA", "BB"]), Row::new(["CC", "DD"])],
            [Constraint::Fixed(4), Constraint::Fixed(4)],
        );
        let area = Rect::new(0, 0, 10, 3);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 3, &mut pool);
        Widget::render(&table, area, &mut frame);

        // First row
        assert_eq!(cell_char(&frame.buffer, 0, 0), Some('A'));
        // Second row
        assert_eq!(cell_char(&frame.buffer, 0, 1), Some('C'));
    }

    #[test]
    fn render_with_header() {
        let header = Row::new(["Name", "Val"]);
        let table = Table::new(
            [Row::new(["foo", "42"])],
            [Constraint::Fixed(5), Constraint::Fixed(4)],
        )
        .header(header);

        let area = Rect::new(0, 0, 10, 3);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 3, &mut pool);
        Widget::render(&table, area, &mut frame);

        // Header on row 0
        assert_eq!(cell_char(&frame.buffer, 0, 0), Some('N'));
        // Data on row 1
        assert_eq!(cell_char(&frame.buffer, 0, 1), Some('f'));
    }

    #[test]
    fn render_shorter_header_clears_stale_suffix() {
        let area = Rect::new(0, 0, 10, 2);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 2, &mut pool);

        let long =
            Table::new([Row::new(["row"])], [Constraint::Fixed(10)]).header(Row::new(["Header"]));
        Widget::render(&long, area, &mut frame);

        let short =
            Table::new([Row::new(["row"])], [Constraint::Fixed(10)]).header(Row::new(["H"]));
        Widget::render(&short, area, &mut frame);

        assert_eq!(raw_row_text(&frame.buffer, 0), "H         ");
    }

    #[test]
    fn zero_height_row_clamps_and_preserves_vertical_flow() {
        let table = Table::new(
            [Row::new(["A"]).height(0), Row::new(["B"])],
            [Constraint::Fixed(3)],
        );
        let area = Rect::new(0, 0, 3, 2);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(3, 2, &mut pool);
        Widget::render(&table, area, &mut frame);

        assert_eq!(cell_char(&frame.buffer, 0, 0), Some('A'));
        assert_eq!(cell_char(&frame.buffer, 0, 1), Some('B'));
    }

    #[test]
    fn zero_height_header_clamps_to_one_and_offsets_rows() {
        let header = Row::new(["H"]).height(0);
        let table = Table::new([Row::new(["D"])], [Constraint::Fixed(3)]).header(header);

        let area = Rect::new(0, 0, 3, 2);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(3, 2, &mut pool);
        Widget::render(&table, area, &mut frame);

        assert_eq!(cell_char(&frame.buffer, 0, 0), Some('H'));
        assert_eq!(cell_char(&frame.buffer, 0, 1), Some('D'));
    }

    #[test]
    fn render_with_block() {
        let table = Table::new([Row::new(["X"])], [Constraint::Fixed(5)]).block(Block::bordered());

        let area = Rect::new(0, 0, 10, 5);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 5, &mut pool);
        Widget::render(&table, area, &mut frame);

        // Content should be inside the block border + padding
        assert_eq!(cell_char(&frame.buffer, 2, 2), Some('X'));
    }

    #[test]
    fn stateful_render_with_selection() {
        let table = Table::new(
            [Row::new(["A"]), Row::new(["B"]), Row::new(["C"])],
            [Constraint::Fixed(5)],
        )
        .highlight_style(Style::new().bold());

        let area = Rect::new(0, 0, 5, 3);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 3, &mut pool);
        let mut state = TableState::default();
        state.select(Some(1));

        StatefulWidget::render(&table, area, &mut frame, &mut state);
        // Selected row should have the highlight style applied
        // Row 1 (index 1) should render "B"
        assert_eq!(cell_char(&frame.buffer, 0, 1), Some('B'));
    }

    #[test]
    fn row_style_merge_precedence_and_span_override() {
        let base_fg = PackedRgba::rgb(10, 0, 0);
        let selected_fg = PackedRgba::rgb(20, 0, 0);
        let hovered_fg = PackedRgba::rgb(30, 0, 0);
        let table_fg = PackedRgba::rgb(40, 0, 0);
        let row_fg = PackedRgba::rgb(50, 0, 0);
        let highlight_fg = PackedRgba::rgb(60, 0, 0);
        let span_fg = PackedRgba::rgb(70, 0, 0);

        let base_row = Style::new().fg(base_fg);
        let theme = TableTheme {
            row: base_row,
            row_alt: base_row,
            row_selected: Style::new().fg(selected_fg),
            row_hover: Style::new().fg(hovered_fg),
            ..Default::default()
        };

        let text = Text::from_line(Line::from_spans([
            Span::raw("A"),
            Span::styled("B", Style::new().fg(span_fg)),
        ]));

        let table = Table::new(
            [Row::new([text]).style(Style::new().fg(row_fg))],
            [Constraint::Fixed(2)],
        )
        .style(Style::new().fg(table_fg))
        .highlight_style(Style::new().fg(highlight_fg))
        .theme(theme);

        let area = Rect::new(0, 0, 2, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(2, 1, &mut pool);
        let mut state = TableState {
            selected: Some(0),
            hovered: Some(0),
            ..Default::default()
        };

        StatefulWidget::render(&table, area, &mut frame, &mut state);

        assert_eq!(cell_fg(&frame.buffer, 0, 0), Some(highlight_fg));
        assert_eq!(cell_fg(&frame.buffer, 1, 0), Some(span_fg));
    }

    #[test]
    fn selection_below_offset_adjusts_offset() {
        let mut state = TableState {
            offset: 5,
            selected: Some(2), // Selected is below offset
            persistence_id: None,
            ..Default::default()
        };

        let table = Table::new(
            (0..10).map(|i| Row::new([format!("Row {i}")])),
            [Constraint::Fixed(10)],
        );
        let area = Rect::new(0, 0, 10, 3);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 3, &mut pool);
        StatefulWidget::render(&table, area, &mut frame, &mut state);

        // Offset should have been adjusted down to selected
        assert_eq!(state.offset, 2);
    }

    #[test]
    fn table_clamps_offset_to_fill_viewport_on_resize() {
        let rows: Vec<Row> = (0..10).map(|i| Row::new([format!("Row {i}")])).collect();
        let table = Table::new(rows, [Constraint::Min(10)]);

        let mut pool = GraphemePool::new();
        let mut state = TableState {
            offset: 7,
            ..Default::default()
        };

        // Small viewport: show 7, 8, 9.
        let area_small = Rect::new(0, 0, 10, 3);
        let mut frame_small = Frame::new(10, 3, &mut pool);
        StatefulWidget::render(&table, area_small, &mut frame_small, &mut state);
        assert_eq!(state.offset, 7);
        assert_eq!(row_text(&frame_small.buffer, 0), "Row 7");
        assert_eq!(row_text(&frame_small.buffer, 2), "Row 9");

        // Larger viewport: offset should pull back to fill (5..9).
        let area_large = Rect::new(0, 0, 10, 5);
        let mut frame_large = Frame::new(10, 5, &mut pool);
        StatefulWidget::render(&table, area_large, &mut frame_large, &mut state);
        assert_eq!(state.offset, 5);
        assert_eq!(row_text(&frame_large.buffer, 0), "Row 5");
        assert_eq!(row_text(&frame_large.buffer, 4), "Row 9");
    }

    #[test]
    fn table_clamps_offset_to_fill_viewport_with_variable_row_heights() {
        // Rows 0..8: height 1
        // Row 9: height 5
        // View height 10 should show rows 4..9 (with row 9 taking 5 lines).
        let mut rows: Vec<Row> = (0..9).map(|i| Row::new([format!("Row {i}")])).collect();
        rows.push(Row::new(["Row 9"]).height(5));
        let table = Table::new(rows, [Constraint::Min(10)]);

        let mut pool = GraphemePool::new();
        let mut state = TableState {
            offset: 9,
            ..Default::default()
        };

        let area = Rect::new(0, 0, 10, 10);
        let mut frame = Frame::new(10, 10, &mut pool);
        StatefulWidget::render(&table, area, &mut frame, &mut state);

        assert_eq!(state.offset, 4);
        assert_eq!(row_text(&frame.buffer, 0), "Row 4");
    }

    #[test]
    fn selection_invalid_index_falls_back_to_first_row() {
        let table = Table::new([Row::new(["A"]), Row::new(["B"])], [Constraint::Fixed(5)]);
        let area = Rect::new(0, 0, 5, 2);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 2, &mut pool);
        let mut state = TableState {
            offset: 0,
            selected: Some(99),
            persistence_id: None,
            ..Default::default()
        };

        StatefulWidget::render(&table, area, &mut frame, &mut state);
        assert_eq!(state.selected, Some(0));
    }

    #[test]
    fn selection_with_header_accounts_for_header_height() {
        let header = Row::new(["H"]);
        let table =
            Table::new([Row::new(["A"]), Row::new(["B"])], [Constraint::Fixed(5)]).header(header);

        let area = Rect::new(0, 0, 5, 2);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 2, &mut pool);
        let mut state = TableState {
            offset: 0,
            selected: Some(1),
            persistence_id: None,
            ..Default::default()
        };

        StatefulWidget::render(&table, area, &mut frame, &mut state);
        assert_eq!(state.offset, 1);
    }

    #[test]
    fn rows_overflow_area_truncated() {
        let table = Table::new(
            (0..20).map(|i| Row::new([format!("R{i}")])),
            [Constraint::Fixed(5)],
        );
        let area = Rect::new(0, 0, 5, 3);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 3, &mut pool);
        Widget::render(&table, area, &mut frame);

        // Only first 3 rows fit
        assert_eq!(cell_char(&frame.buffer, 0, 0), Some('R'));
        assert_eq!(cell_char(&frame.buffer, 1, 0), Some('0'));
        assert_eq!(cell_char(&frame.buffer, 1, 2), Some('2'));
    }

    #[test]
    fn column_spacing_applied() {
        let table = Table::new(
            [Row::new(["A", "B"])],
            [Constraint::Fixed(3), Constraint::Fixed(3)],
        )
        .column_spacing(2);

        let area = Rect::new(0, 0, 10, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 1, &mut pool);
        Widget::render(&table, area, &mut frame);

        // "A" starts at x=0, "B" starts at x=3+2=5 (column width + gap)
        assert_eq!(cell_char(&frame.buffer, 0, 0), Some('A'));
    }

    #[test]
    fn divider_style_overrides_row_style() {
        let row_fg = PackedRgba::rgb(120, 10, 10);
        let divider_fg = PackedRgba::rgb(0, 200, 0);
        let row_style = Style::new().fg(row_fg);
        let theme = TableTheme {
            row: row_style,
            row_alt: row_style,
            divider: Style::new().fg(divider_fg),
            ..Default::default()
        };

        let table = Table::new(
            [Row::new(["AA", "BB"])],
            [Constraint::Fixed(2), Constraint::Fixed(2)],
        )
        .theme(theme);

        let area = Rect::new(0, 0, 5, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 1, &mut pool);
        Widget::render(&table, area, &mut frame);

        assert_eq!(cell_fg(&frame.buffer, 2, 0), Some(divider_fg));
    }

    #[test]
    fn block_border_uses_theme_border_style() {
        let border_fg = PackedRgba::rgb(1, 2, 3);
        let theme = TableTheme {
            border: Style::new().fg(border_fg),
            ..Default::default()
        };

        let table = Table::new([Row::new(["X"])], [Constraint::Fixed(1)])
            .block(Block::bordered())
            .theme(theme);

        let area = Rect::new(0, 0, 3, 3);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(3, 3, &mut pool);
        Widget::render(&table, area, &mut frame);

        assert_eq!(cell_fg(&frame.buffer, 0, 0), Some(border_fg));
    }

    #[test]
    fn render_clips_long_cell_to_column_width() {
        let table = Table::new([Row::new(["ABCDE"])], [Constraint::Fixed(3)]);
        let area = Rect::new(0, 0, 3, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(4, 1, &mut pool);
        Widget::render(&table, area, &mut frame);

        assert_eq!(cell_char(&frame.buffer, 0, 0), Some('A'));
        assert_eq!(cell_char(&frame.buffer, 1, 0), Some('B'));
        assert_eq!(cell_char(&frame.buffer, 2, 0), Some('C'));
        assert_ne!(cell_char(&frame.buffer, 3, 0), Some('D'));
    }

    #[test]
    fn render_multiline_cell_respects_row_height() {
        let table = Table::new([Row::new(["A\nB"]).height(1)], [Constraint::Fixed(3)]);
        let area = Rect::new(0, 0, 3, 2);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(3, 2, &mut pool);
        Widget::render(&table, area, &mut frame);

        assert_eq!(cell_char(&frame.buffer, 0, 0), Some('A'));
        assert_ne!(cell_char(&frame.buffer, 0, 1), Some('B'));
    }

    #[test]
    fn render_multiline_cell_draws_second_line_when_height_allows() {
        let table = Table::new([Row::new(["A\nB"]).height(2)], [Constraint::Fixed(3)]);
        let area = Rect::new(0, 0, 3, 2);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(3, 2, &mut pool);
        Widget::render(&table, area, &mut frame);

        assert_eq!(cell_char(&frame.buffer, 0, 0), Some('A'));
        assert_eq!(cell_char(&frame.buffer, 0, 1), Some('B'));
    }

    #[test]
    fn more_cells_than_columns_truncated() {
        let table = Table::new(
            [Row::new(["A", "B", "C", "D"])],
            [Constraint::Fixed(3), Constraint::Fixed(3)],
        );
        let area = Rect::new(0, 0, 8, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(8, 1, &mut pool);
        Widget::render(&table, area, &mut frame);
        // Should not panic; extra cells beyond column count are skipped
    }

    #[test]
    fn header_too_tall_for_area() {
        let header = Row::new(["H"]).height(10);
        let table = Table::new([Row::new(["X"])], [Constraint::Fixed(5)]).header(header);

        let area = Rect::new(0, 0, 5, 3);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 3, &mut pool);
        Widget::render(&table, area, &mut frame);
        // Header doesn't fit; should return early without rendering data
    }

    #[test]
    fn row_with_bottom_margin() {
        let table = Table::new(
            [Row::new(["A"]).bottom_margin(1), Row::new(["B"])],
            [Constraint::Fixed(5)],
        );
        let area = Rect::new(0, 0, 5, 4);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 4, &mut pool);
        Widget::render(&table, area, &mut frame);

        // Row "A" at y=0, margin leaves y=1 empty, row "B" at y=2
        assert_eq!(cell_char(&frame.buffer, 0, 0), Some('A'));
        assert_eq!(cell_char(&frame.buffer, 0, 2), Some('B'));
    }

    #[test]
    fn table_registers_hit_regions() {
        let table = Table::new(
            [Row::new(["A"]), Row::new(["B"]), Row::new(["C"])],
            [Constraint::Fixed(5)],
        )
        .hit_id(HitId::new(99));

        let area = Rect::new(0, 0, 5, 3);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::with_hit_grid(5, 3, &mut pool);
        let mut state = TableState::default();
        StatefulWidget::render(&table, area, &mut frame, &mut state);

        // Each row should have a hit region with the row index as data
        let hit0 = frame.hit_test(2, 0);
        let hit1 = frame.hit_test(2, 1);
        let hit2 = frame.hit_test(2, 2);

        assert_eq!(hit0, Some((HitId::new(99), HitRegion::Content, 0)));
        assert_eq!(hit1, Some((HitId::new(99), HitRegion::Content, 1)));
        assert_eq!(hit2, Some((HitId::new(99), HitRegion::Content, 2)));
    }

    #[test]
    fn table_no_hit_without_hit_id() {
        let table = Table::new([Row::new(["A"])], [Constraint::Fixed(5)]);
        let area = Rect::new(0, 0, 5, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::with_hit_grid(5, 1, &mut pool);
        let mut state = TableState::default();
        StatefulWidget::render(&table, area, &mut frame, &mut state);

        // No hit region should be registered
        assert!(frame.hit_test(2, 0).is_none());
    }

    #[test]
    fn table_no_hit_without_hit_grid() {
        let table = Table::new([Row::new(["A"])], [Constraint::Fixed(5)]).hit_id(HitId::new(1));
        let area = Rect::new(0, 0, 5, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 1, &mut pool); // No hit grid
        let mut state = TableState::default();
        StatefulWidget::render(&table, area, &mut frame, &mut state);

        // hit_test returns None when no hit grid
        assert!(frame.hit_test(2, 0).is_none());
    }

    // --- MeasurableWidget tests ---

    #[test]
    fn measure_empty_table() {
        let table = Table::new(Vec::<Row>::new(), [Constraint::Fixed(5)]);
        let c = table.measure(Size::MAX);
        assert_eq!(c, SizeConstraints::ZERO);
    }

    #[test]
    fn measure_empty_columns() {
        let table = Table::new([Row::new(["A"])], Vec::<Constraint>::new());
        let c = table.measure(Size::MAX);
        assert_eq!(c, SizeConstraints::ZERO);
    }

    #[test]
    fn measure_single_row() {
        let table = Table::new([Row::new(["Hello"])], [Constraint::Fixed(10)]);
        let c = table.measure(Size::MAX);

        assert_eq!(c.preferred.width, 5); // "Hello" is 5 chars
        assert_eq!(c.preferred.height, 1); // 1 row
        assert!(table.has_intrinsic_size());
    }

    #[test]
    fn measure_multiple_columns() {
        let table = Table::new(
            [Row::new(["A", "BB", "CCC"])],
            [
                Constraint::Fixed(5),
                Constraint::Fixed(5),
                Constraint::Fixed(5),
            ],
        )
        .column_spacing(2);

        let c = table.measure(Size::MAX);

        // Widths: 1 + 2 + 3 = 6, plus 2 gaps of 2 = 4 → total 10
        assert_eq!(c.preferred.width, 10);
        assert_eq!(c.preferred.height, 1);
    }

    #[test]
    fn measure_respects_row_height_and_column_spacing() {
        let table = Table::new(
            [Row::new(["A", "BB"]).height(2)],
            [Constraint::FitContent, Constraint::FitContent],
        )
        .column_spacing(2);

        let c = table.measure(Size::MAX);

        assert_eq!(c.preferred.width, 5);
        assert_eq!(c.preferred.height, 2);
    }

    #[test]
    fn measure_accounts_for_wide_glyphs() {
        let table = Table::new(
            [Row::new(["界", "A"])],
            [Constraint::FitContent, Constraint::FitContent],
        )
        .column_spacing(1);

        let c = table.measure(Size::MAX);

        assert_eq!(c.preferred.width, 4);
        assert_eq!(c.preferred.height, 1);
    }

    #[test]
    fn measure_with_header() {
        let header = Row::new(["Name", "Value"]);
        let table = Table::new(
            [Row::new(["foo", "42"])],
            [Constraint::Fixed(5), Constraint::Fixed(5)],
        )
        .header(header);

        let c = table.measure(Size::MAX);

        // Header "Name" and "Value" are wider than "foo" and "42"
        // Widths: max(4, 3) = 4, max(5, 2) = 5, plus 1 gap = 10
        assert_eq!(c.preferred.width, 10);
        // Height: 1 header + 1 data row = 2
        assert_eq!(c.preferred.height, 2);
    }

    #[test]
    fn measure_with_row_margins() {
        let table = Table::new(
            [
                Row::new(["A"]).bottom_margin(2),
                Row::new(["B"]).bottom_margin(1),
            ],
            [Constraint::Fixed(5)],
        );

        let c = table.measure(Size::MAX);

        // Heights: (1 + 2) + (1 + 1) = 5
        assert_eq!(c.preferred.height, 5);
    }

    #[test]
    fn measure_column_widths_from_max_cell() {
        let table = Table::new(
            [Row::new(["A", "BB"]), Row::new(["CCC", "D"])],
            [Constraint::Fixed(5), Constraint::Fixed(5)],
        )
        .column_spacing(1);

        let c = table.measure(Size::MAX);

        // Column 0: max(1, 3) = 3
        // Column 1: max(2, 1) = 2
        // Total: 3 + 2 + 1 gap = 6
        assert_eq!(c.preferred.width, 6);
        assert_eq!(c.preferred.height, 2);
    }

    #[test]
    fn measure_min_is_column_count() {
        let table = Table::new(
            [Row::new(["A", "B", "C"])],
            [
                Constraint::Fixed(5),
                Constraint::Fixed(5),
                Constraint::Fixed(5),
            ],
        );

        let c = table.measure(Size::MAX);

        // Minimum width should be at least the number of columns
        assert_eq!(c.min.width, 3);
        assert_eq!(c.min.height, 1);
    }

    #[test]
    fn measure_has_intrinsic_size() {
        let empty = Table::new(Vec::<Row>::new(), [Constraint::Fixed(5)]);
        assert!(!empty.has_intrinsic_size());

        let with_rows = Table::new([Row::new(["X"])], [Constraint::Fixed(5)]);
        assert!(with_rows.has_intrinsic_size());

        let header_only =
            Table::new(Vec::<Row>::new(), [Constraint::Fixed(5)]).header(Row::new(["Header"]));
        assert!(header_only.has_intrinsic_size());
    }

    // --- Stateful Persistence tests ---

    use crate::stateful::Stateful;

    #[test]
    fn table_state_with_persistence_id() {
        let state = TableState::default().with_persistence_id("my-table");
        assert_eq!(state.persistence_id(), Some("my-table"));
    }

    #[test]
    fn table_state_default_no_persistence_id() {
        let state = TableState::default();
        assert_eq!(state.persistence_id(), None);
    }

    #[test]
    fn table_state_save_restore_round_trip() {
        let mut state = TableState::default().with_persistence_id("test");
        state.select(Some(5));
        state.offset = 3;
        state.set_sort(Some(2), true);
        state.set_filter("search term");

        let saved = state.save_state();
        assert_eq!(saved.selected, Some(5));
        assert_eq!(saved.offset, 3);
        assert_eq!(saved.sort_column, Some(2));
        assert!(saved.sort_ascending);
        assert_eq!(saved.filter, "search term");

        // Reset state
        state.select(None);
        state.offset = 0;
        state.set_sort(None, false);
        state.set_filter("");
        assert_eq!(state.selected, None);
        assert_eq!(state.offset, 0);
        assert_eq!(state.sort_column(), None);
        assert!(!state.sort_ascending());
        assert!(state.filter().is_empty());

        // Restore
        state.restore_state(saved);
        assert_eq!(state.selected, Some(5));
        assert_eq!(state.offset, 3);
        assert_eq!(state.sort_column(), Some(2));
        assert!(state.sort_ascending());
        assert_eq!(state.filter(), "search term");
    }

    #[test]
    fn table_state_key_uses_persistence_id() {
        let state = TableState::default().with_persistence_id("main-data-table");
        let key = state.state_key().expect("named table has a key");
        assert_eq!(key.widget_type, "Table");
        assert_eq!(key.instance_id, "main-data-table");
    }

    #[test]
    fn table_state_without_id_is_not_persisted() {
        assert!(TableState::default().state_key().is_none());
    }

    #[test]
    fn table_persist_state_default() {
        let persist = TablePersistState::default();
        assert_eq!(persist.selected, None);
        assert_eq!(persist.offset, 0);
        assert_eq!(persist.sort_column, None);
        assert!(!persist.sort_ascending);
        assert!(persist.filter.is_empty());
    }

    // ============================================================================
    // Undo Support Tests
    // ============================================================================

    #[test]
    fn table_state_undo_widget_id_unique() {
        let state1 = TableState::default();
        let state2 = TableState::default();
        assert_ne!(state1.undo_id(), state2.undo_id());
    }

    #[test]
    fn table_state_undo_snapshot_and_restore() {
        let mut state = TableState::default();
        state.select(Some(5));
        state.offset = 2;
        state.set_sort(Some(1), false);
        state.set_filter("test filter");

        // Create snapshot
        let snapshot = state.create_snapshot();

        // Modify state
        state.select(Some(10));
        state.offset = 7;
        state.set_sort(Some(3), true);
        state.set_filter("new filter");

        assert_eq!(state.selected, Some(10));
        assert_eq!(state.offset, 7);
        assert_eq!(state.sort_column(), Some(3));
        assert!(state.sort_ascending());
        assert_eq!(state.filter(), "new filter");

        // Restore snapshot
        assert!(state.restore_snapshot(&*snapshot));

        // Verify restored state
        assert_eq!(state.selected, Some(5));
        assert_eq!(state.offset, 2);
        assert_eq!(state.sort_column(), Some(1));
        assert!(!state.sort_ascending());
        assert_eq!(state.filter(), "test filter");
    }

    #[test]
    fn table_state_undo_ext_sort() {
        let mut state = TableState::default();

        // Initial state
        assert_eq!(state.sort_state(), (None, false));

        // Set sort
        state.set_sort_state(Some(2), true);
        assert_eq!(state.sort_state(), (Some(2), true));

        // Change sort
        state.set_sort_state(Some(0), false);
        assert_eq!(state.sort_state(), (Some(0), false));
    }

    #[test]
    fn table_state_undo_ext_filter() {
        let mut state = TableState::default();

        // Initial state
        assert_eq!(state.filter_text(), "");

        // Set filter
        state.set_filter_text("search term");
        assert_eq!(state.filter_text(), "search term");

        // Clear filter
        state.set_filter_text("");
        assert_eq!(state.filter_text(), "");
    }

    #[test]
    fn table_state_restore_wrong_snapshot_type_fails() {
        use std::any::Any;
        let mut state = TableState::default();
        let wrong_snapshot: Box<dyn Any + Send> = Box::new(42i32);
        assert!(!state.restore_snapshot(&*wrong_snapshot));
    }

    // --- Mouse handling tests ---

    use crate::mouse::MouseResult;
    use ftui_core::event::{MouseButton, MouseEvent, MouseEventKind};

    #[test]
    fn table_state_click_selects() {
        let mut state = TableState::default();
        let event = MouseEvent::new(MouseEventKind::Down(MouseButton::Left), 5, 2);
        let hit = Some((HitId::new(1), HitRegion::Content, 4u64));
        let result = state.handle_mouse(&event, hit, HitId::new(1), 10);
        assert_eq!(result, MouseResult::Selected(4));
        assert_eq!(state.selected, Some(4));
    }

    #[test]
    fn table_state_second_click_activates() {
        let mut state = TableState::default();
        state.select(Some(4));

        let event = MouseEvent::new(MouseEventKind::Down(MouseButton::Left), 5, 2);
        let hit = Some((HitId::new(1), HitRegion::Content, 4u64));
        let result = state.handle_mouse(&event, hit, HitId::new(1), 10);
        assert_eq!(result, MouseResult::Activated(4));
        assert_eq!(state.selected, Some(4));
    }

    #[test]
    fn table_state_click_wrong_id_ignored() {
        let mut state = TableState::default();
        let event = MouseEvent::new(MouseEventKind::Down(MouseButton::Left), 5, 2);
        let hit = Some((HitId::new(99), HitRegion::Content, 4u64));
        let result = state.handle_mouse(&event, hit, HitId::new(1), 10);
        assert_eq!(result, MouseResult::Ignored);
    }

    #[test]
    fn table_state_hover_updates() {
        let mut state = TableState::default();
        let event = MouseEvent::new(MouseEventKind::Moved, 5, 2);
        let hit = Some((HitId::new(1), HitRegion::Content, 3u64));
        let result = state.handle_mouse(&event, hit, HitId::new(1), 10);
        assert_eq!(result, MouseResult::HoverChanged);
        assert_eq!(state.hovered, Some(3));
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn table_state_hover_same_index_ignored() {
        let mut state = {
            let mut s = TableState::default();
            s.hovered = Some(3);
            s
        };
        let event = MouseEvent::new(MouseEventKind::Moved, 5, 2);
        let hit = Some((HitId::new(1), HitRegion::Content, 3u64));
        let result = state.handle_mouse(&event, hit, HitId::new(1), 10);
        assert_eq!(result, MouseResult::Ignored);
        assert_eq!(state.hovered, Some(3));
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn table_state_hover_clears() {
        let mut state = {
            let mut s = TableState::default();
            s.hovered = Some(5);
            s
        };
        let event = MouseEvent::new(MouseEventKind::Moved, 5, 2);
        // No hit (mouse moved off the table)
        let result = state.handle_mouse(&event, None, HitId::new(1), 10);
        assert_eq!(result, MouseResult::HoverChanged);
        assert_eq!(state.hovered, None);
    }

    #[test]
    fn table_state_hover_clear_when_already_none() {
        let mut state = TableState::default();
        let event = MouseEvent::new(MouseEventKind::Moved, 5, 2);
        let result = state.handle_mouse(&event, None, HitId::new(1), 10);
        assert_eq!(result, MouseResult::Ignored);
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn table_state_scroll_wheel_up() {
        let mut state = {
            let mut s = TableState::default();
            s.offset = 10;
            s
        };
        let event = MouseEvent::new(MouseEventKind::ScrollUp, 0, 0);
        let result = state.handle_mouse(&event, None, HitId::new(1), 20);
        assert_eq!(result, MouseResult::Scrolled);
        assert_eq!(state.offset, 7);
    }

    #[test]
    fn table_state_scroll_wheel_down() {
        let mut state = TableState::default();
        let event = MouseEvent::new(MouseEventKind::ScrollDown, 0, 0);
        let result = state.handle_mouse(&event, None, HitId::new(1), 20);
        assert_eq!(result, MouseResult::Scrolled);
        assert_eq!(state.offset, 3);
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn table_state_scroll_down_clamps() {
        let mut state = {
            let mut s = TableState::default();
            s.offset = 18;
            s
        };
        state.scroll_down(5, 20);
        assert_eq!(state.offset, 19);
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn table_state_scroll_up_clamps() {
        let mut state = {
            let mut s = TableState::default();
            s.offset = 1;
            s
        };
        state.scroll_up(5);
        assert_eq!(state.offset, 0);
    }

    // ============================================================================
    // Edge-Case Tests (bd-2rvwb)
    // ============================================================================

    #[test]
    fn row_with_fewer_cells_than_columns() {
        // Row has 1 cell but table declares 3 columns — extra columns should be empty
        let table = Table::new(
            [Row::new(["A"])],
            [
                Constraint::Fixed(3),
                Constraint::Fixed(3),
                Constraint::Fixed(3),
            ],
        );
        let area = Rect::new(0, 0, 12, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(12, 1, &mut pool);
        Widget::render(&table, area, &mut frame);

        assert_eq!(cell_char(&frame.buffer, 0, 0), Some('A'));
        // Columns 2 and 3 should not contain data characters
        assert_ne!(cell_char(&frame.buffer, 4, 0), Some('A'));
    }

    #[test]
    fn column_spacing_zero() {
        // No gap between columns — cells should be adjacent
        let table = Table::new(
            [Row::new(["AB", "CD"])],
            [Constraint::Fixed(2), Constraint::Fixed(2)],
        )
        .column_spacing(0);

        let area = Rect::new(0, 0, 4, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(4, 1, &mut pool);
        Widget::render(&table, area, &mut frame);

        assert_eq!(cell_char(&frame.buffer, 0, 0), Some('A'));
        assert_eq!(cell_char(&frame.buffer, 1, 0), Some('B'));
        assert_eq!(cell_char(&frame.buffer, 2, 0), Some('C'));
        assert_eq!(cell_char(&frame.buffer, 3, 0), Some('D'));
    }

    #[test]
    fn render_with_nonzero_origin() {
        // Table rendered at offset position, not (0,0)
        let table = Table::new([Row::new(["X"])], [Constraint::Fixed(3)]);
        let area = Rect::new(5, 3, 3, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 6, &mut pool);
        Widget::render(&table, area, &mut frame);

        assert_eq!(cell_char(&frame.buffer, 5, 3), Some('X'));
        // Nothing at (0,0)
        assert_ne!(cell_char(&frame.buffer, 0, 0), Some('X'));
    }

    #[test]
    fn single_row_height_exceeds_area() {
        // Row is taller than the viewport — should be clipped via scissor
        let table = Table::new([Row::new(["T"]).height(10)], [Constraint::Fixed(3)]);
        let area = Rect::new(0, 0, 3, 2);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(3, 2, &mut pool);
        Widget::render(&table, area, &mut frame);

        // First line of the row should still render
        assert_eq!(cell_char(&frame.buffer, 0, 0), Some('T'));
    }

    #[test]
    fn selection_and_hover_on_same_row() {
        // Both selected and hovered on same row — both styles should merge
        let selected_fg = PackedRgba::rgb(100, 0, 0);
        let hovered_fg = PackedRgba::rgb(0, 100, 0);
        let highlight_fg = PackedRgba::rgb(0, 0, 100);

        let theme = TableTheme {
            row_selected: Style::new().fg(selected_fg),
            row_hover: Style::new().fg(hovered_fg),
            ..Default::default()
        };

        let table = Table::new([Row::new(["X"])], [Constraint::Fixed(3)])
            .highlight_style(Style::new().fg(highlight_fg))
            .theme(theme);

        let area = Rect::new(0, 0, 3, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(3, 1, &mut pool);
        let mut state = TableState {
            selected: Some(0),
            hovered: Some(0),
            ..Default::default()
        };

        StatefulWidget::render(&table, area, &mut frame, &mut state);
        // Highlight style wins (applied last in merge chain)
        assert_eq!(cell_fg(&frame.buffer, 0, 0), Some(highlight_fg));
    }

    #[test]
    fn alternating_row_styles() {
        // Even/odd rows should get different theme styles
        let even_fg = PackedRgba::rgb(10, 10, 10);
        let odd_fg = PackedRgba::rgb(20, 20, 20);
        let theme = TableTheme {
            row: Style::new().fg(even_fg),
            row_alt: Style::new().fg(odd_fg),
            ..Default::default()
        };

        let table = Table::new(
            [Row::new(["E"]), Row::new(["O"]), Row::new(["E2"])],
            [Constraint::Fixed(3)],
        )
        .theme(theme);

        let area = Rect::new(0, 0, 3, 3);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(3, 3, &mut pool);
        Widget::render(&table, area, &mut frame);

        // Row 0 is even, row 1 is odd, row 2 is even
        assert_eq!(cell_fg(&frame.buffer, 0, 0), Some(even_fg));
        assert_eq!(cell_fg(&frame.buffer, 0, 1), Some(odd_fg));
        assert_eq!(cell_fg(&frame.buffer, 0, 2), Some(even_fg));
    }

    #[test]
    fn scroll_up_from_zero_stays_zero() {
        let mut state = TableState::default();
        state.scroll_up(10);
        assert_eq!(state.offset, 0);
    }

    #[test]
    fn scroll_down_with_zero_rows() {
        let mut state = TableState::default();
        state.scroll_down(5, 0);
        assert_eq!(state.offset, 0);
    }

    #[test]
    fn scroll_down_with_single_row() {
        let mut state = TableState::default();
        state.scroll_down(5, 1);
        assert_eq!(state.offset, 0);
    }

    #[test]
    fn mouse_click_on_row_exceeding_row_count() {
        // Hit data row index >= row_count should be ignored
        let mut state = TableState::default();
        let event = MouseEvent::new(MouseEventKind::Down(MouseButton::Left), 0, 0);
        let hit = Some((HitId::new(1), HitRegion::Content, 100u64));
        let result = state.handle_mouse(&event, hit, HitId::new(1), 5);
        assert_eq!(result, MouseResult::Ignored);
        assert_eq!(state.selected, None);
    }

    #[test]
    fn mouse_right_click_ignored() {
        let mut state = TableState::default();
        let event = MouseEvent::new(MouseEventKind::Down(MouseButton::Right), 0, 0);
        let hit = Some((HitId::new(1), HitRegion::Content, 2u64));
        let result = state.handle_mouse(&event, hit, HitId::new(1), 5);
        assert_eq!(result, MouseResult::Ignored);
    }

    #[test]
    fn mouse_hover_on_row_exceeding_row_count() {
        let mut state = TableState::default();
        let event = MouseEvent::new(MouseEventKind::Moved, 0, 0);
        let hit = Some((HitId::new(1), HitRegion::Content, 100u64));
        let result = state.handle_mouse(&event, hit, HitId::new(1), 5);
        // Moves off widget, hover cleared (was None, stays None)
        assert_eq!(result, MouseResult::Ignored);
        assert_eq!(state.hovered, None);
    }

    #[test]
    fn select_deselect_preserves_offset_then_reselect() {
        let mut state = TableState {
            offset: 15,
            ..Default::default()
        };
        state.select(Some(20));
        assert_eq!(state.selected, Some(20));
        assert_eq!(state.offset, 15); // offset not reset on select

        state.select(None);
        assert_eq!(state.offset, 15); // preserve viewport on deselect

        state.select(Some(3));
        assert_eq!(state.selected, Some(3));
        assert_eq!(state.offset, 15); // still preserved after reselect
    }

    #[test]
    fn offset_clamped_when_rows_empty() {
        let table = Table::new(Vec::<Row>::new(), [Constraint::Fixed(5)]);
        let area = Rect::new(0, 0, 5, 3);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 3, &mut pool);
        let mut state = TableState {
            offset: 999,
            ..Default::default()
        };
        StatefulWidget::render(&table, area, &mut frame, &mut state);
        assert_eq!(state.offset, 0);
    }

    #[test]
    fn selection_clamps_when_rows_empty() {
        let table = Table::new(Vec::<Row>::new(), [Constraint::Fixed(5)]);
        let area = Rect::new(0, 0, 5, 3);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 3, &mut pool);
        let mut state = TableState {
            selected: Some(5),
            ..Default::default()
        };
        StatefulWidget::render(&table, area, &mut frame, &mut state);
        assert_eq!(state.selected, None);
    }

    #[test]
    fn header_with_bottom_margin_offsets_rows() {
        let header = Row::new(["H"]).bottom_margin(2);
        let table = Table::new([Row::new(["D"])], [Constraint::Fixed(3)]).header(header);

        let area = Rect::new(0, 0, 3, 5);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(3, 5, &mut pool);
        Widget::render(&table, area, &mut frame);

        // Header at y=0, margin of 2, data at y=3
        assert_eq!(cell_char(&frame.buffer, 0, 0), Some('H'));
        assert_eq!(cell_char(&frame.buffer, 0, 3), Some('D'));
    }

    #[test]
    fn block_plus_header_fill_entire_area() {
        // Block chrome is 4 rows (borders + padding), header takes 1 row — 5 rows total.
        // With area height=5, no data rows should render.
        let header = Row::new(["H"]);
        let table = Table::new([Row::new(["X"])], [Constraint::Fixed(3)])
            .block(Block::bordered())
            .header(header);

        let area = Rect::new(0, 0, 5, 5);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 5, &mut pool);
        Widget::render(&table, area, &mut frame);

        // Header should render inside the border + padding
        assert_eq!(cell_char(&frame.buffer, 2, 2), Some('H'));
        // Data row "X" should NOT appear (no room)
        let data_rendered =
            (0..5).any(|x| (0..5).any(|y| cell_char(&frame.buffer, x, y) == Some('X')));
        assert!(!data_rendered);
    }

    #[test]
    fn min_constraint_measure() {
        let table = Table::new([Row::new(["AB"])], [Constraint::Min(10)]);
        let c = table.measure(Size::MAX);
        // Preferred width based on content, not the constraint minimum
        assert_eq!(c.preferred.width, 2);
        assert_eq!(c.preferred.height, 1);
    }

    #[test]
    fn percentage_constraint_render() {
        // Percentage constraints should not panic and produce reasonable layout
        let table = Table::new(
            [Row::new(["A", "B"])],
            [Constraint::Percentage(50.0), Constraint::Percentage(50.0)],
        );
        let area = Rect::new(0, 0, 20, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 1, &mut pool);
        Widget::render(&table, area, &mut frame);

        assert_eq!(cell_char(&frame.buffer, 0, 0), Some('A'));
    }

    #[test]
    fn fit_content_constraint_measure() {
        let table = Table::new(
            [Row::new(["Hello", "World"])],
            [Constraint::FitContent, Constraint::FitContent],
        )
        .column_spacing(1);

        let c = table.measure(Size::MAX);
        // "Hello" = 5, "World" = 5, spacing = 1 → 11
        assert_eq!(c.preferred.width, 11);
    }

    #[test]
    fn measure_with_block_adds_overhead() {
        let table_no_block = Table::new([Row::new(["X"])], [Constraint::Fixed(3)]);
        let table_with_block =
            Table::new([Row::new(["X"])], [Constraint::Fixed(3)]).block(Block::bordered());

        let c_no = table_no_block.measure(Size::MAX);
        let c_with = table_with_block.measure(Size::MAX);

        // Block chrome (borders + padding) adds 4 to width and 4 to height.
        assert_eq!(c_with.preferred.width, c_no.preferred.width + 4);
        assert_eq!(c_with.preferred.height, c_no.preferred.height + 4);
    }

    #[test]
    fn variable_height_rows_selection_scrolls_down() {
        // Rows: height 1, 1, 5, 1, 1. Viewport=4 rows.
        // Select row 4 (past the tall row) should adjust offset.
        let rows = vec![
            Row::new(["A"]),
            Row::new(["B"]),
            Row::new(["C"]).height(5),
            Row::new(["D"]),
            Row::new(["E"]),
        ];
        let table = Table::new(rows, [Constraint::Fixed(5)]);
        let area = Rect::new(0, 0, 5, 4);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 4, &mut pool);
        let mut state = TableState {
            selected: Some(4),
            ..Default::default()
        };
        StatefulWidget::render(&table, area, &mut frame, &mut state);

        // Selection should be visible; offset adjusted
        assert!(state.offset > 0);
        assert_eq!(state.selected, Some(4));
    }

    #[test]
    fn many_rows_with_margins_viewport_clamping() {
        // 20 rows each with bottom_margin=1, viewport=5 lines.
        // Each row occupies 2 lines (1 content + 1 margin). Max 2 rows visible.
        let rows: Vec<Row> = (0..20)
            .map(|i| Row::new([format!("R{i}")]).bottom_margin(1))
            .collect();
        let table = Table::new(rows, [Constraint::Fixed(5)]);
        let area = Rect::new(0, 0, 5, 5);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 5, &mut pool);
        let mut state = TableState {
            offset: 19,
            ..Default::default()
        };
        StatefulWidget::render(&table, area, &mut frame, &mut state);

        // Offset should be clamped back to fill viewport
        assert!(state.offset < 19);
    }

    #[test]
    fn render_area_width_one() {
        // Extremely narrow area — should not panic
        let table = Table::new([Row::new(["Hello"])], [Constraint::Fixed(5)]);
        let area = Rect::new(0, 0, 1, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(1, 1, &mut pool);
        Widget::render(&table, area, &mut frame);

        assert_eq!(cell_char(&frame.buffer, 0, 0), Some('H'));
    }

    #[test]
    fn render_area_height_one() {
        // Minimal height — should show first row
        let table = Table::new([Row::new(["A"]), Row::new(["B"])], [Constraint::Fixed(3)]);
        let area = Rect::new(0, 0, 3, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(3, 1, &mut pool);
        Widget::render(&table, area, &mut frame);

        assert_eq!(cell_char(&frame.buffer, 0, 0), Some('A'));
    }

    #[test]
    fn hit_regions_with_offset() {
        // When scrolled, hit data should still encode logical row index
        let table = Table::new(
            (0..10).map(|i| Row::new([format!("R{i}")])),
            [Constraint::Fixed(5)],
        )
        .hit_id(HitId::new(42));

        let area = Rect::new(0, 0, 5, 3);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::with_hit_grid(5, 3, &mut pool);
        let mut state = TableState {
            offset: 5,
            ..Default::default()
        };
        StatefulWidget::render(&table, area, &mut frame, &mut state);

        // Row at y=0 should be logical row 5
        let hit0 = frame.hit_test(2, 0);
        assert_eq!(hit0, Some((HitId::new(42), HitRegion::Content, 5)));

        let hit1 = frame.hit_test(2, 1);
        assert_eq!(hit1, Some((HitId::new(42), HitRegion::Content, 6)));
    }

    #[test]
    fn table_state_sort_defaults() {
        let state = TableState::default();
        assert_eq!(state.sort_column(), None);
        assert!(!state.sort_ascending());
        assert!(state.filter().is_empty());
    }

    #[test]
    fn table_state_set_sort_toggle() {
        let mut state = TableState::default();
        state.set_sort(Some(0), true);
        assert_eq!(state.sort_column(), Some(0));
        assert!(state.sort_ascending());

        // Toggle direction
        state.set_sort(Some(0), false);
        assert!(!state.sort_ascending());

        // Change column
        state.set_sort(Some(3), true);
        assert_eq!(state.sort_column(), Some(3));

        // Clear sort
        state.set_sort(None, false);
        assert_eq!(state.sort_column(), None);
    }

    #[test]
    fn table_persist_round_trip_preserves_hovered_none() {
        let mut state = TableState::default().with_persistence_id("t");
        state.select(Some(3));
        state.hovered = Some(7);
        state.offset = 2;

        let saved = state.save_state();
        state.restore_state(saved);

        // hovered is deliberately NOT persisted (transient state)
        assert_eq!(state.hovered, None);
        assert_eq!(state.selected, Some(3));
        assert_eq!(state.offset, 2);
    }

    #[test]
    fn undo_snapshot_clears_hovered() {
        let mut state = TableState::default();
        state.select(Some(2));
        state.hovered = Some(5);

        let snap = state.create_snapshot();

        // Modify
        state.select(Some(9));
        state.hovered = Some(8);

        // Restore
        assert!(state.restore_snapshot(&*snap));
        assert_eq!(state.selected, Some(2));
        // hovered is cleared on restore (not preserved in snapshot)
        assert_eq!(state.hovered, None);
    }

    #[test]
    fn wide_chars_in_render() {
        // CJK characters are 2 cells wide — should clip correctly.
        // Wide chars may use the grapheme pool, so we check the cell is populated.
        let table = Table::new([Row::new(["界界界"])], [Constraint::Fixed(4)]);
        let area = Rect::new(0, 0, 4, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(4, 1, &mut pool);
        Widget::render(&table, area, &mut frame);

        // "界界界" needs 6 cells but only 4 available — first two wide chars fit.
        // The cell at (0,0) should have content (not empty).
        let cell = frame.buffer.get(0, 0).unwrap();
        assert!(
            !cell.content.is_empty(),
            "first cell should contain CJK content, not be empty"
        );
        // Cell at (1,0) should be a continuation marker for the wide char
        let cell1 = frame.buffer.get(1, 0).unwrap();
        assert!(
            cell1.content.is_continuation(),
            "second cell should be continuation of wide char"
        );
    }

    #[test]
    fn empty_row_cells() {
        // Row with empty strings — should render without panic
        let table = Table::new(
            [Row::new(["", "", ""])],
            [
                Constraint::Fixed(3),
                Constraint::Fixed(3),
                Constraint::Fixed(3),
            ],
        );
        let area = Rect::new(0, 0, 11, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(11, 1, &mut pool);
        Widget::render(&table, area, &mut frame);
        // Should not panic; cells empty
    }

    #[test]
    fn measure_with_many_rows_saturates() {
        // Height computation should use saturating arithmetic
        let rows: Vec<Row> = (0..10000).map(|_| Row::new(["X"]).height(100)).collect();
        let table = Table::new(rows, [Constraint::Fixed(3)]);
        let c = table.measure(Size::MAX);

        // Should not overflow — saturates at u16::MAX
        assert!(c.preferred.height > 0);
    }

    #[test]
    fn variable_height_rows_respect_viewport_visible_range() {
        let rows = vec![
            Row::new(["R0"]),
            Row::new(["R1"]).height(2),
            Row::new(["R2"]),
            Row::new(["R3"]),
        ];
        let table = Table::new(rows, [Constraint::Fixed(4)]);
        let area = Rect::new(0, 0, 4, 3);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(4, 3, &mut pool);
        let mut state = TableState {
            offset: 1,
            ..Default::default()
        };

        StatefulWidget::render(&table, area, &mut frame, &mut state);

        assert_eq!(state.offset, 1);
        assert_eq!(row_text(&frame.buffer, 0), "R1");
        assert_eq!(row_text(&frame.buffer, 1), "");
        assert_eq!(row_text(&frame.buffer, 2), "R2");
    }

    #[test]
    fn render_100k_rows_stays_within_8ms_frame_budget() {
        use std::time::{Duration, Instant};

        let rows: Vec<Row> = (0..100_000).map(|_| Row::new(["row"])).collect();
        let table = Table::new(rows, [Constraint::Fixed(12)]);
        let area = Rect::new(0, 0, 12, 24);
        let mut state = TableState {
            offset: 50_000,
            ..Default::default()
        };
        let mut pool = GraphemePool::new();

        // Warm up branch prediction and caches.
        let mut warmup = Frame::new(12, 24, &mut pool);
        StatefulWidget::render(&table, area, &mut warmup, &mut state);

        let iterations = 20u32;
        let start = Instant::now();
        for _ in 0..iterations {
            let mut frame = Frame::new(12, 24, &mut pool);
            StatefulWidget::render(&table, area, &mut frame, &mut state);
        }
        let per_frame = start.elapsed() / iterations;

        assert!(
            per_frame <= Duration::from_millis(8),
            "100k-row table render exceeded 8ms budget: {per_frame:?}"
        );
    }

    #[cfg(feature = "tracing")]
    #[test]
    fn tracing_table_render_span_reports_row_counts() {
        let trace_state = Arc::new(Mutex::new(TableTraceState::default()));
        let _trace_test_guard = crate::tracing_test_support::acquire();
        let subscriber = tracing_subscriber::registry().with(TableTraceCapture {
            state: Arc::clone(&trace_state),
        });
        let _guard = tracing::subscriber::set_default(subscriber);
        tracing::callsite::rebuild_interest_cache();

        let rows: Vec<Row> = (0..20).map(|i| Row::new([format!("R{i}")])).collect();
        let table = Table::new(rows, [Constraint::Fixed(6)]);
        let area = Rect::new(0, 0, 6, 4);
        let mut state = TableState {
            offset: 3,
            ..Default::default()
        };
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(6, 4, &mut pool);
        // Parallel workspace tests can perturb callsite interest after the
        // subscriber is installed, so rebuild immediately before the traced render.
        tracing::callsite::rebuild_interest_cache();
        StatefulWidget::render(&table, area, &mut frame, &mut state);

        tracing::callsite::rebuild_interest_cache();
        let snapshot = trace_state.lock().expect("table trace state lock");
        assert!(
            snapshot.span_count >= 1,
            "expected at least one table.render span, got {}",
            snapshot.span_count
        );
        assert!(
            snapshot.has_total_rows_field,
            "table.render span missing total_rows field"
        );
        assert!(
            snapshot.has_rendered_rows_field,
            "table.render span missing rendered_rows field"
        );
        assert!(
            snapshot.total_rows.contains(&20),
            "expected total_rows=20 in span fields, got {:?}",
            snapshot.total_rows
        );
        assert!(
            snapshot.rendered_rows.iter().any(|&n| n > 0 && n <= 4),
            "expected rendered_rows between 1 and 4, got {:?}",
            snapshot.rendered_rows
        );
    }

    #[test]
    fn stripe_period_zero_disables_alt_rows() {
        let row_fg = PackedRgba::WHITE;
        let row_alt_fg = PackedRgba::rgb(255, 255, 0);
        let theme = TableTheme::default()
            .with_stripe_period(0)
            .with_row(Style::new().fg(row_fg))
            .with_row_alt(Style::new().fg(row_alt_fg));

        let rows = (0..6).map(|i| Row::new([format!("r{i}")]));
        let table = Table::new(rows, [Constraint::Fixed(10)]).theme(theme);
        let area = Rect::new(0, 0, 10, 6);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 6, &mut pool);
        Widget::render(&table, area, &mut frame);

        for y in 0..6 {
            assert_eq!(
                cell_fg(&frame.buffer, 0, y),
                Some(row_fg),
                "row {y} cell fg should be row_fg when stripe_period is 0"
            );
        }
    }

    #[test]
    fn stripe_period_two_matches_previous_behaviour() {
        let row_fg = PackedRgba::WHITE;
        let row_alt_fg = PackedRgba::rgb(255, 255, 0);
        let theme = TableTheme::default()
            .with_stripe_period(2)
            .with_row(Style::new().fg(row_fg))
            .with_row_alt(Style::new().fg(row_alt_fg));

        let rows = (0..6).map(|i| Row::new([format!("r{i}")]));
        let table = Table::new(rows, [Constraint::Fixed(10)]).theme(theme);
        let area = Rect::new(0, 0, 10, 6);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 6, &mut pool);
        Widget::render(&table, area, &mut frame);

        for y in 0..6 {
            let expected_fg = if y % 2 == 1 { row_alt_fg } else { row_fg };
            assert_eq!(
                cell_fg(&frame.buffer, 0, y),
                Some(expected_fg),
                "row {y} cell fg unexpected for stripe_period 2"
            );
        }
    }

    #[test]
    fn stripe_period_three_pattern() {
        let row_fg = PackedRgba::WHITE;
        let row_alt_fg = PackedRgba::rgb(255, 255, 0);
        let theme = TableTheme::default()
            .with_stripe_period(3)
            .with_row(Style::new().fg(row_fg))
            .with_row_alt(Style::new().fg(row_alt_fg));

        let rows = (0..6).map(|i| Row::new([format!("r{i}")]));
        let table = Table::new(rows, [Constraint::Fixed(10)]).theme(theme);
        let area = Rect::new(0, 0, 10, 6);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 6, &mut pool);
        Widget::render(&table, area, &mut frame);

        // With period 3, row_index % 3 == 2 gets row_alt (rows 2 and 5)
        for y in 0..6 {
            let expected_fg = if y % 3 == 2 { row_alt_fg } else { row_fg };
            assert_eq!(
                cell_fg(&frame.buffer, 0, y),
                Some(expected_fg),
                "row {y} cell fg unexpected for stripe_period 3"
            );
        }
    }

    #[test]
    fn header_style_applied_to_header_row() {
        let cyan = PackedRgba::rgb(0, 205, 205);
        let theme = TableTheme::default()
            .with_header_style(Style::new().bold().fg(cyan))
            .with_row(Style::new().fg(PackedRgba::WHITE));

        let table = Table::new([Row::new(["B0"])], [Constraint::Fixed(10)])
            .header(Row::new(["H0"]))
            .theme(theme);

        let area = Rect::new(0, 0, 10, 2);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 2, &mut pool);
        Widget::render(&table, area, &mut frame);

        // Header at y=0
        let header_cell = frame.buffer.get(0, 0).copied().unwrap();
        assert_eq!(header_cell.fg, cyan);
        assert!(
            header_cell
                .attrs
                .has_flag(ftui_render::cell::StyleFlags::BOLD)
        );

        // Body at y=1
        let body_cell = frame.buffer.get(0, 1).copied().unwrap();
        assert_eq!(body_cell.fg, PackedRgba::WHITE);
        assert!(
            !body_cell
                .attrs
                .has_flag(ftui_render::cell::StyleFlags::BOLD)
        );
    }

    #[test]
    fn selection_style_over_stripe() {
        let stripe_bg = PackedRgba::rgb(30, 30, 30);
        let selected_bg = PackedRgba::rgb(100, 100, 0);

        let theme = TableTheme::default()
            .with_stripe_period(2)
            .with_row_alt(Style::new().bg(stripe_bg))
            .with_selection_style(Style::new().bg(selected_bg));

        let rows = (0..4).map(|i| Row::new([format!("r{i}")]));
        let table = Table::new(rows, [Constraint::Fixed(10)]).theme(theme);

        let area = Rect::new(0, 0, 10, 4);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 4, &mut pool);
        let mut state = TableState::default();
        state.select(Some(1)); // r1 would normally get row_alt (stripe_bg)

        StatefulWidget::render(&table, area, &mut frame, &mut state);

        let r1_cell = frame.buffer.get(0, 1).copied().unwrap();
        assert_eq!(
            r1_cell.bg, selected_bg,
            "selected row bg should override stripe bg"
        );
    }

    #[test]
    fn truncate_clip() {
        let table = Table::new([Row::new(["abcdef"])], [Constraint::Fixed(4)])
            .with_column_truncation(0, Truncate::Clip);

        let area = Rect::new(0, 0, 4, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(4, 1, &mut pool);
        Widget::render(&table, area, &mut frame);

        assert_eq!(raw_row_text(&frame.buffer, 0), "abcd");
    }

    #[test]
    fn truncate_ellipsis_cjk_width() {
        // In a 6-wide column, "日本語テキスト" (each glyph width 2) with Ellipsis:
        // Budget = 6 - 1 = 5. Fits "日本" (width 4) + "…" (width 1) = 5 cells.
        // The remaining cell 5 is blank (' '), avoiding half-glyph splitting of "語".
        let table = Table::new([Row::new(["日本語テキスト"])], [Constraint::Fixed(6)])
            .with_column_truncation(0, Truncate::Ellipsis);

        let area = Rect::new(0, 0, 6, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(6, 1, &mut pool);
        Widget::render(&table, area, &mut frame);

        let c4 = frame.buffer.get(4, 0).and_then(|c| c.content.as_char());
        assert_eq!(c4, Some('…'), "cell 4 should be ellipsis glyph");
        let c5 = frame.buffer.get(5, 0).and_then(|c| c.content.as_char());
        assert_eq!(
            c5,
            Some(' '),
            "cell 5 should be trailing blank cell, not a split half glyph"
        );
    }

    #[test]
    fn truncate_ellipsis_ascii_fallback() {
        // Theme preset TerminalClassic uses ASCII fallback "..." (width 3).
        // In a 5-wide column, "abcdef" with Ellipsis:
        // Budget = 5 - 3 = 2. Fits "ab" + "..." = "ab...".
        let theme = TableTheme::preset(TablePresetId::TerminalClassic);
        let table = Table::new([Row::new(["abcdef"])], [Constraint::Fixed(5)])
            .theme(theme)
            .with_column_truncation(0, Truncate::Ellipsis);

        let area = Rect::new(0, 0, 5, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 1, &mut pool);
        Widget::render(&table, area, &mut frame);

        assert_eq!(raw_row_text(&frame.buffer, 0), "ab...");
    }

    #[test]
    fn truncate_wrap_increases_row_height() {
        let theme = TableTheme::default().with_row_height(2);
        let table = Table::new([Row::new(["abcdefgh"])], [Constraint::Fixed(4)])
            .theme(theme.clone())
            .with_column_truncation(0, Truncate::Wrap);

        let area = Rect::new(0, 0, 4, 3);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(4, 3, &mut pool);
        Widget::render(&table, area, &mut frame);

        assert_eq!(raw_row_text(&frame.buffer, 0), "abcd");
        assert_eq!(raw_row_text(&frame.buffer, 1), "efgh");

        // Now test that longer text (12 chars) is capped at row_height = 2 lines
        let table_capped = Table::new([Row::new(["abcdefghijkl"])], [Constraint::Fixed(4)])
            .theme(theme)
            .with_column_truncation(0, Truncate::Wrap);

        let mut frame2 = Frame::new(4, 3, &mut pool);
        Widget::render(&table_capped, area, &mut frame2);
        assert_eq!(raw_row_text(&frame2.buffer, 0), "abcd");
        assert_eq!(raw_row_text(&frame2.buffer, 1), "efgh");
        assert_eq!(raw_row_text(&frame2.buffer, 2), "    "); // Not rendered beyond row_height
    }

    #[test]
    fn align_right_unicode_width() {
        // "12😀": "12" is 2 cells, "😀" is 2 cells. Total display width is 4.
        // Width 8, right-aligned: left offset is 8 - 4 = 4.
        // Cells 0..4 are blank, cell 4 is '1', cell 5 is '2', cell 6 is '😀', cell 7 is continuation/empty.
        let table = Table::new([Row::new(["12😀"])], [Constraint::Fixed(8)])
            .with_column_alignment(0, Alignment::Right);

        let area = Rect::new(0, 0, 8, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(8, 1, &mut pool);
        Widget::render(&table, area, &mut frame);

        for x in 0..4 {
            assert_eq!(
                cell_char(&frame.buffer, x, 0),
                Some(' '),
                "cell {x} should be blank"
            );
        }
        assert_eq!(cell_char(&frame.buffer, 4, 0), Some('1'));
        assert_eq!(cell_char(&frame.buffer, 5, 0), Some('2'));
        // Cell 6 holds the emoji grapheme
        assert!(
            frame
                .buffer
                .get(6, 0)
                .is_some_and(|c| c.content.is_grapheme())
        );
        // Cell 7 is the trailing cell of the 2-cell emoji
        assert!(
            frame
                .buffer
                .get(7, 0)
                .is_some_and(|c| c.content.is_continuation())
        );
    }

    #[test]
    fn align_center_odd_padding() {
        // Width 7, text "ab" (width 2). Center offset = (7 - 2) / 2 = 2.
        let table = Table::new([Row::new(["ab"])], [Constraint::Fixed(7)])
            .with_column_alignment(0, Alignment::Center);

        let area = Rect::new(0, 0, 7, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(7, 1, &mut pool);
        Widget::render(&table, area, &mut frame);

        assert_eq!(cell_char(&frame.buffer, 0, 0), Some(' '));
        assert_eq!(cell_char(&frame.buffer, 1, 0), Some(' '));
        assert_eq!(cell_char(&frame.buffer, 2, 0), Some('a'));
        assert_eq!(cell_char(&frame.buffer, 3, 0), Some('b'));
        assert_eq!(cell_char(&frame.buffer, 4, 0), Some(' '));
        assert_eq!(cell_char(&frame.buffer, 5, 0), Some(' '));
        assert_eq!(cell_char(&frame.buffer, 6, 0), Some(' '));
    }

    #[test]
    fn column_spec_out_of_range_is_ignored() {
        let table = Table::new(
            [Row::new(["c0", "c1"])],
            [Constraint::Fixed(5), Constraint::Fixed(5)],
        )
        .with_column_alignment(9, Alignment::Right);

        let area = Rect::new(0, 0, 11, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(11, 1, &mut pool);
        // Should not panic and should render normally
        Widget::render(&table, area, &mut frame);

        assert_eq!(cell_char(&frame.buffer, 0, 0), Some('c'));
        assert_eq!(cell_char(&frame.buffer, 1, 0), Some('0'));
    }

    use proptest::prelude::*;

    fn prop_unicode_strategy() -> impl Strategy<Value = String> {
        let ascii = "[a-zA-Z0-9 _-]{1,15}";
        let cjk = "[\\u{4e00}-\\u{4e20}]{1,6}";
        let emoji = prop_oneof![
            Just("😀".to_string()),
            Just("🎉".to_string()),
            Just("🚀".to_string()),
            Just("🦀".to_string()),
            Just("✨".to_string()),
        ];
        let part = prop_oneof![
            3 => ascii.prop_map(String::from),
            2 => cjk.prop_map(String::from),
            1 => emoji,
        ];
        proptest::collection::vec(part, 1..=4).prop_map(|parts| parts.concat())
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]
        #[test]
        fn prop_truncation_never_exceeds_width(
            s in prop_unicode_strategy(),
            w in 1u16..=20u16,
            mode_idx in 0u8..3u8,
        ) {
            let mode = match mode_idx {
                0 => Truncate::Clip,
                1 => Truncate::Ellipsis,
                _ => Truncate::Wrap,
            };

            let table = Table::new([Row::new([s])], [Constraint::Fixed(w)])
                .with_column_truncation(0, mode);

            let area = Rect::new(0, 0, w + 4, 3);
            let mut pool = GraphemePool::new();
            let mut frame = Frame::new(w + 4, 3, &mut pool);
            Widget::render(&table, area, &mut frame);

            for y in 0..3 {
                for x in w..frame.buffer.width() {
                    let ch = frame.buffer.get(x, y).and_then(|c| c.content.as_char());
                    prop_assert!(ch.is_none() || ch == Some(' '));
                }
            }
        }
    }

    #[test]
    fn table_with_stylesheet_maps_roles() {
        let sheet = StyleSheet::new();
        let yellow = PackedRgba::rgb(255, 255, 0);
        let grey = PackedRgba::rgb(128, 128, 128);

        sheet.define("table.header", Style::new().bold());
        sheet.define("table.row_alt", Style::new().fg(yellow));
        sheet.define("table.divider", Style::new().fg(grey));

        let rows = [Row::new(["A"]), Row::new(["B"]), Row::new(["C"])];
        let widths = [Constraint::Fixed(10)];
        let table = Table::new(rows, widths)
            .header(Row::new(["H"]))
            .with_stylesheet(&sheet);

        let area = Rect::new(0, 0, 10, 5);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 5, &mut pool);
        Widget::render(&table, area, &mut frame);

        // Header at y=0 is bold
        let header_cell = frame.buffer.get(0, 0).unwrap();
        assert!(
            header_cell
                .attrs
                .has_flag(ftui_render::cell::StyleFlags::BOLD)
        );

        // Row 1 (first body row, y=1) has default row style
        // Row 2 (second body row, y=2) has yellow fg
        let row1_cell = frame.buffer.get(0, 2).unwrap();
        assert_eq!(row1_cell.fg, yellow);

        // Undefined role (e.g. row_selected) equals default theme value
        assert_eq!(
            table.table_theme().row_selected,
            TableTheme::default().row_selected
        );
    }

    #[test]
    fn table_stylesheet_prefix_isolates() {
        let sheet = StyleSheet::new();
        let cyan = PackedRgba::rgb(0, 255, 255);
        let magenta = PackedRgba::rgb(255, 0, 255);

        sheet.define("tools.header", Style::new().fg(cyan));
        sheet.define("logs.header", Style::new().fg(magenta));

        let rows1 = [Row::new(["A"])];
        let rows2 = [Row::new(["B"])];
        let widths = [Constraint::Fixed(10)];

        let t1 = Table::new(rows1, widths)
            .header(Row::new(["H1"]))
            .with_stylesheet_prefix(&sheet, "tools");

        let t2 = Table::new(rows2, widths)
            .header(Row::new(["H2"]))
            .with_stylesheet_prefix(&sheet, "logs");

        assert_eq!(t1.table_theme().header.fg, Some(cyan));
        assert_eq!(t2.table_theme().header.fg, Some(magenta));
    }

    #[test]
    fn table_stylesheet_missing_roles_keep_theme() {
        let sheet = StyleSheet::new();
        sheet.define("table.header", Style::new().bold());

        let rows = [Row::new(["A"])];
        let widths = [Constraint::Fixed(10)];
        let table = Table::new(rows, widths).with_stylesheet(&sheet);

        let default_theme = TableTheme::default();
        assert_eq!(table.table_theme().border, default_theme.border);
        assert_eq!(table.table_theme().row, default_theme.row);
        assert_eq!(table.table_theme().row_alt, default_theme.row_alt);
        assert_eq!(table.table_theme().row_selected, default_theme.row_selected);
        assert_eq!(table.table_theme().row_hover, default_theme.row_hover);
        assert_eq!(table.table_theme().divider, default_theme.divider);
    }

    #[test]
    fn theme_column_gap_controls_column_spacing_unless_overridden() {
        let rows = [Row::new(["AA", "BB"])];
        let widths = [Constraint::Fixed(2), Constraint::Fixed(2)];
        let theme = TableTheme::modern().with_column_gap(3);

        let table_from_theme = Table::new(rows.clone(), widths).theme(theme.clone());
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 1, &mut pool);
        Widget::render(&table_from_theme, Rect::new(0, 0, 10, 1), &mut frame);
        assert_eq!(raw_row_text(&frame.buffer, 0), "AA│  BB   ");
        assert_eq!(
            table_from_theme.measure(Size::new(10, 1)).preferred.width,
            7
        );

        let table_overridden = Table::new(rows, widths).theme(theme).column_spacing(1);
        let mut frame2 = Frame::new(10, 1, &mut pool);
        Widget::render(&table_overridden, Rect::new(0, 0, 10, 1), &mut frame2);
        assert_eq!(raw_row_text(&frame2.buffer, 0), "AA│BB     ");
        assert_eq!(
            table_overridden.measure(Size::new(10, 1)).preferred.width,
            5
        );
    }

    #[test]
    fn theme_padding_insets_cells_and_expands_intrinsic_widths() {
        let rows = [Row::new(["ID", "Name"])];
        let widths = [Constraint::FitContent, Constraint::FitContent];
        let theme = TableTheme::modern().with_padding(2).with_column_gap(1);

        let table = Table::new(rows, widths)
            .theme(theme)
            .use_theme_padding(true);

        // Column 0: "ID" (2) + 2*2 pad = 6; gap = 1; Column 1: "Name" (4) + 2*2 pad = 8; total = 15
        assert_eq!(table.measure(Size::new(20, 1)).preferred.width, 15);

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(15, 1, &mut pool);
        Widget::render(&table, Rect::new(0, 0, 15, 1), &mut frame);
        assert_eq!(raw_row_text(&frame.buffer, 0), "  ID  │  Name  ");
    }

    #[test]
    fn table_uses_arena_when_present() {
        let rows = [
            Row::new(["worker-00", "running", "40 us"]),
            Row::new(["worker-01", "idle", "47 us"]),
        ];
        let widths = [
            Constraint::Fixed(12),
            Constraint::Fixed(10),
            Constraint::Fill,
        ];
        let table = Table::new(rows, widths).header(Row::new(["Worker", "State", "Latency"]));
        let mut pool = GraphemePool::new();
        let arena = ftui_core::arena::FrameArena::new(0);
        assert_eq!(arena.allocated_bytes(), 0);
        let mut frame = Frame::new(40, 6, &mut pool);
        frame.set_arena(&arena);
        let mut state = TableState::default();
        StatefulWidget::render(&table, Rect::new(0, 0, 40, 6), &mut frame, &mut state);
        assert!(
            arena.allocated_bytes() > 0,
            "expected Table::render to allocate scratch rects/indices from FrameArena"
        );
    }

    #[test]
    fn table_hover_stabilizer_filters_boundary_jitter_and_switches_on_decisive_move() {
        let mut state =
            TableState::default().with_hover_stabilizer(HoverStabilizerConfig::default());
        assert!(state.hover_stabilizer().is_some());
        let id = HitId::new(7);

        // First move onto row 0 sets hover immediately.
        let r0 = state.handle_mouse(
            &MouseEvent::new(MouseEventKind::Moved, 5, 1),
            Some((id, HitRegion::Content, 0)),
            id,
            5,
        );
        assert_eq!(r0, MouseResult::HoverChanged);
        assert_eq!(state.hovered, Some(0));

        // 1-cell boundary jitter onto row 1 within hysteresis is damped.
        let _ = state.handle_mouse(
            &MouseEvent::new(MouseEventKind::Moved, 5, 2),
            Some((id, HitRegion::Content, 1)),
            id,
            5,
        );
        assert_eq!(state.hovered, Some(0));

        // Decisive move far onto row 3 switches immediately.
        let r3 = state.handle_mouse(
            &MouseEvent::new(MouseEventKind::Moved, 5, 10),
            Some((id, HitRegion::Content, 3)),
            id,
            5,
        );
        assert_eq!(r3, MouseResult::HoverChanged);
        assert_eq!(state.hovered, Some(3));
    }

    #[test]
    fn table_emits_scoped_stateful_a11y_rows_with_selection() {
        let rows = [Row::new(["Alpha", "10"]), Row::new(["Beta", "20"])];
        let widths = [Constraint::Fixed(10), Constraint::Fixed(10)];
        let table = Table::new(rows, widths).block(Block::bordered().title("Metrics"));
        let mut state = TableState::default();
        state.select(Some(1));

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(30, 8, &mut pool);
        let mut builder = ftui_a11y::tree::A11yTreeBuilder::new();
        frame.set_a11y(&mut builder);
        StatefulWidget::render(&table, Rect::new(0, 0, 30, 8), &mut frame, &mut state);
        frame.finish_a11y();

        let tree = builder.build();
        let table_node = tree
            .nodes()
            .find(|n| n.role == ftui_a11y::node::A11yRole::Table)
            .expect("Table a11y node");
        assert_eq!(table_node.name.as_deref(), Some("Metrics"));
        let mut row_nodes: Vec<_> = tree
            .nodes()
            .filter(|n| n.role == ftui_a11y::node::A11yRole::TableRow)
            .collect();
        row_nodes.sort_by_key(|n| n.bounds.y);
        assert_eq!(row_nodes.len(), 2);
        assert!(row_nodes.iter().all(|n| n.parent == Some(table_node.id)));
        assert!(!row_nodes[0].state.selected);
        assert!(row_nodes[1].state.selected);
        assert_eq!(row_nodes[1].name.as_deref(), Some("Beta | 20"));
    }

    #[test]
    fn table_rtl_mirrors_columns_right_to_left_with_dividers() {
        let rows = [Row::new(["AAA", "BBB"])];
        let widths = [Constraint::Fixed(5), Constraint::Fixed(5)];
        let table = Table::new(rows, widths).column_spacing(1);
        let mut state = TableState::default();

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(11, 2, &mut pool);
        frame.text_direction = ftui_render::frame::TextDirection::Rtl;
        StatefulWidget::render(&table, Rect::new(0, 0, 11, 2), &mut frame, &mut state);

        let a_x = (0..11)
            .find(|&x| frame.buffer.get(x, 0).and_then(|c| c.content.as_char()) == Some('A'))
            .expect("column 0 rendered");
        let b_x = (0..11)
            .find(|&x| frame.buffer.get(x, 0).and_then(|c| c.content.as_char()) == Some('B'))
            .expect("column 1 rendered");
        assert!(
            a_x > b_x,
            "RTL table must place column 0 ('AAA') to the right of column 1 ('BBB'): a_x={a_x}, b_x={b_x}"
        );
    }

    #[test]
    fn measure_preserves_min_le_preferred_le_max_for_empty_cells() {
        let t = Table::new([Row::new(["", "", ""])], [Constraint::Fixed(5); 3]);
        let c = t.measure(Size::new(80, 24));
        assert!(c.min.width <= c.preferred.width);
        assert!(c.min.height <= c.preferred.height);
        if let Some(max) = c.max {
            assert!(c.preferred.width <= max.width);
            assert!(c.preferred.height <= max.height);
        }
    }
}
