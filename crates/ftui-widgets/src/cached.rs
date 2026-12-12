#![forbid(unsafe_code)]

//! Cached widget wrapper with manual invalidation and optional cache keys.

use crate::{StatefulWidget, Widget};
use ftui_a11y::node::A11yNodeInfo;
use ftui_a11y::tree::A11yTreeBuilder;
use ftui_core::geometry::Rect;
use ftui_render::budget::DegradationLevel;
use ftui_render::buffer::Buffer;
use ftui_render::cell::{Cell, GraphemeId};
use ftui_render::frame::{Frame, HitCell, HitGrid, RemeasureRequest, TextDirection, WidgetSignal};
use ftui_render::grapheme_pool::GraphemePool;
use ftui_render::link_registry::LinkRegistry;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::mem::size_of;

#[cfg(feature = "tracing")]
use tracing::{debug, trace};

/// Cache key strategy for a widget.
pub trait CacheKey<W> {
    /// Return a cache key for the widget, or `None` to disable key-based invalidation.
    fn cache_key(&self, widget: &W) -> Option<u64>;
}

/// No cache key: invalidation is manual only.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoCacheKey;

impl<W> CacheKey<W> for NoCacheKey {
    fn cache_key(&self, _widget: &W) -> Option<u64> {
        None
    }
}

/// Hash-based cache key using `std::hash::Hash`.
#[derive(Debug, Clone, Copy, Default)]
pub struct HashKey;

impl<W: Hash> CacheKey<W> for HashKey {
    fn cache_key(&self, widget: &W) -> Option<u64> {
        Some(hash_value(widget))
    }
}

/// Custom key function wrapper.
#[derive(Debug, Clone, Copy)]
pub struct FnKey<F>(pub F);

impl<W, F: Fn(&W) -> u64> CacheKey<W> for FnKey<F> {
    fn cache_key(&self, widget: &W) -> Option<u64> {
        Some((self.0)(widget))
    }
}

/// Cached widget wrapper.
///
/// Use with [`CachedWidgetState`] via the [`StatefulWidget`] trait.
pub struct CachedWidget<W, K = NoCacheKey> {
    inner: W,
    key: K,
}

/// Internal cached buffer plus captured Frame side-channels.
#[derive(Debug, Clone)]
struct CachedBuffer {
    buffer: Buffer,
    /// Snapshot of interned graphemes referenced by `buffer` so cache hits
    /// invalidate cleanly if `GraphemePool::gc()` or `clear()` swept a slot.
    graphemes: Vec<(GraphemeId, String)>,
    /// Local OSC 8 hyperlink URLs referenced by `buffer` so cache hits
    /// re-register and remap link IDs onto the live `Frame::links`.
    links: Vec<(u32, String)>,
    /// Local hit grid captured when hit testing was enabled on the frame.
    hit_grid: Option<HitGrid>,
    /// Local accessibility nodes in document push order captured when a11y was enabled.
    a11y_nodes: Vec<A11yNodeInfo>,
    /// Explicit a11y focus target set inside the cached widget, if any.
    a11y_explicit_focus: Option<Option<u64>>,
    /// Local cursor position set by the cached widget, if any.
    cursor_position: Option<(u16, u16)>,
    /// Explicit cursor visibility override when the widget toggled cursor visibility.
    cursor_visible: Option<bool>,
    /// Scheduling signals emitted by the cached widget (or budgeted descendants).
    widget_signals: Vec<WidgetSignal>,
    /// VOI remeasure requests emitted by the cached widget (or virtualized descendants).
    remeasure_requests: Vec<RemeasureRequest>,
}

impl CachedBuffer {
    #[allow(clippy::too_many_arguments)]
    fn from_parts(
        buffer: Buffer,
        pool: &GraphemePool,
        link_registry: Option<&LinkRegistry>,
        hit_grid: Option<HitGrid>,
        a11y_nodes: Vec<A11yNodeInfo>,
        a11y_explicit_focus: Option<Option<u64>>,
        cursor_position: Option<(u16, u16)>,
        cursor_visible: Option<bool>,
        widget_signals: Vec<WidgetSignal>,
        remeasure_requests: Vec<RemeasureRequest>,
    ) -> Self {
        let mut graphemes: Vec<(GraphemeId, String)> = Vec::new();
        let mut links: Vec<(u32, String)> = Vec::new();
        for cell in buffer.cells() {
            if let Some(id) = cell.content.grapheme_id()
                && !graphemes.iter().any(|(existing, _)| *existing == id)
                && let Some(text) = pool.get(id)
            {
                graphemes.push((id, text.to_owned()));
            }
            let link_id = cell.attrs.link_id();
            if link_id != 0
                && !links.iter().any(|(existing, _)| *existing == link_id)
                && let Some(url) = link_registry.and_then(|reg| reg.get(link_id))
            {
                links.push((link_id, url.to_owned()));
            }
        }
        Self {
            buffer,
            graphemes,
            links,
            hit_grid,
            a11y_nodes,
            a11y_explicit_focus,
            cursor_position,
            cursor_visible,
            widget_signals,
            remeasure_requests,
        }
    }

    fn graphemes_live(&self, pool: &GraphemePool) -> bool {
        self.graphemes
            .iter()
            .all(|(id, text)| pool.get(*id) == Some(text.as_str()))
    }

    fn approx_size_bytes(&self) -> usize {
        let cells_bytes = self.buffer.len() * size_of::<Cell>();
        let hit_grid_bytes = self.hit_grid.as_ref().map_or(0, |grid| {
            usize::from(grid.width()) * usize::from(grid.height()) * size_of::<HitCell>()
        });
        let graphemes_bytes = self.graphemes.len() * size_of::<(GraphemeId, String)>()
            + self
                .graphemes
                .iter()
                .map(|(_, text)| text.capacity())
                .sum::<usize>();
        let links_bytes = self.links.len() * size_of::<(u32, String)>()
            + self
                .links
                .iter()
                .map(|(_, url)| url.capacity())
                .sum::<usize>();
        let a11y_bytes = self.a11y_nodes.len() * size_of::<A11yNodeInfo>()
            + self
                .a11y_nodes
                .iter()
                .map(|node| {
                    node.name.as_ref().map_or(0, String::capacity)
                        + node.description.as_ref().map_or(0, String::capacity)
                        + node.shortcut.as_ref().map_or(0, String::capacity)
                        + node.children.capacity() * size_of::<u64>()
                })
                .sum::<usize>();
        let signals_bytes = self.widget_signals.len() * size_of::<WidgetSignal>();
        let remeasure_bytes = self.remeasure_requests.len() * size_of::<RemeasureRequest>();

        cells_bytes
            + hit_grid_bytes
            + graphemes_bytes
            + links_bytes
            + a11y_bytes
            + signals_bytes
            + remeasure_bytes
    }
}

/// State for a cached widget.
#[derive(Debug, Clone, Default)]
pub struct CachedWidgetState {
    cache: Option<CachedBuffer>,
    last_size: Option<(u16, u16)>,
    dirty: bool,
    last_key: Option<u64>,
    last_opacity_bits: Option<u32>,
    last_degradation: Option<DegradationLevel>,
    last_text_direction: Option<TextDirection>,
    last_has_links: Option<bool>,
    last_has_hit_grid: Option<bool>,
    last_has_a11y: Option<bool>,
    last_widget_budget: Option<ftui_render::frame::WidgetBudget>,
}

#[cfg(feature = "tracing")]
#[derive(Debug, Clone, Copy)]
enum CacheMissReason {
    Empty,
    Dirty,
    SizeChanged,
    KeyChanged,
    ContextChanged,
    GraphemesStale,
}

impl<W> CachedWidget<W, NoCacheKey> {
    /// Create a cached widget with manual invalidation.
    pub fn new(widget: W) -> Self {
        Self {
            inner: widget,
            key: NoCacheKey,
        }
    }
}

impl<W: Hash> CachedWidget<W, HashKey> {
    /// Create a cached widget using `Hash` as the cache key.
    pub fn with_hash(widget: W) -> Self {
        Self {
            inner: widget,
            key: HashKey,
        }
    }
}

impl<W, F: Fn(&W) -> u64> CachedWidget<W, FnKey<F>> {
    /// Create a cached widget with a custom cache key function.
    pub fn with_key(widget: W, key_fn: F) -> Self {
        Self {
            inner: widget,
            key: FnKey(key_fn),
        }
    }
}

impl<W, K> CachedWidget<W, K> {
    /// Access the inner widget.
    pub fn inner(&self) -> &W {
        &self.inner
    }

    /// Mutable access to the inner widget.
    pub fn inner_mut(&mut self) -> &mut W {
        &mut self.inner
    }

    /// Consume the wrapper and return the inner widget.
    pub fn into_inner(self) -> W {
        self.inner
    }

    /// Mark the cache as dirty (forces a re-render on next draw).
    pub fn mark_dirty(&self, state: &mut CachedWidgetState) {
        state.mark_dirty();
        #[cfg(feature = "tracing")]
        debug!(
            widget = std::any::type_name::<W>(),
            "Cache invalidated via mark_dirty()"
        );
    }
}

impl CachedWidgetState {
    /// Create a new empty cache state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Mark the cache dirty without logging.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Drop cached buffer to free memory.
    pub fn clear_cache(&mut self) {
        self.cache = None;
    }

    /// Approximate cache size in bytes (including cells, hit grid, graphemes,
    /// links, accessibility nodes, widget signals, and remeasure requests).
    pub fn cache_size_bytes(&self) -> usize {
        self.cache
            .as_ref()
            .map(CachedBuffer::approx_size_bytes)
            .unwrap_or(0)
    }

    /// Check whether a buffer is currently cached and clean.
    #[must_use]
    pub fn is_cached(&self) -> bool {
        self.cache.is_some() && !self.dirty
    }

    /// The cache key from the last render, if any.
    #[must_use]
    pub fn last_key(&self) -> Option<u64> {
        self.last_key
    }
}

impl<W: Widget, K: CacheKey<W>> StatefulWidget for CachedWidget<W, K> {
    type State = CachedWidgetState;

    fn render(&self, area: Rect, frame: &mut Frame, state: &mut CachedWidgetState) {
        #[cfg(feature = "tracing")]
        let _span = tracing::debug_span!(
            "widget_render",
            widget = "CachedWidget",
            x = area.x,
            y = area.y,
            w = area.width,
            h = area.height
        )
        .entered();

        let degradation = frame.degradation.max(frame.buffer.degradation);
        if degradation == DegradationLevel::SkipFrame {
            return;
        }

        if area.is_empty() {
            state.clear_cache();
            state.last_size = Some((area.width, area.height));
            return;
        }

        let key = self.key.cache_key(&self.inner);
        let size = (area.width, area.height);
        let size_changed = state.last_size != Some(size);
        let key_changed = key != state.last_key;
        let opacity = frame.buffer.current_opacity();
        let opacity_bits = opacity.to_bits();
        let text_direction = frame.text_direction;
        let has_links = frame.links.is_some();
        let has_hit_grid = frame.hit_grid.is_some();
        let has_a11y = frame.a11y_enabled();
        let context_changed = state.last_opacity_bits != Some(opacity_bits)
            || state.last_degradation != Some(degradation)
            || state.last_text_direction != Some(text_direction)
            || state.last_has_links != Some(has_links)
            || state.last_has_hit_grid != Some(has_hit_grid)
            || state.last_has_a11y != Some(has_a11y)
            || state.last_widget_budget.as_ref() != Some(&frame.widget_budget);
        let graphemes_stale = state
            .cache
            .as_ref()
            .is_some_and(|cache| !cache.graphemes_live(frame.pool));

        let needs_render = state.cache.is_none()
            || state.dirty
            || size_changed
            || key_changed
            || context_changed
            || graphemes_stale;

        #[cfg(feature = "tracing")]
        let reason = if state.cache.is_none() {
            CacheMissReason::Empty
        } else if state.dirty {
            CacheMissReason::Dirty
        } else if size_changed {
            CacheMissReason::SizeChanged
        } else if key_changed {
            CacheMissReason::KeyChanged
        } else if context_changed {
            CacheMissReason::ContextChanged
        } else {
            CacheMissReason::GraphemesStale
        };

        if needs_render {
            let local_area = Rect::from_size(area.width, area.height);
            let mut local_links = has_links.then(LinkRegistry::new);
            let mut local_a11y = has_a11y.then(A11yTreeBuilder::new);
            let (
                buffer,
                hit_grid,
                a11y_order,
                a11y_explicit_focus,
                cursor_pos,
                cursor_vis,
                widget_signals,
                remeasure_requests,
            ) = {
                // Create a temporary frame carrying the parent frame's rendering context,
                // opacity, hit testing, accessibility builder, and cursor state.
                let mut cache_frame = Frame::new(area.width, area.height, frame.pool);
                cache_frame.set_degradation(degradation);
                cache_frame.set_text_direction(text_direction);
                cache_frame.widget_budget = frame.widget_budget.clone();
                if opacity < 1.0 {
                    cache_frame.buffer.push_opacity(opacity);
                }
                cache_frame.cursor_visible = frame.cursor_visible;
                if has_hit_grid {
                    cache_frame.enable_hit_testing();
                }
                if let Some(ref mut reg) = local_links {
                    cache_frame.set_links(reg);
                }
                if let Some(ref mut builder) = local_a11y {
                    cache_frame.set_a11y(builder);
                }
                self.inner.render(local_area, &mut cache_frame);
                let order = cache_frame.take_a11y_order();
                let explicit_focus = cache_frame.a11y_explicit_focus();
                let cursor_pos = cache_frame.cursor_position;
                let cursor_vis = cache_frame.cursor_visible_override();
                let signals = cache_frame.take_widget_signals();
                let remeasures = cache_frame.take_remeasure_requests();
                (
                    cache_frame.buffer,
                    cache_frame.hit_grid,
                    order,
                    explicit_focus,
                    cursor_pos,
                    cursor_vis,
                    signals,
                    remeasures,
                )
            };
            let a11y_nodes = if let Some(ref builder) = local_a11y {
                a11y_order
                    .into_iter()
                    .filter_map(|id| {
                        let mut node = builder.node(id)?.clone();
                        // Parent links are preserved on `node.parent`; `Frame::finish_a11y`
                        // rebuilds `children` cleanly on each replay.
                        node.children.clear();
                        Some(node)
                    })
                    .collect()
            } else {
                Vec::new()
            };
            // Extract buffer plus grapheme, link, hit, a11y, cursor, and scheduling snapshots.
            state.cache = Some(CachedBuffer::from_parts(
                buffer,
                frame.pool,
                local_links.as_ref(),
                hit_grid,
                a11y_nodes,
                a11y_explicit_focus,
                cursor_pos,
                cursor_vis,
                widget_signals,
                remeasure_requests,
            ));
            state.last_size = Some(size);
            state.dirty = false;
            state.last_key = key;
            state.last_opacity_bits = Some(opacity_bits);
            state.last_degradation = Some(degradation);
            state.last_text_direction = Some(text_direction);
            state.last_has_links = Some(has_links);
            state.last_has_hit_grid = Some(has_hit_grid);
            state.last_has_a11y = Some(has_a11y);
            state.last_widget_budget = Some(frame.widget_budget.clone());

            #[cfg(feature = "tracing")]
            debug!(
                widget = std::any::type_name::<W>(),
                reason = ?reason,
                "Cache miss, re-rendering"
            );
        } else {
            #[cfg(feature = "tracing")]
            trace!(
                widget = std::any::type_name::<W>(),
                "Cache hit, using cached buffer"
            );
        }

        if let Some(cache) = &state.cache {
            let src_rect = Rect::from_size(area.width, area.height);
            // `cache.buffer` was rendered with `frame.buffer.current_opacity()`
            // already applied; copy without double-attenuating opacity.
            frame
                .buffer
                .copy_from_without_opacity(&cache.buffer, src_rect, area.x, area.y);
            let clip = area.intersection(&frame.buffer.current_scissor());
            if !cache.links.is_empty() && frame.links.is_some() && !clip.is_empty() {
                // Lazily register each local link ID only if an unclipped cell
                // actually references it, avoiding leaking clipped-out URLs.
                let mut remapped: Vec<(u32, u32)> = Vec::new();
                for y in clip.y..clip.bottom() {
                    for x in clip.x..clip.right() {
                        let local_id = frame.buffer.get(x, y).map_or(0, |c| c.attrs.link_id());
                        if local_id != 0 {
                            let mapped_id = if let Some(&(_, id)) =
                                remapped.iter().find(|(id, _)| *id == local_id)
                            {
                                Some(id)
                            } else if let Some((_, url)) =
                                cache.links.iter().find(|(id, _)| *id == local_id)
                            {
                                let new_id = frame.register_link(url);
                                remapped.push((local_id, new_id));
                                Some(new_id)
                            } else {
                                None
                            };
                            if let Some(mapped_id) = mapped_id
                                && let Some(cell) = frame.buffer.get_mut(x, y)
                            {
                                cell.attrs = cell.attrs.with_link(mapped_id);
                            }
                        }
                    }
                }
            }

            // Replay cached hit regions translated to `area` and clipped to parent scissor.
            if let Some(ref cached_hits) = cache.hit_grid
                && !clip.is_empty()
            {
                let parent_owner = frame.current_hit_owner();
                if let Some(ref mut dest_hits) = frame.hit_grid {
                    for y in clip.y..clip.bottom() {
                        let ly = y - area.y;
                        for x in clip.x..clip.right() {
                            let lx = x - area.x;
                            if let Some(src_cell) = cached_hits.get(lx, ly)
                                && let Some(widget_id) = src_cell.widget_id
                                && let Some(dest_cell) = dest_hits.get_mut(x, y)
                            {
                                dest_cell.widget_id = Some(widget_id);
                                dest_cell.region = src_cell.region;
                                dest_cell.data = src_cell.data;
                                dest_cell.owner = src_cell.owner.or(parent_owner);
                            }
                        }
                    }
                }
            }

            // Replay cached accessibility nodes translated to `area`, tracking
            // `local_id -> Option<assigned_id>` so parent links follow collision
            // re-keying, clipped cached parents never leave dangling/hijacked
            // parent pointers or leak zero-area children, and explicit focus
            // remaps accurately without clobbering focus when clipped away.
            if frame.a11y_enabled() {
                let mut id_map: Vec<(u64, Option<u64>)> =
                    Vec::with_capacity(cache.a11y_nodes.len());
                let mut local_parent_of: Vec<(u64, Option<u64>)> =
                    Vec::with_capacity(cache.a11y_nodes.len());

                for cached_node in &cache.a11y_nodes {
                    local_parent_of.push((cached_node.id, cached_node.parent));
                    let mut node = cached_node.clone();

                    if let Some(local_parent) = node.parent
                        && let Some(&(_, mapped_parent)) =
                            id_map.iter().rev().find(|(id, _)| *id == local_parent)
                    {
                        if let Some(assigned_parent) = mapped_parent {
                            node.parent = Some(assigned_parent);
                        } else if node.bounds.is_empty() {
                            // Mirror `with_a11y_scope`: suppress zero-area children
                            // whose enclosing cached container was clipped away.
                            id_map.push((cached_node.id, None));
                            continue;
                        } else {
                            // Walk up cached ancestors to the nearest unclipped one;
                            // if all cached ancestors were clipped, clear `parent` so
                            // `Frame::push_a11y` attaches to the live enclosing scope.
                            let mut ancestor = local_parent;
                            let mut resolved = None;
                            let mut depth = 0usize;
                            while depth < 256 {
                                let Some(&(_, next_local)) =
                                    local_parent_of.iter().rev().find(|(id, _)| *id == ancestor)
                                else {
                                    break;
                                };
                                let Some(next_id) = next_local else {
                                    break;
                                };
                                if let Some(&(_, Some(assigned))) =
                                    id_map.iter().rev().find(|(id, _)| *id == next_id)
                                {
                                    resolved = Some(assigned);
                                    break;
                                }
                                ancestor = next_id;
                                depth += 1;
                            }
                            node.parent = resolved;
                        }
                    }

                    if !node.bounds.is_empty() {
                        node.bounds = Rect::new(
                            node.bounds.x.saturating_add(area.x),
                            node.bounds.y.saturating_add(area.y),
                            node.bounds.width,
                            node.bounds.height,
                        );
                    }

                    let assigned = frame.push_a11y_returning_id(node);
                    id_map.push((cached_node.id, assigned));
                }

                if !clip.is_empty()
                    && let Some(focus) = cache.a11y_explicit_focus
                {
                    match focus {
                        None => frame.set_a11y_focused(None),
                        Some(local_focus_id) => {
                            if let Some(&(_, mapped)) =
                                id_map.iter().rev().find(|(id, _)| *id == local_focus_id)
                            {
                                if let Some(assigned_focus) = mapped {
                                    frame.set_a11y_focused(Some(assigned_focus));
                                }
                            } else {
                                frame.set_a11y_focused(Some(local_focus_id));
                            }
                        }
                    }
                }
            }

            // Replay translated cursor state when inside the active clip region.
            if let Some((cx, cy)) = cache.cursor_position {
                let ax = cx.saturating_add(area.x);
                let ay = cy.saturating_add(area.y);
                if clip.contains(ax, ay) {
                    frame.set_cursor(Some((ax, ay)));
                    if let Some(vis) = cache.cursor_visible {
                        frame.set_cursor_visible(vis);
                    }
                }
            } else if let Some(vis) = cache.cursor_visible
                && !clip.is_empty()
            {
                frame.set_cursor_visible(vis);
            }

            // Replay captured widget scheduling signals and VOI remeasure requests.
            for signal in &cache.widget_signals {
                frame.register_widget_signal(signal.clone());
            }
            for req in &cache.remeasure_requests {
                frame.push_remeasure_request(*req);
            }
        }
    }
}

fn hash_value<T: Hash>(value: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ftui_render::grapheme_pool::GraphemePool;
    use std::cell::Cell as CounterCell;
    use std::rc::Rc;

    #[derive(Debug, Clone)]
    struct CountWidget {
        count: Rc<CounterCell<u32>>,
    }

    impl Widget for CountWidget {
        fn render(&self, area: Rect, frame: &mut Frame) {
            self.count.set(self.count.get() + 1);
            if !area.is_empty() {
                frame.buffer.set(area.x, area.y, Cell::from_char('x'));
            }
        }
    }

    #[derive(Debug, Clone)]
    struct KeyWidget {
        count: Rc<CounterCell<u32>>,
        key: Rc<CounterCell<u64>>,
    }

    impl Widget for KeyWidget {
        fn render(&self, area: Rect, frame: &mut Frame) {
            self.count.set(self.count.get() + 1);
            if !area.is_empty() {
                frame.buffer.set(area.x, area.y, Cell::from_char('k'));
            }
        }
    }

    #[test]
    fn cache_hit_skips_rerender() {
        let count = Rc::new(CounterCell::new(0));
        let widget = CountWidget {
            count: count.clone(),
        };
        let cached = CachedWidget::new(widget);
        let mut state = CachedWidgetState::default();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 5, &mut pool);
        let area = Rect::new(1, 1, 3, 3);

        cached.render(area, &mut frame, &mut state);
        cached.render(area, &mut frame, &mut state);

        assert_eq!(count.get(), 1);
    }

    #[test]
    fn size_change_forces_rerender() {
        let count = Rc::new(CounterCell::new(0));
        let widget = CountWidget {
            count: count.clone(),
        };
        let cached = CachedWidget::new(widget);
        let mut state = CachedWidgetState::default();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(6, 6, &mut pool);

        cached.render(Rect::new(0, 0, 3, 3), &mut frame, &mut state);
        cached.render(Rect::new(0, 0, 4, 3), &mut frame, &mut state);

        assert_eq!(count.get(), 2);
    }

    #[test]
    fn translation_hits_cache_and_translates_output() {
        let count = Rc::new(CounterCell::new(0));
        let widget = CountWidget {
            count: count.clone(),
        };
        let cached = CachedWidget::new(widget);
        let mut state = CachedWidgetState::default();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(6, 6, &mut pool);

        cached.render(Rect::new(0, 0, 3, 3), &mut frame, &mut state);
        cached.render(Rect::new(2, 1, 3, 3), &mut frame, &mut state);

        assert_eq!(
            count.get(),
            1,
            "pure (x, y) translation with same (w, h) must hit cache"
        );
        assert_eq!(frame.buffer.get(2, 1).unwrap().content.as_char(), Some('x'));
    }

    #[test]
    fn mark_dirty_forces_rerender() {
        let count = Rc::new(CounterCell::new(0));
        let widget = CountWidget {
            count: count.clone(),
        };
        let cached = CachedWidget::new(widget);
        let mut state = CachedWidgetState::default();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 5, &mut pool);
        let area = Rect::new(0, 0, 3, 3);

        cached.render(area, &mut frame, &mut state);
        cached.mark_dirty(&mut state);
        cached.render(area, &mut frame, &mut state);

        assert_eq!(count.get(), 2);
    }

    #[test]
    fn key_change_forces_rerender() {
        let count = Rc::new(CounterCell::new(0));
        let key = Rc::new(CounterCell::new(1));
        let widget = KeyWidget {
            count: count.clone(),
            key: key.clone(),
        };
        let cached = CachedWidget::with_key(widget, |w| w.key.get());
        let mut state = CachedWidgetState::default();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 5, &mut pool);
        let area = Rect::new(0, 0, 3, 3);

        cached.render(area, &mut frame, &mut state);
        key.set(2);
        cached.render(area, &mut frame, &mut state);

        assert_eq!(count.get(), 2);
    }

    #[test]
    fn empty_area_clears_cache() {
        let count = Rc::new(CounterCell::new(0));
        let widget = CountWidget {
            count: count.clone(),
        };
        let cached = CachedWidget::new(widget);
        let mut state = CachedWidgetState::default();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 5, &mut pool);

        // First render populates cache
        cached.render(Rect::new(0, 0, 3, 3), &mut frame, &mut state);
        assert!(state.cache.is_some());

        // Empty area should clear cache
        cached.render(Rect::new(0, 0, 0, 0), &mut frame, &mut state);
        assert!(state.cache.is_none());
        assert_eq!(count.get(), 1);
    }

    #[test]
    fn cache_size_bytes_empty() {
        let state = CachedWidgetState::new();
        assert_eq!(state.cache_size_bytes(), 0);
    }

    #[test]
    fn cache_size_bytes_after_render() {
        let count = Rc::new(CounterCell::new(0));
        let widget = CountWidget {
            count: count.clone(),
        };
        let cached = CachedWidget::new(widget);
        let mut state = CachedWidgetState::new();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 5, &mut pool);

        cached.render(Rect::new(0, 0, 3, 3), &mut frame, &mut state);
        assert!(state.cache_size_bytes() > 0);
        assert_eq!(state.cache_size_bytes(), 9 * std::mem::size_of::<Cell>());
    }

    #[test]
    fn clear_cache_drops_buffer() {
        let count = Rc::new(CounterCell::new(0));
        let widget = CountWidget {
            count: count.clone(),
        };
        let cached = CachedWidget::new(widget);
        let mut state = CachedWidgetState::new();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 5, &mut pool);

        cached.render(Rect::new(0, 0, 3, 3), &mut frame, &mut state);
        assert!(state.cache_size_bytes() > 0);

        state.clear_cache();
        assert_eq!(state.cache_size_bytes(), 0);
    }

    #[test]
    fn mark_dirty_then_clear_on_render() {
        let count = Rc::new(CounterCell::new(0));
        let widget = CountWidget {
            count: count.clone(),
        };
        let cached = CachedWidget::new(widget);
        let mut state = CachedWidgetState::new();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 5, &mut pool);
        let area = Rect::new(0, 0, 3, 3);

        cached.render(area, &mut frame, &mut state);
        assert_eq!(count.get(), 1);

        state.mark_dirty();
        assert!(state.dirty);

        cached.render(area, &mut frame, &mut state);
        assert_eq!(count.get(), 2);
        assert!(!state.dirty);
    }

    #[test]
    fn no_cache_key_returns_none() {
        let key = NoCacheKey;
        assert_eq!(CacheKey::<u32>::cache_key(&key, &42), None);
    }

    #[test]
    fn hash_key_returns_some() {
        let key = HashKey;
        let result = CacheKey::<String>::cache_key(&key, &"hello".to_string());
        assert!(result.is_some());
    }

    #[test]
    fn hash_key_same_value_same_key() {
        let key = HashKey;
        let a = CacheKey::<u64>::cache_key(&key, &42);
        let b = CacheKey::<u64>::cache_key(&key, &42);
        assert_eq!(a, b);
    }

    #[test]
    fn hash_key_different_value_different_key() {
        let key = HashKey;
        let a = CacheKey::<u64>::cache_key(&key, &1);
        let b = CacheKey::<u64>::cache_key(&key, &2);
        assert_ne!(a, b);
    }

    #[test]
    fn fn_key_custom_function() {
        let key = FnKey(|x: &u32| (*x as u64) * 100);
        assert_eq!(CacheKey::<u32>::cache_key(&key, &5), Some(500));
        assert_eq!(CacheKey::<u32>::cache_key(&key, &0), Some(0));
    }

    #[test]
    fn inner_accessors() {
        let count = Rc::new(CounterCell::new(0));
        let widget = CountWidget {
            count: count.clone(),
        };
        let mut cached = CachedWidget::new(widget);

        assert_eq!(cached.inner().count.get(), 0);

        cached.inner_mut().count.set(5);
        assert_eq!(count.get(), 5);

        let inner = cached.into_inner();
        assert_eq!(inner.count.get(), 5);
    }

    #[test]
    fn cached_content_matches_uncached() {
        let count = Rc::new(CounterCell::new(0));
        let widget = CountWidget {
            count: count.clone(),
        };
        let cached = CachedWidget::new(widget.clone());
        let mut state = CachedWidgetState::new();
        let area = Rect::new(0, 0, 3, 3);

        let mut pool_cached = GraphemePool::new();
        let mut frame_cached = Frame::new(3, 3, &mut pool_cached);
        cached.render(area, &mut frame_cached, &mut state);

        let mut pool_direct = GraphemePool::new();
        let mut frame_direct = Frame::new(3, 3, &mut pool_direct);
        widget.render(area, &mut frame_direct);

        assert_eq!(
            frame_cached.buffer.get(0, 0).unwrap().content.as_char(),
            frame_direct.buffer.get(0, 0).unwrap().content.as_char()
        );
    }

    #[test]
    fn multiple_cache_hits_never_rerender() {
        let count = Rc::new(CounterCell::new(0));
        let widget = CountWidget {
            count: count.clone(),
        };
        let cached = CachedWidget::new(widget);
        let mut state = CachedWidgetState::new();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 5, &mut pool);
        let area = Rect::new(0, 0, 3, 3);

        for _ in 0..10 {
            cached.render(area, &mut frame, &mut state);
        }
        assert_eq!(count.get(), 1);
    }

    #[test]
    fn with_hash_uses_hash_key() {
        // with_hash requires W: Hash, so use a simple hashable wrapper
        #[derive(Debug, Clone, Hash)]
        struct HashableLabel(String);

        impl Widget for HashableLabel {
            fn render(&self, area: Rect, frame: &mut Frame) {
                if !area.is_empty() {
                    frame.buffer.set(area.x, area.y, Cell::from_char('h'));
                }
            }
        }

        let widget = HashableLabel("hello".to_string());
        let cached = CachedWidget::with_hash(widget);
        let mut state = CachedWidgetState::new();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 5, &mut pool);
        let area = Rect::new(0, 0, 3, 3);

        // First render: miss
        cached.render(area, &mut frame, &mut state);
        assert!(state.cache.is_some());

        // Same hash => hit (no key change)
        cached.render(area, &mut frame, &mut state);
        // Verify the cache key was set
        assert!(state.last_key.is_some());
    }

    #[test]
    fn no_cache_key_default() {
        let key = NoCacheKey;
        assert_eq!(CacheKey::<u32>::cache_key(&key, &100), None);
    }

    #[test]
    fn hash_key_default() {
        let key = HashKey;
        let result = CacheKey::<u32>::cache_key(&key, &42);
        assert!(result.is_some());
    }

    #[test]
    fn cached_widget_state_new_equals_default() {
        let a = CachedWidgetState::new();
        let b = CachedWidgetState::default();
        assert_eq!(a.cache_size_bytes(), b.cache_size_bytes());
        assert!(!a.dirty);
        assert!(!b.dirty);
    }

    #[test]
    fn same_key_no_rerender() {
        let count = Rc::new(CounterCell::new(0));
        let key = Rc::new(CounterCell::new(42));
        let widget = KeyWidget {
            count: count.clone(),
            key: key.clone(),
        };
        let cached = CachedWidget::with_key(widget, |w| w.key.get());
        let mut state = CachedWidgetState::new();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 5, &mut pool);
        let area = Rect::new(0, 0, 3, 3);

        cached.render(area, &mut frame, &mut state);
        cached.render(area, &mut frame, &mut state);
        cached.render(area, &mut frame, &mut state);

        assert_eq!(count.get(), 1);
    }

    #[test]
    fn cached_widget_invalidates_after_grapheme_pool_gc_and_preserves_links_and_context() {
        struct RichWidget {
            renders: Rc<CounterCell<usize>>,
        }
        impl Widget for RichWidget {
            fn render(&self, area: Rect, frame: &mut Frame) {
                self.renders.set(self.renders.get() + 1);
                let link_id = frame.register_link("https://example.com");
                let text = if frame.text_direction.is_rtl() {
                    "🚀"
                } else {
                    "日"
                };
                let id = frame.intern_with_width(text, 2);
                let mut cell = Cell::new(ftui_render::cell::CellContent::from_grapheme(id));
                cell.attrs = cell.attrs.with_link(link_id);
                if area.width >= 2 && area.height >= 1 {
                    frame.buffer.set(area.x, area.y, cell);
                }
            }
        }

        let renders = Rc::new(CounterCell::new(0));
        let cached = CachedWidget::new(RichWidget {
            renders: renders.clone(),
        });
        let mut state = CachedWidgetState::new();
        let mut pool = GraphemePool::new();
        let area = Rect::new(0, 0, 4, 1);

        // Initial render populates cache, graphemes, and links.
        {
            let mut links = LinkRegistry::new();
            let mut frame = Frame::new(4, 1, &mut pool);
            frame.set_links(&mut links);
            cached.render(area, &mut frame, &mut state);
            assert_eq!(renders.get(), 1);
            let cell = frame.buffer.get(0, 0).unwrap();
            let gid = cell.content.grapheme_id().expect("grapheme present");
            assert_eq!(frame.pool.get(gid), Some("日"));
            assert_eq!(
                frame
                    .links
                    .as_deref()
                    .and_then(|r| r.get(cell.attrs.link_id())),
                Some("https://example.com")
            );
        }

        // Cache hit on fresh frame remaps link IDs without re-rendering inner widget.
        {
            let mut links = LinkRegistry::new();
            let mut frame = Frame::new(4, 1, &mut pool);
            frame.set_links(&mut links);
            cached.render(area, &mut frame, &mut state);
            assert_eq!(renders.get(), 1);
            let cell = frame.buffer.get(0, 0).unwrap();
            assert_eq!(
                frame
                    .links
                    .as_deref()
                    .and_then(|r| r.get(cell.attrs.link_id())),
                Some("https://example.com")
            );
        }

        // Sweeping the pool invalidates stale GraphemeIds and triggers a clean re-render.
        pool.clear();
        {
            let mut links = LinkRegistry::new();
            let mut frame = Frame::new(4, 1, &mut pool);
            frame.set_links(&mut links);
            cached.render(area, &mut frame, &mut state);
            assert_eq!(renders.get(), 2);
            let gid = frame
                .buffer
                .get(0, 0)
                .unwrap()
                .content
                .grapheme_id()
                .unwrap();
            assert_eq!(frame.pool.get(gid), Some("日"));
        }

        // Switching TextDirection invalidates cache and propagates context.
        {
            let mut links = LinkRegistry::new();
            let mut frame = Frame::new(4, 1, &mut pool);
            frame.set_links(&mut links);
            frame.set_text_direction(TextDirection::Rtl);
            cached.render(area, &mut frame, &mut state);
            assert_eq!(renders.get(), 3);
            let gid = frame
                .buffer
                .get(0, 0)
                .unwrap()
                .content
                .grapheme_id()
                .unwrap();
            assert_eq!(frame.pool.get(gid), Some("🚀"));
        }

        // Link remapping must respect current_scissor() so unrelated links outside the
        // scissor are never overwritten and empty clips register no leaked URLs.
        {
            let mut links = LinkRegistry::new();
            let mut frame = Frame::new(4, 1, &mut pool);
            frame.set_links(&mut links);
            frame.set_text_direction(TextDirection::Rtl);
            let foreign_id = frame.register_link("https://foreign.example");
            assert_eq!(foreign_id, 1);
            if let Some(cell) = frame.buffer.get_mut(0, 0) {
                cell.attrs = cell.attrs.with_link(foreign_id);
            }
            // Clip CachedWidget to columns 2..4 so column 0 is outside the scissor.
            frame.buffer.push_scissor(Rect::new(2, 0, 2, 1));
            cached.render(area, &mut frame, &mut state);
            assert_eq!(
                frame
                    .links
                    .as_deref()
                    .and_then(|r| r.get(frame.buffer.get(0, 0).unwrap().attrs.link_id())),
                Some("https://foreign.example"),
                "out-of-scissor cell must retain its own link"
            );
            frame.buffer.pop_scissor();

            // Completely clipped render must not leak link registrations.
            let mut empty_links = LinkRegistry::new();
            let mut empty_clip_frame = Frame::new(4, 1, &mut pool);
            empty_clip_frame.set_links(&mut empty_links);
            empty_clip_frame.set_text_direction(TextDirection::Rtl);
            empty_clip_frame.buffer.push_scissor(Rect::new(0, 0, 0, 0));
            cached.render(area, &mut empty_clip_frame, &mut state);
            assert!(empty_links.is_empty());
        }
    }

    #[test]
    fn cached_widget_partial_clip_only_registers_visible_links() {
        struct TwoLinkWidget;
        impl Widget for TwoLinkWidget {
            fn render(&self, area: Rect, frame: &mut Frame) {
                if area.width < 4 || area.height < 1 {
                    return;
                }
                let visible_id = frame.register_link("https://visible.example");
                let clipped_id = frame.register_link("https://clipped.example");
                let mut left = Cell::from_char('V');
                left.attrs = left.attrs.with_link(visible_id);
                let mut right = Cell::from_char('C');
                right.attrs = right.attrs.with_link(clipped_id);
                frame.buffer.set(area.x, area.y, left);
                frame.buffer.set(area.x + 3, area.y, right);
            }
        }

        let cached = CachedWidget::new(TwoLinkWidget);
        let mut state = CachedWidgetState::new();
        let mut pool = GraphemePool::new();
        let area = Rect::new(0, 0, 4, 1);

        // Prime cache with unclipped render.
        {
            let mut links = LinkRegistry::new();
            let mut frame = Frame::new(4, 1, &mut pool);
            frame.set_links(&mut links);
            cached.render(area, &mut frame, &mut state);
            assert_eq!(links.len(), 2);
        }

        // Cache hit under partial scissor covering only columns 0..2 must only
        // register the visible URL and must not leak the clipped-out URL.
        {
            let mut links = LinkRegistry::new();
            let mut frame = Frame::new(4, 1, &mut pool);
            frame.set_links(&mut links);
            frame.buffer.push_scissor(Rect::new(0, 0, 2, 1));
            cached.render(area, &mut frame, &mut state);
            frame.buffer.pop_scissor();

            let visible_cell_link = frame.buffer.get(0, 0).unwrap().attrs.link_id();
            assert!(frame.buffer.get(3, 0).unwrap().is_empty());
            drop(frame);

            assert_eq!(links.len(), 1);
            assert_eq!(
                links.get(visible_cell_link),
                Some("https://visible.example")
            );
        }
    }

    #[test]
    fn cached_widget_replays_hits_a11y_and_cursor_on_cache_hit() {
        use ftui_a11y::node::A11yRole;
        use ftui_render::frame::{HitId, HitRegion};

        struct InteractiveWidget {
            renders: Rc<CounterCell<u32>>,
        }
        impl Widget for InteractiveWidget {
            fn render(&self, area: Rect, frame: &mut Frame) {
                self.renders.set(self.renders.get() + 1);
                if area.width < 4 || area.height < 2 {
                    return;
                }
                frame.buffer.set(area.x, area.y, Cell::from_char('B'));
                frame.register_hit(
                    Rect::new(area.x, area.y, 2, 1),
                    HitId::new(77),
                    HitRegion::Button,
                    42,
                );
                frame.register_hit(
                    Rect::new(area.x + 2, area.y, 2, 1),
                    HitId::new(78),
                    HitRegion::Content,
                    99,
                );
                let container = A11yNodeInfo::new(100, A11yRole::Group, area).with_name("Panel");
                frame.with_a11y_scope(container, |f| {
                    f.push_a11y(
                        A11yNodeInfo::new(101, A11yRole::Button, Rect::new(area.x, area.y, 2, 1))
                            .with_name("Save"),
                    );
                    f.push_a11y(
                        A11yNodeInfo::new(
                            102,
                            A11yRole::Label,
                            Rect::new(area.x + 2, area.y, 2, 1),
                        )
                        .with_name("Clipped"),
                    );
                });
                frame.set_cursor(Some((area.x + 1, area.y)));
            }
        }

        let renders = Rc::new(CounterCell::new(0));
        let cached = CachedWidget::new(InteractiveWidget {
            renders: renders.clone(),
        });
        let mut state = CachedWidgetState::new();
        let mut pool = GraphemePool::new();
        let area = Rect::new(3, 2, 4, 2);

        // 1. Render without hit_grid/a11y first, then enable both -> must invalidate & re-render.
        {
            let mut f0 = Frame::new(10, 6, &mut pool);
            cached.render(area, &mut f0, &mut state);
            assert_eq!(renders.get(), 1);
        }

        // 2. Cache miss with hit_grid + a11y enabled at translated origin (3, 2).
        {
            let mut builder = A11yTreeBuilder::new();
            let mut f1 = Frame::with_hit_grid(10, 6, &mut pool);
            f1.set_a11y(&mut builder);
            cached.render(area, &mut f1, &mut state);
            assert_eq!(renders.get(), 2, "enabling hit/a11y must invalidate cache");
            assert_eq!(
                f1.hit_test(3, 2),
                Some((HitId::new(77), HitRegion::Button, 42))
            );
            assert_eq!(f1.cursor_position, Some((4, 2)));
            f1.finish_a11y();
            let tree = builder.build();
            let save = tree.node(101).expect("Save node present on miss");
            assert_eq!(save.bounds, Rect::new(3, 2, 2, 1));
            assert_eq!(save.parent, Some(100));
        }

        // 3. Cache HIT on a fresh frame (must NOT re-render inner widget) still replays
        //    translated hits, a11y hierarchy, and cursor!
        {
            let mut builder = A11yTreeBuilder::new();
            let mut f2 = Frame::with_hit_grid(10, 6, &mut pool);
            f2.set_a11y(&mut builder);
            cached.render(area, &mut f2, &mut state);
            assert_eq!(
                renders.get(),
                2,
                "second render with same context must hit cache"
            );
            assert_eq!(
                f2.hit_test(3, 2),
                Some((HitId::new(77), HitRegion::Button, 42))
            );
            assert_eq!(
                f2.hit_test(5, 2),
                Some((HitId::new(78), HitRegion::Content, 99))
            );
            assert_eq!(f2.cursor_position, Some((4, 2)));
            f2.finish_a11y();
            let tree = builder.build();
            let panel = tree.node(100).expect("Panel node present on cache hit");
            assert_eq!(panel.bounds, area);
            assert_eq!(panel.children, vec![101, 102]);
            assert_eq!(tree.node(101).unwrap().bounds, Rect::new(3, 2, 2, 1));
        }

        // 4. Cache HIT under partial scissor (columns 3..5 only) clips out HitId 78 and node 102.
        {
            let mut builder = A11yTreeBuilder::new();
            let mut f3 = Frame::with_hit_grid(10, 6, &mut pool);
            f3.set_a11y(&mut builder);
            f3.buffer.push_scissor(Rect::new(3, 2, 2, 2));
            cached.render(area, &mut f3, &mut state);
            f3.buffer.pop_scissor();
            assert_eq!(renders.get(), 2, "scissored cache hit must still hit cache");
            assert_eq!(
                f3.hit_test(3, 2),
                Some((HitId::new(77), HitRegion::Button, 42))
            );
            assert_eq!(
                f3.hit_test(5, 2),
                None,
                "clipped-out hit cell must not register"
            );
            assert_eq!(f3.cursor_position, Some((4, 2)));
            f3.finish_a11y();
            let tree = builder.build();
            assert!(tree.node(101).is_some());
            assert!(
                tree.node(102).is_none(),
                "clipped-out a11y node must not leak through scissor"
            );
        }
    }

    #[test]
    fn cached_widget_replays_signals_remeasures_opacity_and_reports_size() {
        use ftui_a11y::node::{A11yNodeInfo, A11yRole};
        use ftui_render::cell::PackedRgba;
        use ftui_render::frame::{HitId, HitRegion, RemeasureRequest, WidgetSignal};

        struct SideChannelWidget {
            renders: Rc<CounterCell<u32>>,
        }

        impl Widget for SideChannelWidget {
            fn render(&self, area: Rect, frame: &mut Frame) {
                self.renders.set(self.renders.get() + 1);
                let mut cell = Cell::from_char('S');
                cell.fg = PackedRgba::rgb(200, 100, 50);
                cell.bg = PackedRgba::rgb(40, 80, 120);
                frame.buffer.set(area.x, area.y, cell);
                frame.register_hit(
                    Rect::new(area.x, area.y, 1, 1),
                    HitId::new(11),
                    HitRegion::Button,
                    7,
                );
                frame.push_a11y(
                    A11yNodeInfo::new(500, A11yRole::Button, Rect::new(area.x, area.y, 2, 1))
                        .with_name("Action"),
                );
                frame.register_widget_signal(WidgetSignal::new(901));
                frame.push_remeasure_request(RemeasureRequest {
                    widget_id: 901,
                    index: 3,
                    voi: 0.42,
                    cost: 0.1,
                    alpha: 2.0,
                    beta: 3.0,
                });
            }
        }

        let renders = Rc::new(CounterCell::new(0));
        let cached = CachedWidget::new(SideChannelWidget {
            renders: renders.clone(),
        });
        let mut state = CachedWidgetState::new();
        let mut pool = GraphemePool::new();

        // Render at (1, 1) with opacity 0.5
        let f1_cell = {
            let mut f1 = Frame::with_hit_grid(8, 5, &mut pool);
            let mut b1 = A11yTreeBuilder::new();
            f1.set_a11y(&mut b1);
            f1.buffer.push_opacity(0.5);
            cached.render(Rect::new(1, 1, 3, 2), &mut f1, &mut state);
            f1.buffer.pop_opacity();
            assert_eq!(renders.get(), 1);
            assert_eq!(f1.widget_signals().len(), 1);
            assert_eq!(f1.widget_signals()[0].widget_id, 901);
            assert_eq!(f1.remeasure_requests().len(), 1);
            assert_eq!(f1.remeasure_requests()[0].index, 3);
            f1.buffer.get(1, 1).copied()
        };

        // Compare cell color against direct uncached render at opacity 0.5 (no double-attenuation!).
        let direct_cell = {
            let mut f_direct = Frame::with_hit_grid(8, 5, &mut pool);
            f_direct.buffer.push_opacity(0.5);
            SideChannelWidget {
                renders: Rc::new(CounterCell::new(0)),
            }
            .render(Rect::new(1, 1, 3, 2), &mut f_direct);
            f_direct.buffer.pop_opacity();
            f_direct.buffer.get(1, 1).copied()
        };
        assert_eq!(
            f1_cell, direct_cell,
            "cached render under opacity must match direct render without double-attenuation"
        );

        // cache_size_bytes must exceed raw cell buffer size because hit_grid/a11y/signals/remeasures are included.
        let raw_cell_bytes = 6 * std::mem::size_of::<Cell>();
        assert!(
            state.cache_size_bytes() > raw_cell_bytes,
            "cache_size_bytes ({}) must account for side channels beyond cells ({})",
            state.cache_size_bytes(),
            raw_cell_bytes
        );

        // Translate to (4, 2) at same opacity 0.5 -> MUST be a cache HIT and translate hit/a11y + replay signals!
        {
            let mut f2 = Frame::with_hit_grid(8, 5, &mut pool);
            let mut b2 = A11yTreeBuilder::new();
            f2.set_a11y(&mut b2);
            f2.buffer.push_opacity(0.5);
            cached.render(Rect::new(4, 2, 3, 2), &mut f2, &mut state);
            f2.buffer.pop_opacity();
            assert_eq!(renders.get(), 1, "translated scroll render must hit cache");
            assert_eq!(f2.buffer.get(4, 2).copied(), direct_cell);
            assert_eq!(
                f2.hit_test(4, 2),
                Some((HitId::new(11), HitRegion::Button, 7))
            );
            assert_eq!(f2.widget_signals().len(), 1);
            assert_eq!(f2.remeasure_requests().len(), 1);
            f2.finish_a11y();
            let tree = b2.build();
            assert_eq!(tree.node(500).unwrap().bounds, Rect::new(4, 2, 2, 1));
        }

        // Change opacity to 1.0 -> MUST invalidate cache!
        let mut f3 = Frame::with_hit_grid(8, 5, &mut pool);
        let mut b3 = A11yTreeBuilder::new();
        f3.set_a11y(&mut b3);
        cached.render(Rect::new(4, 2, 3, 2), &mut f3, &mut state);
        assert_eq!(renders.get(), 2, "opacity change must invalidate cache");
        assert_eq!(
            f3.buffer.get(4, 2).unwrap().fg,
            PackedRgba::rgb(200, 100, 50)
        );
    }
}
