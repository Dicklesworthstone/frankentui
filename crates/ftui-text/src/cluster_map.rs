#![forbid(unsafe_code)]

//! Bidirectional cluster↔cell mapping for shaped text.
//!
//! This module defines the [`ClusterMap`] — a precomputed index that maps
//! between source byte offsets, grapheme indices, and visual cell columns
//! in both directions. It enables correct cursor movement, selection,
//! copy extraction, and search highlighting over shaped text.
//!
//! # Invariants
//!
//! The cluster map guarantees:
//!
//! 1. **Round-trip preservation**: for any cluster whose visual column is
//!    in-bounds (`cell_start < total_cells`), `byte → cell → byte` snaps to
//!    the first cluster owning that visual column (`<= byte_start`, and never
//!    a mid-cluster byte). Trailing or all-zero-width clusters sit at visual
//!    EOF (`cell_start == total_cells`), where `cell_to_byte(total_cells)`
//!    returns `total_bytes`.
//! 2. **Monotonicity**: visual cell offsets are non-decreasing with byte offsets.
//! 3. **Boundary alignment**: lookups always snap to grapheme cluster
//!    boundaries — never splitting a grapheme or shaped glyph cluster.
//! 4. **Continuation cell handling**: wide characters that span 2+ cells
//!    map back to the same source byte offset.
//! 5. **Completeness**: every source byte offset and every visual cell
//!    column has a defined mapping.
//!
//! # Example
//!
//! ```
//! use ftui_text::cluster_map::ClusterMap;
//!
//! // Build a cluster map from plain text
//! let map = ClusterMap::from_text("Hello 世界!");
//!
//! // Forward: byte offset → visual cell column
//! assert_eq!(map.byte_to_cell(0), 0);  // 'H' at cell 0
//! assert_eq!(map.byte_to_cell(6), 6);  // '世' at cell 6
//! assert_eq!(map.byte_to_cell(9), 8);  // '界' at cell 8
//!
//! // Reverse: visual cell column → byte offset
//! assert_eq!(map.cell_to_byte(0), 0);  // cell 0 → 'H'
//! assert_eq!(map.cell_to_byte(6), 6);  // cell 6 → '世'
//! assert_eq!(map.cell_to_byte(7), 6);  // cell 7 → '世' (continuation)
//!
//! // Selection: cell range → byte range
//! let (start, end) = map.cell_range_to_byte_range(6, 10);
//! assert_eq!(start, 6);   // '世'
//! assert_eq!(end, 12);    // end of '界'
//! ```

use crate::shaping::ShapedRun;
use unicode_segmentation::UnicodeSegmentation;

// ---------------------------------------------------------------------------
// ClusterEntry — per-grapheme-cluster record
// ---------------------------------------------------------------------------

/// A single entry in the cluster map, representing one grapheme cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClusterEntry {
    /// Start byte offset in the source string (inclusive).
    pub byte_start: u32,
    /// End byte offset in the source string (exclusive).
    pub byte_end: u32,
    /// Grapheme index (0-based position among graphemes).
    pub grapheme_index: u32,
    /// Start visual cell column (inclusive).
    pub cell_start: u32,
    /// Display width in cells (1 for normal, 2 for wide CJK/emoji).
    pub cell_width: u8,
}

impl ClusterEntry {
    /// The byte range of this cluster.
    #[inline]
    pub fn byte_range(&self) -> std::ops::Range<usize> {
        self.byte_start as usize..self.byte_end as usize
    }

    /// The cell range of this cluster (start..start+width).
    #[inline]
    pub fn cell_range(&self) -> std::ops::Range<usize> {
        self.cell_start as usize..(self.cell_start as usize + self.cell_width as usize)
    }

    /// End cell column (exclusive).
    #[inline]
    pub fn cell_end(&self) -> u32 {
        self.cell_start + self.cell_width as u32
    }
}

// ---------------------------------------------------------------------------
// ClusterMap
// ---------------------------------------------------------------------------

/// Bidirectional mapping between source byte offsets and visual cell columns.
///
/// Built from text (optionally with shaped glyph data) and provides O(log n)
/// lookups in both directions via binary search over the sorted cluster array.
///
/// # Construction
///
/// - [`from_text`](Self::from_text) — build from plain text (uses grapheme
///   cluster widths, suitable for terminal/monospace rendering).
/// - [`from_shaped_run`](Self::from_shaped_run) — build from a shaped glyph
///   run (uses glyph cluster byte offsets and advances, suitable for
///   proportional/shaped rendering).
#[derive(Debug, Clone)]
pub struct ClusterMap {
    /// Sorted by visual `cell_start` (ascending). In LTR runs this is also
    /// sorted by `byte_start`; in RTL runs `byte_order` holds an ascending
    /// byte-offset index into `entries`.
    entries: Vec<ClusterEntry>,
    /// Empty when `entries` is already monotonically non-decreasing by `byte_start`
    /// (LTR fast path). Otherwise holds indices into `entries` sorted by
    /// `(byte_start, cell_start)` so forward byte lookups work in O(log n) for RTL runs.
    byte_order: Vec<u32>,
    /// Total visual width in cells.
    total_cells: u32,
    /// Total byte length of the source text.
    total_bytes: u32,
}

impl ClusterMap {
    /// Build a cluster map from plain text using grapheme cluster boundaries.
    ///
    /// Each grapheme cluster maps to 1 or 2 cells based on `display_width`.
    /// This is the appropriate constructor for terminal/monospace rendering.
    pub fn from_text(text: &str) -> Self {
        if text.is_empty() {
            return Self {
                entries: Vec::new(),
                byte_order: Vec::new(),
                total_cells: 0,
                total_bytes: 0,
            };
        }

        let mut entries = Vec::with_capacity(text.len());
        let mut cell_offset = 0u32;

        for (grapheme_idx, (byte_offset, grapheme)) in text.grapheme_indices(true).enumerate() {
            let width = crate::grapheme_width(grapheme) as u8;
            let byte_end = byte_offset + grapheme.len();

            entries.push(ClusterEntry {
                byte_start: byte_offset as u32,
                byte_end: byte_end as u32,
                grapheme_index: grapheme_idx as u32,
                cell_start: cell_offset,
                cell_width: width,
            });

            cell_offset += width as u32;
        }

        Self {
            entries,
            byte_order: Vec::new(),
            total_cells: cell_offset,
            total_bytes: text.len() as u32,
        }
    }

    /// Build a cluster map from a shaped glyph run.
    ///
    /// Uses glyph cluster byte offsets from the `ShapedRun` to determine
    /// cluster boundaries, with advances determining cell widths.
    ///
    /// Supports both LTR (ascending cluster byte offsets) and RTL (descending
    /// cluster byte offsets in visual order) runs without inverting byte ranges.
    pub fn from_shaped_run(text: &str, run: &ShapedRun) -> Self {
        if text.is_empty() || run.is_empty() {
            return Self {
                entries: Vec::new(),
                byte_order: Vec::new(),
                total_cells: 0,
                total_bytes: 0,
            };
        }

        // Collect sorted, unique cluster byte offsets snapped onto UTF-8 char
        // boundaries so every cluster's `byte_end` is strictly >= `byte_start`,
        // regardless of whether glyphs are ordered LTR or RTL.
        let snap_floor = |pos: usize| -> usize {
            let mut p = pos.min(text.len());
            while p > 0 && !text.is_char_boundary(p) {
                p -= 1;
            }
            p
        };
        let mut sorted_clusters: Vec<usize> = run
            .glyphs
            .iter()
            .map(|g| snap_floor(g.cluster as usize))
            .collect();
        sorted_clusters.sort_unstable();
        sorted_clusters.dedup();

        // Group glyphs by cluster (byte offset).
        // Shaped glyphs share a `cluster` value when they form a ligature
        // or complex glyph group.
        let mut entries: Vec<ClusterEntry> = Vec::new();
        let mut cell_offset = 0u32;
        let mut grapheme_idx = 0u32;
        let mut is_byte_ascending = true;

        let mut i = 0;
        while i < run.glyphs.len() {
            let raw_cluster = run.glyphs[i].cluster as usize;
            let cluster_byte = snap_floor(raw_cluster);
            let mut cluster_advance = 0i32;

            // Accumulate all glyphs sharing this cluster.
            let mut j = i;
            while j < run.glyphs.len() && run.glyphs[j].cluster as usize == raw_cluster {
                cluster_advance += run.glyphs[j].x_advance;
                j += 1;
            }

            // Find the next strictly greater cluster byte offset in logical text order.
            let next_pos = sorted_clusters.partition_point(|&b| b <= cluster_byte);
            let next_byte = sorted_clusters.get(next_pos).copied().unwrap_or(text.len());

            // Use advance as cell width (for terminal, this is already in cells).
            let width = cluster_advance.unsigned_abs().min(255) as u8;

            if let Some(prev) = entries.last()
                && (cluster_byte as u32) < prev.byte_start
            {
                is_byte_ascending = false;
            }

            entries.push(ClusterEntry {
                byte_start: cluster_byte as u32,
                byte_end: next_byte as u32,
                grapheme_index: grapheme_idx,
                cell_start: cell_offset,
                cell_width: width,
            });

            cell_offset += width as u32;
            grapheme_idx += 1;
            i = j;
        }

        let byte_order = if is_byte_ascending {
            Vec::new()
        } else {
            let mut order: Vec<u32> = (0..entries.len() as u32).collect();
            order.sort_by_key(|&idx| {
                let e = &entries[idx as usize];
                (e.byte_start, e.cell_start)
            });
            order
        };

        Self {
            entries,
            byte_order,
            total_cells: cell_offset,
            total_bytes: text.len() as u32,
        }
    }

    // -----------------------------------------------------------------------
    // Forward lookups (byte → cell)
    // -----------------------------------------------------------------------

    /// Map a byte offset to its visual cell column.
    ///
    /// If the byte offset falls mid-cluster, it snaps to the cluster's
    /// start cell. Returns `total_cells` for offsets at or past the end.
    pub fn byte_to_cell(&self, byte_offset: usize) -> usize {
        if self.entries.is_empty() || byte_offset >= self.total_bytes as usize {
            return self.total_cells as usize;
        }

        if self.byte_order.is_empty() {
            match self
                .entries
                .binary_search_by_key(&(byte_offset as u32), |e| e.byte_start)
            {
                Ok(idx) => self.entries[idx].cell_start as usize,
                Err(idx) => {
                    // byte_offset is mid-cluster — snap to containing cluster.
                    if idx > 0 {
                        self.entries[idx - 1].cell_start as usize
                    } else {
                        0
                    }
                }
            }
        } else if let Some(entry_idx) = self.byte_order_entry_index(byte_offset) {
            self.entries[entry_idx].cell_start as usize
        } else {
            0
        }
    }

    /// Map a byte offset to the containing `ClusterEntry`.
    ///
    /// Returns `None` for empty maps or offsets past the end.
    pub fn byte_to_entry(&self, byte_offset: usize) -> Option<&ClusterEntry> {
        if self.entries.is_empty() || byte_offset >= self.total_bytes as usize {
            return None;
        }

        if self.byte_order.is_empty() {
            match self
                .entries
                .binary_search_by_key(&(byte_offset as u32), |e| e.byte_start)
            {
                Ok(idx) => Some(&self.entries[idx]),
                Err(idx) => {
                    if idx > 0 && (byte_offset as u32) < self.entries[idx - 1].byte_end {
                        Some(&self.entries[idx - 1])
                    } else {
                        None
                    }
                }
            }
        } else {
            let key = byte_offset as u32;
            let entry_idx = self.byte_order_entry_index(byte_offset)?;
            let entry = &self.entries[entry_idx];
            if key < entry.byte_end {
                Some(entry)
            } else {
                None
            }
        }
    }

    /// Resolve `byte_offset` in `self.byte_order`, preferring the earliest
    /// visual cell (`cell_start`) when multiple entries share `byte_start`.
    fn byte_order_entry_index(&self, byte_offset: usize) -> Option<usize> {
        let key = byte_offset as u32;
        let pos = self
            .byte_order
            .partition_point(|&idx| self.entries[idx as usize].byte_start < key);
        if pos < self.byte_order.len()
            && self.entries[self.byte_order[pos] as usize].byte_start == key
        {
            Some(self.byte_order[pos] as usize)
        } else if pos > 0 {
            let prev_start = self.entries[self.byte_order[pos - 1] as usize].byte_start;
            let first_pos = self
                .byte_order
                .partition_point(|&idx| self.entries[idx as usize].byte_start < prev_start);
            Some(self.byte_order[first_pos] as usize)
        } else {
            None
        }
    }

    /// Map a byte range to a visual cell range.
    ///
    /// Returns `(cell_start, cell_end)` covering all clusters that overlap
    /// the given byte range.
    pub fn byte_range_to_cell_range(&self, byte_start: usize, byte_end: usize) -> (usize, usize) {
        if self.entries.is_empty() || byte_start >= byte_end {
            return (0, 0);
        }

        if !self.byte_order.is_empty() {
            let b_start = byte_start.min(u32::MAX as usize) as u32;
            let b_end = byte_end.min(u32::MAX as usize) as u32;
            let first = self
                .byte_order
                .partition_point(|&idx| self.entries[idx as usize].byte_end <= b_start);
            let mut min_cell = u32::MAX;
            let mut max_cell = 0u32;
            for &idx in &self.byte_order[first..] {
                let e = &self.entries[idx as usize];
                if e.byte_start >= b_end {
                    break;
                }
                if e.byte_end > b_start {
                    min_cell = min_cell.min(e.cell_start);
                    max_cell = max_cell.max(e.cell_end());
                }
            }
            if min_cell == u32::MAX {
                return (0, 0);
            }
            return (min_cell as usize, max_cell as usize);
        }

        let start_cell = self.byte_to_cell(byte_start);

        // Find the cell_end for the cluster containing byte_end - 1.
        let end_cell = if byte_end >= self.total_bytes as usize {
            self.total_cells as usize
        } else {
            match self
                .entries
                .binary_search_by_key(&(byte_end as u32), |e| e.byte_start)
            {
                Ok(idx) => self.entries[idx].cell_start as usize,
                Err(idx) => {
                    if idx > 0 {
                        self.entries[idx - 1].cell_end() as usize
                    } else {
                        0
                    }
                }
            }
        };

        (start_cell, end_cell)
    }

    // -----------------------------------------------------------------------
    // Reverse lookups (cell → byte)
    // -----------------------------------------------------------------------

    /// Map a visual cell column to a source byte offset.
    ///
    /// Continuation cells (cells within a wide character) map back to the
    /// cluster's start byte. Returns `total_bytes` for cells at or past
    /// the total width.
    pub fn cell_to_byte(&self, cell_col: usize) -> usize {
        if self.entries.is_empty() || cell_col >= self.total_cells as usize {
            return self.total_bytes as usize;
        }

        // Lower bound: first entry whose `cell_start >= cell_col`. Zero-width
        // clusters (combining marks, ZWSP/ZWJ) share a `cell_start` with the
        // following cluster, so `cell_start` is non-decreasing but NOT unique.
        // `binary_search_by_key` would return an arbitrary match among the
        // duplicates; we must resolve to the FIRST cluster owning the column so
        // that `byte → cell → byte` snaps to the cluster start (invariant #1).
        let idx = self
            .entries
            .partition_point(|e| (e.cell_start as usize) < cell_col);
        if idx < self.entries.len() && self.entries[idx].cell_start as usize == cell_col {
            self.entries[idx].byte_start as usize
        } else {
            // cell_col is a continuation cell — snap to the containing cluster.
            // `idx > 0` holds because `entries[0].cell_start == 0 <= cell_col`.
            self.entries[idx - 1].byte_start as usize
        }
    }

    /// Map a visual cell column to the containing `ClusterEntry`.
    ///
    /// Returns `None` for empty maps or cells past the total width.
    pub fn cell_to_entry(&self, cell_col: usize) -> Option<&ClusterEntry> {
        if self.entries.is_empty() || cell_col >= self.total_cells as usize {
            return None;
        }

        // Lower bound over the (non-unique, due to zero-width clusters)
        // `cell_start` key — resolve to the FIRST cluster owning the column.
        // See `cell_to_byte` for why `binary_search_by_key` is unsafe here.
        let idx = self
            .entries
            .partition_point(|e| (e.cell_start as usize) < cell_col);
        if idx < self.entries.len() && self.entries[idx].cell_start as usize == cell_col {
            Some(&self.entries[idx])
        } else {
            // Continuation cell — snap to the containing (previous) cluster if
            // the column falls within its width. `idx > 0` because
            // `entries[0].cell_start == 0 <= cell_col`.
            let entry = &self.entries[idx - 1];
            if (cell_col as u32) < entry.cell_end() {
                Some(entry)
            } else {
                None
            }
        }
    }

    /// Map a visual cell range to a source byte range.
    ///
    /// Returns `(byte_start, byte_end)` covering all clusters that overlap
    /// the given cell range. Continuation cells are resolved to their
    /// owning cluster.
    pub fn cell_range_to_byte_range(&self, cell_start: usize, cell_end: usize) -> (usize, usize) {
        if self.entries.is_empty() || cell_start >= cell_end {
            return (0, 0);
        }

        if !self.byte_order.is_empty() {
            if cell_start >= self.total_cells as usize {
                return (self.total_bytes as usize, self.total_bytes as usize);
            }
            let mut first = self
                .entries
                .partition_point(|e| (e.cell_start as usize) < cell_start);
            if first > 0 && (self.entries[first - 1].cell_end() as usize) > cell_start {
                first -= 1;
            }
            let end_idx = if cell_end >= self.total_cells as usize {
                self.entries.len()
            } else {
                self.entries
                    .partition_point(|e| (e.cell_start as usize) < cell_end)
            };
            if first >= end_idx {
                return (0, 0);
            }
            let mut min_byte = u32::MAX;
            let mut max_byte = 0u32;
            for entry in &self.entries[first..end_idx] {
                min_byte = min_byte.min(entry.byte_start);
                max_byte = max_byte.max(entry.byte_end);
            }
            return (min_byte as usize, max_byte as usize);
        }

        let start_byte = self.cell_to_byte(cell_start);

        let end_byte = if cell_end >= self.total_cells as usize {
            self.total_bytes as usize
        } else {
            // Upper bound: last cluster starting before `cell_end`. This includes
            // both any visible cluster preceded by zero-width clusters at
            // `cell_end - 1` and any wide character partially covered by the range.
            let idx = self
                .entries
                .partition_point(|e| (e.cell_start as usize) < cell_end);
            if idx > 0 {
                self.entries[idx - 1].byte_end as usize
            } else {
                0
            }
        };

        (start_byte, end_byte.max(start_byte))
    }

    // -----------------------------------------------------------------------
    // Grapheme-level accessors
    // -----------------------------------------------------------------------

    /// Map a grapheme index to a visual cell column.
    pub fn grapheme_to_cell(&self, grapheme_index: usize) -> usize {
        self.entries
            .get(grapheme_index)
            .map_or(self.total_cells as usize, |e| e.cell_start as usize)
    }

    /// Map a visual cell column to a grapheme index.
    pub fn cell_to_grapheme(&self, cell_col: usize) -> usize {
        self.cell_to_entry(cell_col)
            .map_or(self.entries.len(), |e| e.grapheme_index as usize)
    }

    /// Map a grapheme index to a byte offset.
    pub fn grapheme_to_byte(&self, grapheme_index: usize) -> usize {
        self.entries
            .get(grapheme_index)
            .map_or(self.total_bytes as usize, |e| e.byte_start as usize)
    }

    /// Map a byte offset to a grapheme index.
    pub fn byte_to_grapheme(&self, byte_offset: usize) -> usize {
        self.byte_to_entry(byte_offset)
            .map_or(self.entries.len(), |e| e.grapheme_index as usize)
    }

    // -----------------------------------------------------------------------
    // Aggregate accessors
    // -----------------------------------------------------------------------

    /// Total visual width in cells.
    #[inline]
    pub fn total_cells(&self) -> usize {
        self.total_cells as usize
    }

    /// Total byte length of the source text.
    #[inline]
    pub fn total_bytes(&self) -> usize {
        self.total_bytes as usize
    }

    /// Number of grapheme clusters.
    #[inline]
    pub fn cluster_count(&self) -> usize {
        self.entries.len()
    }

    /// Whether the map is empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Iterate over all cluster entries.
    #[inline]
    pub fn entries(&self) -> &[ClusterEntry] {
        &self.entries
    }

    /// Get the cluster entry at a grapheme index.
    #[inline]
    pub fn get(&self, grapheme_index: usize) -> Option<&ClusterEntry> {
        self.entries.get(grapheme_index)
    }

    /// Extract text from the source string for a cell range.
    ///
    /// Returns the substring covering all clusters that overlap the
    /// given visual cell range.
    pub fn extract_text_for_cells<'a>(
        &self,
        source: &'a str,
        cell_start: usize,
        cell_end: usize,
    ) -> &'a str {
        let (byte_start, byte_end) = self.cell_range_to_byte_range(cell_start, cell_end);
        if byte_start >= source.len() {
            return "";
        }
        let end = byte_end.min(source.len());
        &source[byte_start..end]
    }
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // Construction tests
    // -----------------------------------------------------------------------

    #[test]
    fn empty_text() {
        let map = ClusterMap::from_text("");
        assert!(map.is_empty());
        assert_eq!(map.total_cells(), 0);
        assert_eq!(map.total_bytes(), 0);
        assert_eq!(map.cluster_count(), 0);
    }

    #[test]
    fn ascii_text() {
        let map = ClusterMap::from_text("Hello");
        assert_eq!(map.cluster_count(), 5);
        assert_eq!(map.total_cells(), 5);
        assert_eq!(map.total_bytes(), 5);

        // Each ASCII char is 1 byte, 1 cell.
        for i in 0..5 {
            let e = map.get(i).unwrap();
            assert_eq!(e.byte_start, i as u32);
            assert_eq!(e.byte_end, (i + 1) as u32);
            assert_eq!(e.cell_start, i as u32);
            assert_eq!(e.cell_width, 1);
        }
    }

    #[test]
    fn wide_chars() {
        // "世界" — 2 CJK chars, each 3 bytes and 2 cells wide
        let text = "\u{4E16}\u{754C}";
        let map = ClusterMap::from_text(text);

        assert_eq!(map.cluster_count(), 2);
        assert_eq!(map.total_bytes(), 6);
        assert_eq!(map.total_cells(), 4);

        let e0 = map.get(0).unwrap();
        assert_eq!(e0.byte_start, 0);
        assert_eq!(e0.byte_end, 3);
        assert_eq!(e0.cell_start, 0);
        assert_eq!(e0.cell_width, 2);

        let e1 = map.get(1).unwrap();
        assert_eq!(e1.byte_start, 3);
        assert_eq!(e1.byte_end, 6);
        assert_eq!(e1.cell_start, 2);
        assert_eq!(e1.cell_width, 2);
    }

    #[test]
    fn mixed_ascii_and_wide() {
        // "Hi世界!" — 2 ASCII + 2 CJK + 1 ASCII
        let text = "Hi\u{4E16}\u{754C}!";
        let map = ClusterMap::from_text(text);

        assert_eq!(map.cluster_count(), 5);
        assert_eq!(map.total_bytes(), 9); // 2 + 3 + 3 + 1
        assert_eq!(map.total_cells(), 7); // 1+1+2+2+1

        // Verify cell starts.
        assert_eq!(map.get(0).unwrap().cell_start, 0); // 'H'
        assert_eq!(map.get(1).unwrap().cell_start, 1); // 'i'
        assert_eq!(map.get(2).unwrap().cell_start, 2); // '世'
        assert_eq!(map.get(3).unwrap().cell_start, 4); // '界'
        assert_eq!(map.get(4).unwrap().cell_start, 6); // '!'
    }

    #[test]
    fn zero_width_clusters_round_trip_to_first_owner() {
        // ZWSP (U+200B) is a zero-width grapheme cluster on its own. Two of them
        // between real chars create *duplicate* `cell_start` values, which used
        // to make the reverse lookups land on an arbitrary (often the LAST)
        // cluster sharing a column via `binary_search_by_key`. Regression for
        // the `fuzz_text_cluster_map` panic: byte -> cell -> byte must snap to
        // the FIRST cluster owning the column (invariant #1), so the round-trip
        // never overshoots (`back <= byte_start`).
        let text = "a\u{200B}\u{200B}b";
        let map = ClusterMap::from_text(text);

        // The input must actually exercise zero-width / duplicate columns, else
        // this regression guard would be vacuous.
        assert!(
            map.entries().iter().any(|e| e.cell_width == 0),
            "expected at least one zero-width cluster"
        );
        let cell_starts: Vec<u32> = map.entries().iter().map(|e| e.cell_start).collect();
        assert!(
            cell_starts.windows(2).any(|w| w[0] == w[1]),
            "expected duplicate cell_start columns"
        );

        // Round-trip invariant — exactly what the fuzz target asserts.
        for e in map.entries() {
            let cell = map.byte_to_cell(e.byte_start as usize);
            let back = map.cell_to_byte(cell);
            assert!(
                back <= e.byte_start as usize,
                "round-trip overshoot: byte {} -> cell {} -> byte {}",
                e.byte_start,
                cell,
                back
            );
        }

        // The shared column resolves to the FIRST (lowest-byte) owning cluster,
        // and `cell_to_entry` agrees with `cell_to_byte`.
        let first_at_col1 = map
            .entries()
            .iter()
            .find(|e| e.cell_start == 1)
            .expect("a cluster at cell column 1");
        assert_eq!(map.cell_to_byte(1), first_at_col1.byte_start as usize);
        assert_eq!(
            map.cell_to_entry(1).map(|e| e.byte_start),
            Some(first_at_col1.byte_start)
        );
    }

    #[test]
    fn fuzz_crash_control_chars_round_trip() {
        // The exact minimized input that crashed `fuzz_text_cluster_map` in CI:
        // bytes 0x32 0x03 0x0a = '2' + U+0003 (ETX, zero-width) + '\n' (width 1).
        // The two clusters at byte 1 and byte 2 share cell column 1, so the old
        // `binary_search_by_key` resolved cell 1 to the LAST cluster (byte 2),
        // making `cell_to_byte(byte_to_cell(1)) == 2 > 1` and tripping the
        // round-trip assertion. The lower-bound fix resolves cell 1 to byte 1.
        let text = "2\u{03}\n";
        let map = ClusterMap::from_text(text);

        for e in map.entries() {
            let cell = map.byte_to_cell(e.byte_start as usize);
            let back = map.cell_to_byte(cell);
            assert!(
                back <= e.byte_start as usize,
                "round-trip overshoot: byte {} -> cell {} -> byte {}",
                e.byte_start,
                cell,
                back
            );
        }

        // Cell column 1 is owned by the first (lowest-byte) cluster there.
        assert_eq!(map.cell_to_byte(1), 1);
    }

    #[test]
    fn fuzz_crash_0x0b_and_zero_width_only_eof_contract() {
        // Minimized 1-byte fuzz input 0x0b (VT) and multi-cluster zero-width-only
        // inputs have total_cells == 0, so every cluster sits at the visual EOF
        // column (cell_start == total_cells == 0). Forward lookup maps every byte
        // to cell 0, and reverse lookup at cell_col >= total_cells returns
        // total_bytes (the documented EOF boundary).
        for text in ["\x0b", "\0", "\u{200B}\u{200C}\x0b"] {
            let map = ClusterMap::from_text(text);
            assert!(!map.is_empty());
            assert_eq!(map.total_cells(), 0);
            assert_eq!(map.total_bytes(), text.len());

            for entry in map.entries() {
                assert_eq!(entry.cell_start, 0);
                assert_eq!(entry.cell_width, 0);
                let cell = map.byte_to_cell(entry.byte_start as usize);
                assert_eq!(cell, 0);
                assert_eq!(map.cell_to_byte(cell), text.len());
                assert!(map.cell_to_entry(cell).is_none());
            }
            assert_eq!(map.cell_range_to_byte_range(0, 0), (0, 0));
        }
    }

    #[test]
    fn zero_width_leading_interior_trailing_and_wide_continuations() {
        // 1. Leading zero-width group before visible ASCII:
        //    clusters at bytes 0..3 (\u{200B}), 3..4 (\x0b), and 4..5 ('A')
        //    all share cell_start == 0, while total_cells == 1.
        let leading = "\u{200B}\x0bA";
        let map_leading = ClusterMap::from_text(leading);
        assert_eq!(map_leading.total_cells(), 1);
        assert_eq!(map_leading.total_bytes(), 5);
        assert_eq!(map_leading.cell_to_byte(0), 0);
        assert_eq!(map_leading.cell_to_entry(0).unwrap().byte_start, 0);
        for entry in map_leading.entries() {
            let cell = map_leading.byte_to_cell(entry.byte_start as usize);
            assert_eq!(cell, 0);
            assert_eq!(map_leading.cell_to_byte(cell), 0);
        }
        assert_eq!(map_leading.cell_to_byte(1), 5);
        assert_eq!(map_leading.extract_text_for_cells(leading, 0, 1), leading);

        // 2. Trailing zero-width group after visible ASCII:
        //    'A' (bytes 0..1, cell 0..1) followed by \u{200B} (1..4, cell 1..1)
        //    and \x0b (4..5, cell 1..1). Visual width is 1; cell 1 is visual EOF.
        let trailing = "A\u{200B}\x0b";
        let map_trailing = ClusterMap::from_text(trailing);
        assert_eq!(map_trailing.total_cells(), 1);
        assert_eq!(map_trailing.total_bytes(), 5);
        assert_eq!(map_trailing.cell_to_byte(0), 0);
        assert_eq!(map_trailing.cell_to_byte(1), 5);
        assert!(map_trailing.cell_to_entry(1).is_none());
        assert_eq!(map_trailing.byte_to_cell(0), 0);
        assert_eq!(map_trailing.byte_to_cell(1), 1);
        assert_eq!(map_trailing.byte_to_cell(4), 1);
        // Full-line extraction [0, total_cells) includes trailing zero-width bytes.
        assert_eq!(
            map_trailing.extract_text_for_cells(trailing, 0, 1),
            trailing
        );

        // 3. Wide continuations + interior & trailing zero-width clusters:
        //    '世' (0..3, cells 0..2), '\u{200B}' (3..6, cell 2..2),
        //    '界' (6..9, cells 2..4), '\x0b' (9..10, cell 4..4).
        let mixed = "\u{4E16}\u{200B}\u{754C}\x0b";
        let map_mixed = ClusterMap::from_text(mixed);
        assert_eq!(map_mixed.total_cells(), 4);
        assert_eq!(map_mixed.total_bytes(), 10);
        // Cell 0 and continuation cell 1 both resolve to '世' (byte 0).
        assert_eq!(map_mixed.cell_to_byte(0), 0);
        assert_eq!(map_mixed.cell_to_byte(1), 0);
        // Cell 2 resolves to the first owner at column 2 ('\u{200B}' at byte 3).
        assert_eq!(map_mixed.cell_to_byte(2), 3);
        assert_eq!(map_mixed.cell_to_entry(2).unwrap().byte_start, 3);
        // Continuation cell 3 resolves to the wide cluster '界' (byte 6).
        assert_eq!(map_mixed.cell_to_byte(3), 6);
        assert_eq!(map_mixed.cell_to_entry(3).unwrap().byte_start, 6);
        // Cell 4 (== total_cells) is visual EOF (byte 10).
        assert_eq!(map_mixed.cell_to_byte(4), 10);
        assert!(map_mixed.cell_to_entry(4).is_none());
    }

    #[test]
    fn combining_marks() {
        // "é" as e + combining acute: single grapheme, 2 bytes, 1 cell
        let text = "e\u{0301}";
        let map = ClusterMap::from_text(text);

        assert_eq!(map.cluster_count(), 1);
        assert_eq!(map.total_bytes(), 3); // 'e' (1) + U+0301 (2)
        assert_eq!(map.total_cells(), 1);

        let e = map.get(0).unwrap();
        assert_eq!(e.byte_start, 0);
        assert_eq!(e.byte_end, 3);
        assert_eq!(e.cell_width, 1);
    }

    // -----------------------------------------------------------------------
    // Forward lookup tests (byte → cell)
    // -----------------------------------------------------------------------

    #[test]
    fn byte_to_cell_ascii() {
        let map = ClusterMap::from_text("Hello");
        for i in 0..5 {
            assert_eq!(map.byte_to_cell(i), i);
        }
        assert_eq!(map.byte_to_cell(5), 5); // past end
    }

    #[test]
    fn byte_to_cell_wide() {
        let text = "Hi\u{4E16}\u{754C}!";
        let map = ClusterMap::from_text(text);

        assert_eq!(map.byte_to_cell(0), 0); // 'H'
        assert_eq!(map.byte_to_cell(1), 1); // 'i'
        assert_eq!(map.byte_to_cell(2), 2); // '世' start
        assert_eq!(map.byte_to_cell(5), 4); // '界' start
        assert_eq!(map.byte_to_cell(8), 6); // '!'
    }

    #[test]
    fn byte_to_cell_mid_cluster_snaps() {
        let text = "\u{4E16}"; // '世' is 3 bytes
        let map = ClusterMap::from_text(text);

        // Mid-byte offsets snap to cluster start.
        assert_eq!(map.byte_to_cell(0), 0);
        assert_eq!(map.byte_to_cell(1), 0); // mid-cluster → cluster start
        assert_eq!(map.byte_to_cell(2), 0); // mid-cluster → cluster start
    }

    #[test]
    fn byte_to_entry() {
        let text = "AB\u{4E16}C";
        let map = ClusterMap::from_text(text);

        let e = map.byte_to_entry(0).unwrap();
        assert_eq!(e.byte_start, 0); // 'A'

        let e = map.byte_to_entry(2).unwrap();
        assert_eq!(e.byte_start, 2); // '世'

        // Mid-cluster lookup.
        let e = map.byte_to_entry(3).unwrap();
        assert_eq!(e.byte_start, 2); // still '世'

        assert!(map.byte_to_entry(100).is_none());
    }

    // -----------------------------------------------------------------------
    // Reverse lookup tests (cell → byte)
    // -----------------------------------------------------------------------

    #[test]
    fn cell_to_byte_ascii() {
        let map = ClusterMap::from_text("Hello");
        for i in 0..5 {
            assert_eq!(map.cell_to_byte(i), i);
        }
        assert_eq!(map.cell_to_byte(5), 5); // past end
    }

    #[test]
    fn cell_to_byte_wide() {
        let text = "Hi\u{4E16}\u{754C}!";
        let map = ClusterMap::from_text(text);

        assert_eq!(map.cell_to_byte(0), 0); // 'H'
        assert_eq!(map.cell_to_byte(1), 1); // 'i'
        assert_eq!(map.cell_to_byte(2), 2); // '世'
        assert_eq!(map.cell_to_byte(3), 2); // continuation → same '世'
        assert_eq!(map.cell_to_byte(4), 5); // '界'
        assert_eq!(map.cell_to_byte(5), 5); // continuation → same '界'
        assert_eq!(map.cell_to_byte(6), 8); // '!'
    }

    #[test]
    fn cell_to_entry_continuation() {
        let text = "\u{4E16}"; // '世' — 2 cells
        let map = ClusterMap::from_text(text);

        // Both cells map to the same entry.
        let e0 = map.cell_to_entry(0).unwrap();
        let e1 = map.cell_to_entry(1).unwrap();
        assert_eq!(e0, e1);
        assert_eq!(e0.byte_start, 0);
        assert_eq!(e0.cell_width, 2);
    }

    // -----------------------------------------------------------------------
    // Range conversion tests
    // -----------------------------------------------------------------------

    #[test]
    fn byte_range_to_cell_range_ascii() {
        let map = ClusterMap::from_text("Hello World");
        assert_eq!(map.byte_range_to_cell_range(0, 5), (0, 5)); // "Hello"
        assert_eq!(map.byte_range_to_cell_range(6, 11), (6, 11)); // "World"
    }

    #[test]
    fn byte_range_to_cell_range_wide() {
        let text = "Hi\u{4E16}\u{754C}!"; // cells: H(0) i(1) 世(2,3) 界(4,5) !(6)
        let map = ClusterMap::from_text(text);

        // Byte range covering '世界' (bytes 2..8)
        assert_eq!(map.byte_range_to_cell_range(2, 8), (2, 6));
    }

    #[test]
    fn cell_range_to_byte_range_ascii() {
        let map = ClusterMap::from_text("Hello World");
        assert_eq!(map.cell_range_to_byte_range(0, 5), (0, 5));
    }

    #[test]
    fn cell_range_to_byte_range_wide() {
        let text = "Hi\u{4E16}\u{754C}!";
        let map = ClusterMap::from_text(text);

        // Cell range [2, 6) covers 世界
        assert_eq!(map.cell_range_to_byte_range(2, 6), (2, 8));

        // Cell range [3, 5) starts on continuation → snaps to 世, ends including 界
        assert_eq!(map.cell_range_to_byte_range(3, 5), (2, 8));
    }

    // -----------------------------------------------------------------------
    // Grapheme-level accessors
    // -----------------------------------------------------------------------

    #[test]
    fn grapheme_to_cell_and_back() {
        let text = "Hi\u{4E16}\u{754C}!";
        let map = ClusterMap::from_text(text);

        assert_eq!(map.grapheme_to_cell(0), 0); // 'H'
        assert_eq!(map.grapheme_to_cell(2), 2); // '世'
        assert_eq!(map.grapheme_to_cell(4), 6); // '!'
        assert_eq!(map.grapheme_to_cell(5), 7); // past end

        assert_eq!(map.cell_to_grapheme(0), 0); // 'H'
        assert_eq!(map.cell_to_grapheme(2), 2); // '世'
        assert_eq!(map.cell_to_grapheme(3), 2); // continuation → '世'
    }

    #[test]
    fn grapheme_to_byte_and_back() {
        let text = "A\u{4E16}B";
        let map = ClusterMap::from_text(text);

        assert_eq!(map.grapheme_to_byte(0), 0); // 'A'
        assert_eq!(map.grapheme_to_byte(1), 1); // '世'
        assert_eq!(map.grapheme_to_byte(2), 4); // 'B'

        assert_eq!(map.byte_to_grapheme(0), 0); // 'A'
        assert_eq!(map.byte_to_grapheme(1), 1); // '世'
        assert_eq!(map.byte_to_grapheme(4), 2); // 'B'
    }

    // -----------------------------------------------------------------------
    // Extract text
    // -----------------------------------------------------------------------

    #[test]
    fn extract_text_for_cells_ascii() {
        let text = "Hello World";
        let map = ClusterMap::from_text(text);
        assert_eq!(map.extract_text_for_cells(text, 0, 5), "Hello");
        assert_eq!(map.extract_text_for_cells(text, 6, 11), "World");
    }

    #[test]
    fn extract_text_for_cells_wide() {
        let text = "Hi\u{4E16}\u{754C}!";
        let map = ClusterMap::from_text(text);

        // Extract just the CJK chars (cells 2..6).
        assert_eq!(map.extract_text_for_cells(text, 2, 6), "\u{4E16}\u{754C}");

        // Extract including continuation cell.
        assert_eq!(map.extract_text_for_cells(text, 3, 5), "\u{4E16}\u{754C}");
    }

    #[test]
    fn extract_text_empty_range() {
        let text = "Hello";
        let map = ClusterMap::from_text(text);
        assert_eq!(map.extract_text_for_cells(text, 3, 3), "");
    }

    // -----------------------------------------------------------------------
    // Invariant: round-trip
    // -----------------------------------------------------------------------

    #[test]
    fn roundtrip_byte_cell_byte() {
        let texts = [
            "Hello",
            "\u{4E16}\u{754C}",
            "Hi\u{4E16}\u{754C}!",
            "e\u{0301}f",
            "\u{05E9}\u{05DC}\u{05D5}\u{05DD}",
            "",
        ];

        for text in texts {
            let map = ClusterMap::from_text(text);

            for entry in map.entries() {
                let byte = entry.byte_start as usize;
                let cell = map.byte_to_cell(byte);
                let back = map.cell_to_byte(cell);
                assert_eq!(
                    back, byte,
                    "Round-trip failed for text={text:?} byte={byte}"
                );
            }
        }
    }

    #[test]
    fn roundtrip_cell_byte_cell() {
        let texts = [
            "Hello",
            "\u{4E16}\u{754C}",
            "Hi\u{4E16}\u{754C}!",
            "e\u{0301}f",
        ];

        for text in texts {
            let map = ClusterMap::from_text(text);

            for entry in map.entries() {
                let cell = entry.cell_start as usize;
                let byte = map.cell_to_byte(cell);
                let back = map.byte_to_cell(byte);
                assert_eq!(
                    back, cell,
                    "Round-trip failed for text={text:?} cell={cell}"
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // Invariant: monotonicity
    // -----------------------------------------------------------------------

    #[test]
    fn monotonicity() {
        let texts = [
            "Hello World",
            "Hi\u{4E16}\u{754C}! \u{05E9}\u{05DC}\u{05D5}\u{05DD}",
            "e\u{0301}\u{0302}",
        ];

        for text in texts {
            let map = ClusterMap::from_text(text);

            for window in map.entries().windows(2) {
                assert!(
                    window[0].byte_start < window[1].byte_start,
                    "Byte monotonicity violated: {:?}",
                    window
                );
                assert!(
                    window[0].cell_start < window[1].cell_start,
                    "Cell monotonicity violated: {:?}",
                    window
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // Invariant: contiguity
    // -----------------------------------------------------------------------

    #[test]
    fn contiguity() {
        let text = "Hi\u{4E16}\u{754C}!";
        let map = ClusterMap::from_text(text);

        // Byte ranges are contiguous.
        for window in map.entries().windows(2) {
            assert_eq!(
                window[0].byte_end, window[1].byte_start,
                "Byte gap: {:?}",
                window
            );
        }

        // Cell ranges are contiguous.
        for window in map.entries().windows(2) {
            assert_eq!(
                window[0].cell_end(),
                window[1].cell_start,
                "Cell gap: {:?}",
                window
            );
        }

        // First entry starts at 0.
        assert_eq!(map.entries()[0].byte_start, 0);
        assert_eq!(map.entries()[0].cell_start, 0);

        // Last entry ends at total.
        let last = map.entries().last().unwrap();
        assert_eq!(last.byte_end, map.total_bytes() as u32);
        assert_eq!(last.cell_end(), map.total_cells() as u32);
    }

    // -----------------------------------------------------------------------
    // Shaped run integration
    // -----------------------------------------------------------------------

    #[test]
    fn from_shaped_run_noop() {
        use crate::script_segmentation::{RunDirection, Script};
        use crate::shaping::{FontFeatures, NoopShaper, TextShaper};

        let text = "Hi\u{4E16}!";
        let shaper = NoopShaper;
        let ff = FontFeatures::default();
        let run = shaper.shape(text, Script::Latin, RunDirection::Ltr, &ff);

        let map = ClusterMap::from_shaped_run(text, &run);

        // Same result as from_text for NoopShaper.
        let text_map = ClusterMap::from_text(text);

        assert_eq!(map.cluster_count(), text_map.cluster_count());
        assert_eq!(map.total_cells(), text_map.total_cells());
        assert_eq!(map.total_bytes(), text_map.total_bytes());
    }

    #[test]
    fn from_shaped_run_empty() {
        use crate::shaping::ShapedRun;

        let map = ClusterMap::from_shaped_run(
            "",
            &ShapedRun {
                glyphs: vec![],
                total_advance: 0,
            },
        );
        assert!(map.is_empty());
    }

    #[test]
    fn from_shaped_run_ligature_cluster_boundaries() {
        use crate::shaping::{ShapedGlyph, ShapedRun};

        let text = "file";
        let run = ShapedRun {
            glyphs: vec![
                ShapedGlyph {
                    glyph_id: 1,
                    cluster: 0, // "fi" cluster
                    x_advance: 2,
                    y_advance: 0,
                    x_offset: 0,
                    y_offset: 0,
                },
                ShapedGlyph {
                    glyph_id: 2,
                    cluster: 2,
                    x_advance: 1,
                    y_advance: 0,
                    x_offset: 0,
                    y_offset: 0,
                },
                ShapedGlyph {
                    glyph_id: 3,
                    cluster: 3,
                    x_advance: 1,
                    y_advance: 0,
                    x_offset: 0,
                    y_offset: 0,
                },
            ],
            total_advance: 4,
        };

        let map = ClusterMap::from_shaped_run(text, &run);
        assert_eq!(map.cluster_count(), 3);
        assert_eq!(map.total_cells(), 4);

        // Mid-byte in "fi" snaps to ligature cluster start.
        assert_eq!(map.byte_to_cell(0), 0);
        assert_eq!(map.byte_to_cell(1), 0);
        assert_eq!(map.byte_to_cell(2), 2);

        // Continuation cell snaps back to cluster start for interaction mapping.
        assert_eq!(map.cell_to_byte(1), 0);
        assert_eq!(map.cell_to_byte(2), 2);

        // Copy extraction over the ligature cluster preserves canonical text.
        assert_eq!(map.extract_text_for_cells(text, 0, 2), "fi");
    }

    #[test]
    fn cell_range_includes_visible_cluster_after_zero_width_prefix() {
        let text = "a\u{200B}bc";
        let map = ClusterMap::from_text(text);
        assert_eq!(map.extract_text_for_cells(text, 1, 2), "\u{200B}b");
        assert_eq!(map.extract_text_for_cells(text, 0, 2), "a\u{200B}b");

        let cjk = "世\u{200B}界x";
        let cjk_map = ClusterMap::from_text(cjk);
        assert_eq!(cjk_map.extract_text_for_cells(cjk, 2, 3), "\u{200B}界");
        assert_eq!(cjk_map.extract_text_for_cells(cjk, 0, 2), "世");

        // Large offsets past u32::MAX must return None rather than truncating.
        assert!(map.byte_to_entry(usize::MAX).is_none());
    }

    #[test]
    fn from_shaped_run_handles_rtl_descending_clusters_without_inverting_ranges() {
        use crate::shaping::{ShapedGlyph, ShapedRun};

        // Hebrew "שלום" (4 x 2-byte chars = 8 bytes); visual LTR glyphs carry
        // descending logical cluster byte offsets [6, 4, 2, 0].
        let text = "שלום";
        let run = ShapedRun {
            glyphs: vec![
                ShapedGlyph {
                    glyph_id: 1,
                    cluster: 6,
                    x_advance: 1,
                    y_advance: 0,
                    x_offset: 0,
                    y_offset: 0,
                },
                ShapedGlyph {
                    glyph_id: 2,
                    cluster: 4,
                    x_advance: 1,
                    y_advance: 0,
                    x_offset: 0,
                    y_offset: 0,
                },
                ShapedGlyph {
                    glyph_id: 3,
                    cluster: 2,
                    x_advance: 1,
                    y_advance: 0,
                    x_offset: 0,
                    y_offset: 0,
                },
                ShapedGlyph {
                    glyph_id: 4,
                    cluster: 0,
                    x_advance: 1,
                    y_advance: 0,
                    x_offset: 0,
                    y_offset: 0,
                },
            ],
            total_advance: 4,
        };

        let map = ClusterMap::from_shaped_run(text, &run);
        assert_eq!(map.cluster_count(), 4);
        for entry in map.entries() {
            assert!(
                entry.byte_start < entry.byte_end,
                "RTL entry must have ascending byte range: {entry:?}"
            );
            assert!(text.get(entry.byte_range()).is_some());
        }
        assert_eq!(map.byte_to_cell(0), 3);
        assert_eq!(map.byte_to_cell(2), 2);
        assert_eq!(map.byte_to_cell(4), 1);
        assert_eq!(map.byte_to_cell(6), 0);
        assert_eq!(map.byte_to_entry(1).unwrap().byte_start, 0);
        assert_eq!(map.byte_range_to_cell_range(0, 4), (2, 4));
        assert_eq!(map.cell_range_to_byte_range(4, 5), (8, 8));

        // Duplicate RTL byte_start resolves to earliest visual cell, and a
        // trailing zero-width cluster at total_cells is preserved in full range.
        let rtl_zw = "\u{200F}ש";
        let zw_run = ShapedRun {
            glyphs: vec![
                ShapedGlyph {
                    glyph_id: 10,
                    cluster: 3,
                    x_advance: 1,
                    y_advance: 0,
                    x_offset: 0,
                    y_offset: 0,
                },
                ShapedGlyph {
                    glyph_id: 11,
                    cluster: 4,
                    x_advance: 1,
                    y_advance: 0,
                    x_offset: 0,
                    y_offset: 0,
                },
                ShapedGlyph {
                    glyph_id: 12,
                    cluster: 0,
                    x_advance: 0,
                    y_advance: 0,
                    x_offset: 0,
                    y_offset: 0,
                },
            ],
            total_advance: 2,
        };
        let zw_map = ClusterMap::from_shaped_run(rtl_zw, &zw_run);
        assert_eq!(zw_map.byte_to_cell(3), 0);
        assert_eq!(zw_map.byte_to_entry(4).unwrap().cell_start, 0);
        assert_eq!(
            zw_map.cell_range_to_byte_range(0, zw_map.total_cells()),
            (0, rtl_zw.len())
        );
        assert_eq!(
            zw_map.cell_range_to_byte_range(zw_map.total_cells(), zw_map.total_cells() + 1),
            (rtl_zw.len(), rtl_zw.len())
        );
        assert_eq!(map.cell_range_to_byte_range(0, 2), (4, 8));
        assert_eq!(map.extract_text_for_cells(text, 0, 2), "ום");
    }
}
