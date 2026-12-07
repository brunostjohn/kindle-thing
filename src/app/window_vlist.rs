use gpui_kit::{component::scroll::Scrollbar, *};
use std::{cell::Cell, ops::Range, rc::Rc};

/// Compute the next clamped vertical scroll offset (`y <= 0`, `y >= -max_y`).
pub(crate) fn clamp_scroll_y(current_y: Pixels, delta_y: Pixels, max_y: Pixels) -> Pixels {
    let max_y = max_y.max(px(0.));
    (current_y + delta_y).clamp(-max_y, px(0.))
}

/// Compute a comfortable single-page scroll step for a viewport of height `viewport_h`.
pub(crate) fn page_step_for_viewport(viewport_h: Pixels) -> Pixels {
    if viewport_h > px(0.) {
        (viewport_h * 0.85).max(px(120.))
    } else {
        px(420.)
    }
}

/// Compute the target vertical scroll offset needed to keep an item spanning
/// `[abs_top, abs_top + item_h]` visible inside `[sticky_h, viewport_h]`.
pub(crate) fn reveal_item_scroll_y(
    current_y: Pixels,
    abs_top: Pixels,
    item_h: Pixels,
    sticky_h: Pixels,
    viewport_h: Pixels,
) -> Pixels {
    let abs_bottom = abs_top + item_h;
    let visible_top = -current_y + sticky_h;
    let visible_bottom = -current_y + viewport_h;
    if abs_top < visible_top {
        -(abs_top - sticky_h).max(px(0.))
    } else if abs_bottom > visible_bottom {
        -(abs_bottom - viewport_h).max(px(0.))
    } else {
        current_y
    }
}

/// Scroll a standard GPUI [`ScrollHandle`] vertically by `delta_y` (negative = scroll down,
/// positive = scroll up), clamped to `[-max_offset.y, 0]`.
pub fn scroll_handle_by(handle: &ScrollHandle, delta_y: Pixels) {
    let max_y = handle.max_offset().y;
    let current = handle.offset();
    let next_y = clamp_scroll_y(current.y, delta_y, max_y);
    handle.set_offset(point(current.x, next_y));
}

/// Scroll a [`ScrollHandle`] by one viewport page (`down = true` scrolls down, `false` up).
pub fn scroll_handle_page(handle: &ScrollHandle, down: bool) {
    let step = page_step_for_viewport(handle.bounds().size.height);
    scroll_handle_by(handle, if down { -step } else { step });
}

/// Scroll a [`ScrollHandle`] to the very top (`y = 0`).
pub fn scroll_handle_to_top(handle: &ScrollHandle) {
    let current = handle.offset();
    handle.set_offset(point(current.x, px(0.)));
}

/// Scroll a [`ScrollHandle`] to the very bottom (`y = -max_offset.y`).
pub fn scroll_handle_to_bottom(handle: &ScrollHandle) {
    let max_y = handle.max_offset().y.max(px(0.));
    let current = handle.offset();
    handle.set_offset(point(current.x, -max_y));
    handle.scroll_to_bottom();
}

/// Scroll handle for [`StickyVirtualPage`] supporting seamless `scroll_to_list_top()`,
/// keyboard paging, and automatic scroll-into-view when moving row selection.
#[derive(Clone)]
pub struct StickyScrollHandle {
    handle: ScrollHandle,
    snap_to_list_top: Rc<Cell<bool>>,
    pending_reveal_item: Rc<Cell<Option<usize>>>,
}

impl StickyScrollHandle {
    pub fn new() -> Self {
        Self {
            handle: ScrollHandle::new(),
            snap_to_list_top: Rc::new(Cell::new(false)),
            pending_reveal_item: Rc::new(Cell::new(None)),
        }
    }

    pub fn scroll_to_top(&self) {
        self.snap_to_list_top.set(false);
        self.pending_reveal_item.set(None);
        scroll_handle_to_top(&self.handle);
    }

    pub fn scroll_to_bottom(&self) {
        self.snap_to_list_top.set(false);
        self.pending_reveal_item.set(None);
        scroll_handle_to_bottom(&self.handle);
    }

    pub fn scroll_by(&self, delta_y: Pixels) {
        self.snap_to_list_top.set(false);
        self.pending_reveal_item.set(None);
        scroll_handle_by(&self.handle, delta_y);
    }

    pub fn scroll_page(&self, down: bool) {
        self.snap_to_list_top.set(false);
        self.pending_reveal_item.set(None);
        scroll_handle_page(&self.handle, down);
    }

    /// Ensure the virtualized list row at `item_index` is visible inside the viewport
    /// (below the sticky header bar) on the next prepaint pass.
    pub fn scroll_to_item(&self, item_index: usize) {
        self.snap_to_list_top.set(false);
        self.pending_reveal_item.set(Some(item_index));
    }

    /// If currently scrolled into the virtualized list, snap back to the first item right
    /// below the sticky search bar without jumping above `before` sections.
    pub fn scroll_to_list_top(&self) {
        self.pending_reveal_item.set(None);
        self.snap_to_list_top.set(true);
    }
}

type RenderItemsFn =
    Box<dyn for<'a> Fn(Range<usize>, &'a mut Window, &'a mut App) -> Vec<AnyElement>>;
type RenderBlockFn = Box<dyn for<'a> Fn(usize, &'a mut Window, &'a mut App) -> AnyElement>;

struct StickyFade {
    color: Hsla,
    height: Pixels,
    inset_x: Pixels,
}

struct BeforeBlocks {
    layout_key: u64,
    count: usize,
    gap: Pixels,
    margin_bottom: Pixels,
    render: RenderBlockFn,
}

/// Full-window vertical virtualizer with lazy viewport-culled `before` blocks, a CSS-style
/// `position: sticky` header bar (scoped to the virtualized list section), and cached
/// auto-measured row & block heights (zero hardcoded pixel guesses and zero per-frame
/// redundant measurement).
///
/// The scroll surface fills the entire pane (including horizontal margins outside `max_width`)
/// so trackpad/wheel scrolling works anywhere in the window, while `before`, `sticky`,
/// visible virtualized rows, and `after` are centered inside `max_width`.
pub struct StickyVirtualPage {
    id: ElementId,
    base: Stateful<Div>,
    scroll_handle: StickyScrollHandle,
    max_width: Pixels,
    pad_x: Pixels,
    pad_top: Pixels,
    pad_bottom: Pixels,
    before: Option<AnyElement>,
    before_blocks: Option<BeforeBlocks>,
    sticky: Option<AnyElement>,
    sticky_fade: Option<StickyFade>,
    after: Option<AnyElement>,
    /// Per-item height class: `0` = standard row, `1` = tall/active row.
    item_kinds: Rc<Vec<u8>>,
    render_items: RenderItemsFn,
}

pub fn sticky_virtual_page<R, V>(
    view: Entity<V>,
    id: impl Into<ElementId>,
    scroll_handle: &StickyScrollHandle,
    item_kinds: Rc<Vec<u8>>,
    render_fn: impl 'static + Fn(&mut V, Range<usize>, &mut Window, &mut Context<V>) -> Vec<R>,
) -> StickyVirtualPage
where
    R: IntoElement,
    V: Render,
{
    let id: ElementId = id.into();
    let render_items = move |visible_range: Range<usize>, window: &mut Window, cx: &mut App| {
        view.update(cx, |this, cx| {
            render_fn(this, visible_range, window, cx)
                .into_iter()
                .map(|el| el.into_any_element())
                .collect()
        })
    };

    StickyVirtualPage {
        id: id.clone(),
        base: div()
            .id(id)
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&scroll_handle.handle),
        scroll_handle: scroll_handle.clone(),
        max_width: px(860.),
        pad_x: px(24.),
        pad_top: px(20.),
        pad_bottom: px(24.),
        before: None,
        before_blocks: None,
        sticky: None,
        sticky_fade: None,
        after: None,
        item_kinds,
        render_items: Box::new(render_items),
    }
}

impl StickyVirtualPage {
    pub fn max_width(mut self, width: Pixels) -> Self {
        self.max_width = width;
        self
    }

    pub fn pad_x(mut self, pad: Pixels) -> Self {
        self.pad_x = pad;
        self
    }

    pub fn pad_top(mut self, pad: Pixels) -> Self {
        self.pad_top = pad;
        self
    }

    pub fn pad_bottom(mut self, pad: Pixels) -> Self {
        self.pad_bottom = pad;
        self
    }

    #[allow(dead_code)]
    pub fn before(mut self, el: impl IntoElement) -> Self {
        self.before = Some(el.into_any_element());
        self
    }

    /// Lazy viewport-culled vertical stack of header/section blocks rendered above `sticky`.
    /// Block heights are measured once per `(col_w, rem_size, layout_key)` and cached; off-screen
    /// blocks are skipped entirely during render, layout, prepaint, and paint.
    pub fn before_blocks<R, V>(
        mut self,
        view: Entity<V>,
        layout_key: u64,
        count: usize,
        gap: Pixels,
        margin_bottom: Pixels,
        render_fn: impl 'static + Fn(&mut V, usize, &mut Window, &mut Context<V>) -> R,
    ) -> Self
    where
        R: IntoElement,
        V: Render,
    {
        let render = move |ix: usize, window: &mut Window, cx: &mut App| {
            view.update(cx, |this, cx| {
                render_fn(this, ix, window, cx).into_any_element()
            })
        };
        self.before_blocks = Some(BeforeBlocks {
            layout_key,
            count,
            gap,
            margin_bottom,
            render: Box::new(render),
        });
        self
    }

    pub fn sticky(mut self, el: impl IntoElement) -> Self {
        self.sticky = Some(el.into_any_element());
        self
    }

    /// Paint a smooth top-to-bottom fade gradient directly below the sticky bar whenever
    /// list rows have scrolled underneath it. Does not affect layout or intercept clicks.
    pub fn sticky_fade(mut self, color: Hsla, height: Pixels, inset_x: Pixels) -> Self {
        self.sticky_fade = Some(StickyFade {
            color,
            height,
            inset_x,
        });
        self
    }

    pub fn after(mut self, el: impl IntoElement) -> Self {
        self.after = Some(el.into_any_element());
        self
    }
}

struct StickyVirtualPageInner(StickyVirtualPage);

impl IntoElement for StickyVirtualPageInner {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl IntoElement for StickyVirtualPage {
    type Element = Stateful<Div>;

    fn into_element(self) -> Self::Element {
        let id = self.id.clone();
        let scroll_handle = self.scroll_handle.handle.clone();
        div()
            .id((id.clone(), "viewport"))
            .relative()
            .size_full()
            .overflow_hidden()
            .child(StickyVirtualPageInner(self))
            .child(
                div().absolute().inset_0().child(
                    Scrollbar::vertical(&scroll_handle)
                        .id((id, "scrollbar"))
                        .viewport_from_layout(),
                ),
            )
    }
}

pub struct StickyVirtualFrameState {
    before: Vec<AnyElement>,
    before_mask: ContentMask<Pixels>,
    items: Vec<AnyElement>,
    after: Option<AnyElement>,
    list_mask: ContentMask<Pixels>,
    sticky: Option<AnyElement>,
    fade_overlay: Option<(Bounds<Pixels>, Hsla)>,
}

#[derive(Default, Clone)]
struct MixedLayoutCache {
    kinds: Rc<Vec<u8>>,
    normal_h: Pixels,
    tall_h: Pixels,
    origins: Rc<[Pixels]>,
    sizes: Rc<[Pixels]>,
    total_h: Pixels,
}

impl MixedLayoutCache {
    fn ensure(&mut self, kinds: &Rc<Vec<u8>>, normal_h: Pixels, tall_h: Pixels) -> bool {
        if Rc::ptr_eq(&self.kinds, kinds)
            && self.normal_h == normal_h
            && self.tall_h == tall_h
            && self.origins.len() == kinds.len()
        {
            return false;
        }
        let mut origins = Vec::with_capacity(kinds.len());
        let mut sizes = Vec::with_capacity(kinds.len());
        let mut y = px(0.);
        for &kind in kinds.iter() {
            let h = if kind == 1 { tall_h } else { normal_h };
            origins.push(y);
            sizes.push(h);
            y += h;
        }
        self.kinds = kinds.clone();
        self.normal_h = normal_h;
        self.tall_h = tall_h;
        self.origins = origins.into();
        self.sizes = sizes.into();
        self.total_h = y;
        true
    }
}

#[derive(Default, Clone)]
struct StickyVirtualCache {
    col_w: Pixels,
    rem_size: Pixels,
    normal_h: Option<Pixels>,
    tall_h: Option<Pixels>,
    before_layout_key: u64,
    before_gap: Pixels,
    before_margin_bottom: Pixels,
    before_origins: Rc<[Pixels]>,
    before_heights: Rc<[Pixels]>,
    before_total_h: Pixels,
    before_valid: bool,
    mixed: MixedLayoutCache,
}

/// Compute CSS `position: sticky; top: 0` viewport Y offset for a header scoped between
/// `natural_vp_y` (bottom of `before`) and `section_bottom_vp_y` (bottom of the list).
pub(crate) fn compute_sticky_y(
    natural_vp_y: Pixels,
    section_bottom_vp_y: Pixels,
    sticky_h: Pixels,
) -> Pixels {
    natural_vp_y.max(px(0.)).min(section_bottom_vp_y - sticky_h)
}

/// Returns true if a block spanning `[top, top + height]` intersects the viewport `[0, vp_h]`
/// (with `overscan` px margin above and below).
pub(crate) fn block_is_visible(
    top: Pixels,
    height: Pixels,
    vp_h: Pixels,
    overscan: Pixels,
) -> bool {
    top + height > -overscan && top < vp_h + overscan
}

/// O(1) visible range calculation for uniform-height rows with 1-row overscan on each side.
pub(crate) fn uniform_visible_range(
    count: usize,
    item_h: Pixels,
    vp_start: Pixels,
    vp_end: Pixels,
) -> Range<usize> {
    if count == 0 || item_h <= px(0.) || vp_end <= px(0.) {
        return 0..0;
    }
    let h = f32::from(item_h);
    let start_f = (f32::from(vp_start) / h).floor();
    let end_f = (f32::from(vp_end) / h).ceil();
    let first = (start_f.max(0.0) as usize).saturating_sub(1).min(count);
    let last = ((end_f.max(0.0) as usize) + 1).min(count);
    first..last.max(first)
}

/// O(log N) visible range calculation for variable-height rows with 1-row overscan on each side.
pub(crate) fn mixed_visible_range(
    origins: &[Pixels],
    sizes: &[Pixels],
    vp_start: Pixels,
    vp_end: Pixels,
) -> Range<usize> {
    let count = origins.len();
    if count == 0 || vp_end <= px(0.) {
        return 0..0;
    }
    let ends_before = |edge: Pixels| {
        let mut lo = 0;
        let mut hi = count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if origins[mid] + sizes[mid] <= edge {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    };
    let first = ends_before(vp_start).saturating_sub(1);
    let past_end = ends_before(vp_end);
    let last = (past_end + 2).min(count);
    first..last.max(first)
}

impl Element for StickyVirtualPageInner {
    type RequestLayoutState = StickyVirtualFrameState;
    type PrepaintState = Option<Hitbox>;

    fn id(&self) -> Option<ElementId> {
        Some(self.0.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let layout_id = self.0.base.interactivity().request_layout(
            global_id,
            inspector_id,
            window,
            cx,
            |style, window, cx| window.request_layout(style, None, cx),
        );
        (
            layout_id,
            StickyVirtualFrameState {
                before: Vec::new(),
                before_mask: ContentMask {
                    bounds: Bounds::default(),
                },
                items: Vec::new(),
                after: None,
                list_mask: ContentMask {
                    bounds: Bounds::default(),
                },
                sticky: None,
                fade_overlay: None,
            },
        )
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let this = &mut self.0;
        let col_w = (bounds.size.width - this.pad_x * 2.0)
            .max(px(0.))
            .min(this.max_width);
        let col_x = bounds.origin.x + (bounds.size.width - col_w) * 0.5;
        let rem_size = window.rem_size();
        let available_col = size(AvailableSpace::Definite(col_w), AvailableSpace::MinContent);
        let state_id = global_id.unwrap();

        let mut cache =
            window.with_element_state(state_id, |state: Option<StickyVirtualCache>, _| {
                let c = state.unwrap_or_default();
                (c.clone(), c)
            });
        let mut cache_dirty = false;
        if cache.col_w != col_w || cache.rem_size != rem_size {
            cache.col_w = col_w;
            cache.rem_size = rem_size;
            cache.normal_h = None;
            cache.tall_h = None;
            cache.before_valid = false;
            cache_dirty = true;
        }

        // Measure lazy `before_blocks` ONCE per `(col_w, rem_size, layout_key)` and retain any
        // freshly measured elements so visible blocks are never rendered twice on that frame.
        let mut premeasured_blocks: Vec<Option<AnyElement>> = Vec::new();
        let mut before_single = this.before.take();
        let before_h = if let Some(ref blocks) = this.before_blocks {
            let needs_measure = !cache.before_valid
                || cache.before_heights.len() != blocks.count
                || cache.before_layout_key != blocks.layout_key
                || cache.before_gap != blocks.gap
                || cache.before_margin_bottom != blocks.margin_bottom;
            if needs_measure {
                let mut origins = Vec::with_capacity(blocks.count);
                let mut heights = Vec::with_capacity(blocks.count);
                premeasured_blocks.reserve(blocks.count);
                let mut y = px(0.);
                for ix in 0..blocks.count {
                    let mut el = (blocks.render)(ix, window, cx);
                    let h = el.layout_as_root(available_col, window, cx).height;
                    origins.push(y);
                    heights.push(h);
                    premeasured_blocks.push(Some(el));
                    y += h;
                    if ix + 1 < blocks.count {
                        y += blocks.gap;
                    }
                }
                if blocks.count > 0 {
                    y += blocks.margin_bottom;
                }
                cache.before_origins = origins.into();
                cache.before_heights = heights.into();
                cache.before_total_h = y;
                cache.before_layout_key = blocks.layout_key;
                cache.before_gap = blocks.gap;
                cache.before_margin_bottom = blocks.margin_bottom;
                cache.before_valid = true;
                cache_dirty = true;
            }
            cache.before_total_h
        } else {
            match before_single.as_mut() {
                Some(el) => el.layout_as_root(available_col, window, cx).height,
                None => px(0.),
            }
        };

        let mut sticky = this.sticky.take();
        let sticky_h = match sticky.as_mut() {
            Some(el) => el.layout_as_root(available_col, window, cx).height,
            None => px(0.),
        };

        let mut after = this.after.take();
        let after_h = match after.as_mut() {
            Some(el) => el.layout_as_root(available_col, window, cx).height,
            None => px(0.),
        };

        let item_count = this.item_kinds.len();
        let first_normal = this.item_kinds.iter().position(|&k| k == 0);
        let first_tall = this.item_kinds.iter().position(|&k| k == 1);

        let mut premeasured_normal: Option<(usize, AnyElement)> = None;
        let normal_h = if let Some(ix) = first_normal {
            if let Some(h) = cache.normal_h {
                h
            } else if let Some(mut el) = (this.render_items)(ix..ix + 1, window, cx)
                .into_iter()
                .next()
            {
                let h = el.layout_as_root(available_col, window, cx).height;
                cache.normal_h = Some(h);
                cache_dirty = true;
                premeasured_normal = Some((ix, el));
                h
            } else {
                px(0.)
            }
        } else {
            px(0.)
        };

        let mut premeasured_tall: Option<(usize, AnyElement)> = None;
        let tall_h = if let Some(ix) = first_tall {
            if let Some(h) = cache.tall_h {
                h
            } else if let Some(mut el) = (this.render_items)(ix..ix + 1, window, cx)
                .into_iter()
                .next()
            {
                let h = el.layout_as_root(available_col, window, cx).height;
                cache.tall_h = Some(h);
                cache_dirty = true;
                premeasured_tall = Some((ix, el));
                h
            } else {
                normal_h
            }
        } else {
            normal_h
        };

        let uniform_h = if first_tall.is_none() {
            Some(normal_h)
        } else if first_normal.is_none() {
            Some(tall_h)
        } else {
            None
        };

        if uniform_h.is_none()
            && item_count > 0
            && cache.mixed.ensure(&this.item_kinds, normal_h, tall_h)
        {
            cache_dirty = true;
        }

        if cache_dirty {
            let next_cache = cache.clone();
            window.with_element_state(state_id, |_: Option<StickyVirtualCache>, _| {
                ((), next_cache)
            });
        }

        let list_total_h = if let Some(h) = uniform_h {
            h * (item_count as f32)
        } else if item_count > 0 {
            cache.mixed.total_h
        } else {
            px(0.)
        };

        let total_content_h =
            this.pad_top + before_h + sticky_h + list_total_h + after_h + this.pad_bottom;
        let content_size = size(bounds.size.width, total_content_h);

        let min_scroll_y = (bounds.size.height - total_content_h).min(px(0.));
        let raw_offset = this.scroll_handle.handle.offset();
        let mut target_y = raw_offset.y;
        if this.scroll_handle.snap_to_list_top.take() {
            let list_top_y = -(this.pad_top + before_h);
            if target_y < list_top_y {
                target_y = list_top_y;
            }
        }
        if let Some(reveal_ix) = this.scroll_handle.pending_reveal_item.take()
            && reveal_ix < item_count
        {
            let (item_top, item_h) = if let Some(h) = uniform_h {
                (h * (reveal_ix as f32), h)
            } else {
                (cache.mixed.origins[reveal_ix], cache.mixed.sizes[reveal_ix])
            };
            let list_origin = this.pad_top + before_h + sticky_h;
            target_y = reveal_item_scroll_y(
                target_y,
                list_origin + item_top,
                item_h,
                sticky_h,
                bounds.size.height,
            );
        }
        let scroll_offset = point(px(0.), target_y.clamp(min_scroll_y, px(0.)));
        if scroll_offset != raw_offset {
            this.scroll_handle.handle.set_offset(scroll_offset);
        }

        this.base.interactivity().prepaint(
            global_id,
            inspector_id,
            bounds,
            content_size,
            window,
            cx,
            |_style, gpui_scroll_offset, hitbox, window, cx| {
                let vp_h = bounds.size.height;
                let block_overscan = px(32.);
                let scroll_y = gpui_scroll_offset.y;
                let y_before = this.pad_top + scroll_y;
                let y_sticky_natural = this.pad_top + before_h + scroll_y;
                let y_list_start = this.pad_top + before_h + sticky_h + scroll_y;
                let y_after = this.pad_top + before_h + sticky_h + list_total_h + scroll_y;
                let y_sticky = compute_sticky_y(y_sticky_natural, y_after, sticky_h);

                let content_mask = ContentMask { bounds };
                let (before_mask, list_mask) = if sticky.is_some() {
                    let sticky_top =
                        (bounds.origin.y + y_sticky).clamp(bounds.origin.y, bounds.bottom());
                    let sticky_bottom = (bounds.origin.y + y_sticky + sticky_h)
                        .clamp(bounds.origin.y, bounds.bottom());
                    (
                        ContentMask {
                            bounds: Bounds::from_corners(
                                bounds.origin,
                                point(bounds.right(), sticky_top),
                            ),
                        },
                        ContentMask {
                            bounds: Bounds::from_corners(
                                point(bounds.origin.x, sticky_bottom),
                                bounds.bottom_right(),
                            ),
                        },
                    )
                } else {
                    (content_mask, content_mask)
                };
                layout.before_mask = before_mask;
                layout.list_mask = list_mask;

                // Clip `before` above the sticky bar and `items`/`after` below it so rows
                // scrolled behind the sticky bar never capture clicks/hovers or bleed visually,
                // WITHOUT needing `.occlude()` (which blocks scroll wheel over the sticky bar).
                window.with_content_mask(Some(before_mask), |window| {
                    if let Some(ref blocks) = this.before_blocks {
                        for ix in 0..blocks.count {
                            let b_top = y_before + cache.before_origins[ix];
                            let b_h = cache.before_heights[ix];
                            if !block_is_visible(b_top, b_h, vp_h, block_overscan) {
                                continue;
                            }
                            let mut el = if let Some(slot) = premeasured_blocks.get_mut(ix)
                                && let Some(measured) = slot.take()
                            {
                                measured
                            } else {
                                let mut built = (blocks.render)(ix, window, cx);
                                built.layout_as_root(available_col, window, cx);
                                built
                            };
                            el.prepaint_at(point(col_x, bounds.origin.y + b_top), window, cx);
                            layout.before.push(el);
                        }
                    } else if let Some(mut el) = before_single
                        && block_is_visible(y_before, before_h, vp_h, block_overscan)
                    {
                        el.prepaint_at(point(col_x, bounds.origin.y + y_before), window, cx);
                        layout.before.push(el);
                    }
                });

                window.with_content_mask(Some(list_mask), |window| {
                    if item_count > 0 {
                        let list_vp_start = px(0.) - y_list_start;
                        let list_vp_end = vp_h - y_list_start;
                        let visible_range = if let Some(h) = uniform_h {
                            uniform_visible_range(item_count, h, list_vp_start, list_vp_end)
                        } else {
                            mixed_visible_range(
                                &cache.mixed.origins,
                                &cache.mixed.sizes,
                                list_vp_start,
                                list_vp_end,
                            )
                        };

                        if !visible_range.is_empty() {
                            let rendered = (this.render_items)(visible_range.clone(), window, cx);
                            for (mut item, ix) in rendered.into_iter().zip(visible_range) {
                                let item_y = if let Some(h) = uniform_h {
                                    h * (ix as f32)
                                } else {
                                    cache.mixed.origins[ix]
                                };
                                let mut item = if premeasured_normal
                                    .as_ref()
                                    .is_some_and(|(m_ix, _)| *m_ix == ix)
                                {
                                    premeasured_normal.take().unwrap().1
                                } else if premeasured_tall
                                    .as_ref()
                                    .is_some_and(|(m_ix, _)| *m_ix == ix)
                                {
                                    premeasured_tall.take().unwrap().1
                                } else {
                                    item.layout_as_root(available_col, window, cx);
                                    item
                                };
                                item.prepaint_at(
                                    point(col_x, bounds.origin.y + y_list_start + item_y),
                                    window,
                                    cx,
                                );
                                layout.items.push(item);
                            }
                        }
                    }

                    if let Some(mut el) = after
                        && block_is_visible(y_after, after_h, vp_h, block_overscan)
                    {
                        el.prepaint_at(point(col_x, bounds.origin.y + y_after), window, cx);
                        layout.after = Some(el);
                    }
                });

                window.with_content_mask(Some(content_mask), |window| {
                    // Prepaint sticky bar LAST so its hitboxes win over rows scrolled behind it.
                    if let Some(mut el) = sticky {
                        el.prepaint_at(point(col_x, bounds.origin.y + y_sticky), window, cx);
                        layout.sticky = Some(el);
                        if let Some(ref fade) = this.sticky_fade
                            && item_count > 0
                        {
                            let scrolled_under = (y_sticky - y_sticky_natural).max(px(0.));
                            let list_remaining = (y_after - (y_sticky + sticky_h)).max(px(0.));
                            let fade_h =
                                (scrolled_under * 2.0).min(fade.height).min(list_remaining);
                            if fade_h > px(0.5) {
                                let fade_left = (col_x + fade.inset_x).max(bounds.origin.x);
                                let fade_right = (col_x + col_w - fade.inset_x).min(bounds.right());
                                let fade_w = (fade_right - fade_left).max(px(0.));
                                let fade_bounds = Bounds {
                                    origin: point(fade_left, bounds.origin.y + y_sticky + sticky_h),
                                    size: size(fade_w, fade_h),
                                };
                                layout.fade_overlay = Some((fade_bounds, fade.color));
                            }
                        }
                    }
                });

                hitbox
            },
        )
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.0.base.interactivity().paint(
            global_id,
            inspector_id,
            bounds,
            hitbox.as_ref(),
            window,
            cx,
            |_, window, cx| {
                window.with_content_mask(Some(layout.before_mask), |window| {
                    for el in &mut layout.before {
                        el.paint(window, cx);
                    }
                });
                window.with_content_mask(Some(layout.list_mask), |window| {
                    for item in &mut layout.items {
                        item.paint(window, cx);
                    }
                    if let Some(el) = &mut layout.after {
                        el.paint(window, cx);
                    }
                });
                // Paint sticky bar LAST so it always renders cleanly above scrolling rows,
                // followed by the smooth fade-out gradient right beneath it.
                if let Some(el) = &mut layout.sticky {
                    el.paint(window, cx);
                }
                if let Some((fade_bounds, top_color)) = layout.fade_overlay {
                    let bottom_color = top_color.opacity(0.0);
                    window.with_content_mask(Some(ContentMask { bounds }), |window| {
                        window.paint_quad(fill(
                            fade_bounds,
                            linear_gradient(
                                180.0,
                                linear_color_stop(top_color, 0.0),
                                linear_color_stop(bottom_color, 1.0),
                            ),
                        ));
                    });
                }
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        StickyScrollHandle, block_is_visible, clamp_scroll_y, compute_sticky_y,
        mixed_visible_range, page_step_for_viewport, reveal_item_scroll_y, scroll_handle_by,
        scroll_handle_page, scroll_handle_to_bottom, scroll_handle_to_top, uniform_visible_range,
    };
    use gpui_kit::{ScrollHandle, px};

    #[test]
    fn sticky_bar_scrolls_sticks_and_unsticks_cleanly() {
        let sticky_h = px(52.);
        // Before reaching top: follows natural position
        assert_eq!(compute_sticky_y(px(180.), px(2200.), sticky_h), px(180.));
        // Scrolled into list: sticks at 0
        assert_eq!(compute_sticky_y(px(-300.), px(1720.), sticky_h), px(0.));
        // Approaching bottom of list into `after`: pushes smoothly up
        assert_eq!(compute_sticky_y(px(-2000.), px(20.), sticky_h), px(-32.));
        // Empty list: stays at natural position
        assert_eq!(compute_sticky_y(px(120.), px(172.), sticky_h), px(120.));
    }

    #[test]
    fn uniform_and_mixed_visible_ranges_cover_viewport_with_overscan() {
        assert_eq!(
            uniform_visible_range(1000, px(100.), px(550.), px(1050.)),
            4..12
        );
        assert_eq!(
            uniform_visible_range(1000, px(100.), px(-200.), px(-10.)),
            0..0
        );

        let origins = vec![px(0.), px(100.), px(220.), px(320.), px(420.)];
        let sizes = vec![px(100.), px(120.), px(100.), px(100.), px(100.)];
        assert_eq!(
            mixed_visible_range(&origins, &sizes, px(150.), px(350.)),
            0..5
        );
    }

    #[test]
    fn before_blocks_cull_completely_offscreen_sections() {
        let vp_h = px(700.);
        let overscan = px(32.);
        // Completely above viewport
        assert!(!block_is_visible(px(-400.), px(300.), vp_h, overscan));
        // Just inside top overscan
        assert!(block_is_visible(px(-310.), px(300.), vp_h, overscan));
        // Inside viewport
        assert!(block_is_visible(px(100.), px(200.), vp_h, overscan));
        // Completely below viewport
        assert!(!block_is_visible(px(750.), px(200.), vp_h, overscan));
    }

    #[test]
    fn scroll_clamping_paging_and_item_reveal_work_across_bounds() {
        // Clamps within [-max_y, 0] and handles zero/negative max_y cleanly.
        assert_eq!(clamp_scroll_y(px(0.), px(-250.), px(600.)), px(-250.));
        assert_eq!(clamp_scroll_y(px(-500.), px(-250.), px(600.)), px(-600.));
        assert_eq!(clamp_scroll_y(px(-100.), px(250.), px(600.)), px(0.));
        assert_eq!(clamp_scroll_y(px(0.), px(-100.), px(0.)), px(0.));
        assert_eq!(clamp_scroll_y(px(0.), px(-100.), px(-20.)), px(0.));

        // Page step scales with viewport height with sensible floor & unmeasured fallback.
        assert_eq!(page_step_for_viewport(px(0.)), px(420.));
        assert_eq!(page_step_for_viewport(px(100.)), px(120.));
        assert_eq!(page_step_for_viewport(px(600.)), px(510.));

        // Sticky-aware item reveal keeps target row cleanly below sticky bar & above bottom.
        let sticky_h = px(52.);
        let vp_h = px(600.);
        // Already visible: unchanged.
        assert_eq!(
            reveal_item_scroll_y(px(0.), px(272.), px(70.), sticky_h, vp_h),
            px(0.)
        );
        // Below viewport bottom: scrolls down just enough to reveal bottom edge.
        assert_eq!(
            reveal_item_scroll_y(px(0.), px(622.), px(70.), sticky_h, vp_h),
            px(-92.)
        );
        // Above sticky header: scrolls up so item sits right below sticky header.
        assert_eq!(
            reveal_item_scroll_y(px(-400.), px(412.), px(70.), sticky_h, vp_h),
            px(-360.)
        );

        // Fresh unmounted handles clamp safely to 0 without panicking.
        let handle = ScrollHandle::new();
        scroll_handle_by(&handle, px(-120.));
        assert_eq!(handle.offset().y, px(0.));
        scroll_handle_page(&handle, true);
        assert_eq!(handle.offset().y, px(0.));
        scroll_handle_to_bottom(&handle);
        scroll_handle_to_top(&handle);
        assert_eq!(handle.offset().y, px(0.));

        let sticky = StickyScrollHandle::new();
        sticky.scroll_to_item(4);
        assert_eq!(sticky.pending_reveal_item.get(), Some(4));
        sticky.scroll_page(true);
        assert_eq!(sticky.pending_reveal_item.get(), None);
        sticky.scroll_to_list_top();
        assert!(sticky.snap_to_list_top.get());
        sticky.scroll_to_bottom();
        assert!(!sticky.snap_to_list_top.get());
    }
}
