use gpui_kit::*;
use std::{cell::Cell, ops::Range, rc::Rc};

/// Scroll handle for [`StickyVirtualPage`] supporting seamless `scroll_to_list_top()`
/// (keeps the sticky search bar pinned without jumping above `before` sections).
#[derive(Clone)]
pub struct StickyScrollHandle {
    handle: ScrollHandle,
    snap_to_list_top: Rc<Cell<bool>>,
}

impl StickyScrollHandle {
    pub fn new() -> Self {
        Self {
            handle: ScrollHandle::new(),
            snap_to_list_top: Rc::new(Cell::new(false)),
        }
    }

    pub fn scroll_to_top(&self) {
        self.snap_to_list_top.set(false);
        self.handle.set_offset(point(px(0.), px(0.)));
    }

    /// If currently scrolled into the virtualized list, snap back to the first item right
    /// below the sticky search bar without jumping above `before` sections.
    pub fn scroll_to_list_top(&self) {
        self.snap_to_list_top.set(true);
    }
}

type RenderItemsFn =
    Box<dyn for<'a> Fn(Range<usize>, &'a mut Window, &'a mut App) -> Vec<AnyElement>>;

struct StickyFade {
    color: Hsla,
    height: Pixels,
    inset_x: Pixels,
}

/// Full-window vertical virtualizer with dynamic `before`/`after` sections, a CSS-style
/// `position: sticky` header bar (scoped to the virtualized list section), and exact
/// auto-measured row heights (zero hardcoded pixel guesses and zero clipped corners).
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

    pub fn before(mut self, el: impl IntoElement) -> Self {
        self.before = Some(el.into_any_element());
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

impl IntoElement for StickyVirtualPage {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

pub struct StickyVirtualFrameState {
    before: Option<AnyElement>,
    items: Vec<AnyElement>,
    after: Option<AnyElement>,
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
    fn ensure(&mut self, kinds: &Rc<Vec<u8>>, normal_h: Pixels, tall_h: Pixels) {
        if Rc::ptr_eq(&self.kinds, kinds)
            && self.normal_h == normal_h
            && self.tall_h == tall_h
            && self.origins.len() == kinds.len()
        {
            return;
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
    }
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

impl Element for StickyVirtualPage {
    type RequestLayoutState = StickyVirtualFrameState;
    type PrepaintState = Option<Hitbox>;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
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
        let layout_id = self.base.interactivity().request_layout(
            global_id,
            inspector_id,
            window,
            cx,
            |style, window, cx| window.request_layout(style, None, cx),
        );
        (
            layout_id,
            StickyVirtualFrameState {
                before: None,
                items: Vec::new(),
                after: None,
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
        let col_w = (bounds.size.width - self.pad_x * 2.0)
            .max(px(0.))
            .min(self.max_width);
        let col_x = bounds.origin.x + (bounds.size.width - col_w) * 0.5;
        let available_col = size(AvailableSpace::Definite(col_w), AvailableSpace::MinContent);

        let mut before = self.before.take();
        let before_h = match before.as_mut() {
            Some(el) => el.layout_as_root(available_col, window, cx).height,
            None => px(0.),
        };

        let mut sticky = self.sticky.take();
        let sticky_h = match sticky.as_mut() {
            Some(el) => el.layout_as_root(available_col, window, cx).height,
            None => px(0.),
        };

        let mut after = self.after.take();
        let after_h = match after.as_mut() {
            Some(el) => el.layout_as_root(available_col, window, cx).height,
            None => px(0.),
        };

        let item_count = self.item_kinds.len();
        let first_normal = self.item_kinds.iter().position(|&k| k == 0);
        let first_tall = self.item_kinds.iter().position(|&k| k == 1);

        let normal_h = if let Some(ix) = first_normal {
            (self.render_items)(ix..ix + 1, window, cx)
                .into_iter()
                .next()
                .map(|mut el| el.layout_as_root(available_col, window, cx).height)
                .unwrap_or(px(0.))
        } else {
            px(0.)
        };

        let tall_h = if let Some(ix) = first_tall {
            (self.render_items)(ix..ix + 1, window, cx)
                .into_iter()
                .next()
                .map(|mut el| el.layout_as_root(available_col, window, cx).height)
                .unwrap_or(normal_h)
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

        let mixed_cache = if uniform_h.is_none() && item_count > 0 {
            Some(window.with_element_state(
                global_id.unwrap(),
                |state: Option<MixedLayoutCache>, _| {
                    let mut cache = state.unwrap_or_default();
                    cache.ensure(&self.item_kinds, normal_h, tall_h);
                    (cache.clone(), cache)
                },
            ))
        } else {
            None
        };

        let list_total_h = if let Some(h) = uniform_h {
            h * (item_count as f32)
        } else if let Some(ref cache) = mixed_cache {
            cache.total_h
        } else {
            px(0.)
        };

        let total_content_h =
            self.pad_top + before_h + sticky_h + list_total_h + after_h + self.pad_bottom;
        let content_size = size(bounds.size.width, total_content_h);

        let min_scroll_y = (bounds.size.height - total_content_h).min(px(0.));
        let raw_offset = self.scroll_handle.handle.offset();
        let mut target_y = raw_offset.y;
        if self.scroll_handle.snap_to_list_top.take() {
            let list_top_y = -(self.pad_top + before_h);
            if target_y < list_top_y {
                target_y = list_top_y;
            }
        }
        let scroll_offset = point(px(0.), target_y.clamp(min_scroll_y, px(0.)));
        if scroll_offset != raw_offset {
            self.scroll_handle.handle.set_offset(scroll_offset);
        }

        self.base.interactivity().prepaint(
            global_id,
            inspector_id,
            bounds,
            content_size,
            window,
            cx,
            |_style, _, hitbox, window, cx| {
                let y_before = self.pad_top + scroll_offset.y;
                let y_sticky_natural = self.pad_top + before_h + scroll_offset.y;
                let y_list_start = self.pad_top + before_h + sticky_h + scroll_offset.y;
                let y_after = self.pad_top + before_h + sticky_h + list_total_h + scroll_offset.y;
                let y_sticky = compute_sticky_y(y_sticky_natural, y_after, sticky_h);

                let content_mask = ContentMask { bounds };
                window.with_content_mask(Some(content_mask), |window| {
                    if let Some(mut el) = before {
                        el.prepaint_at(point(col_x, bounds.origin.y + y_before), window, cx);
                        layout.before = Some(el);
                    }

                    if item_count > 0 {
                        let list_vp_start = px(0.) - y_list_start;
                        let list_vp_end = bounds.size.height - y_list_start;
                        let visible_range = if let Some(h) = uniform_h {
                            uniform_visible_range(item_count, h, list_vp_start, list_vp_end)
                        } else if let Some(ref cache) = mixed_cache {
                            mixed_visible_range(
                                &cache.origins,
                                &cache.sizes,
                                list_vp_start,
                                list_vp_end,
                            )
                        } else {
                            0..0
                        };

                        if !visible_range.is_empty() {
                            let rendered = (self.render_items)(visible_range.clone(), window, cx);
                            for (mut item, ix) in rendered.into_iter().zip(visible_range) {
                                let item_y = if let Some(h) = uniform_h {
                                    h * (ix as f32)
                                } else if let Some(ref cache) = mixed_cache {
                                    cache.origins[ix]
                                } else {
                                    px(0.)
                                };
                                item.layout_as_root(available_col, window, cx);
                                item.prepaint_at(
                                    point(col_x, bounds.origin.y + y_list_start + item_y),
                                    window,
                                    cx,
                                );
                                layout.items.push(item);
                            }
                        }
                    }

                    if let Some(mut el) = after {
                        el.prepaint_at(point(col_x, bounds.origin.y + y_after), window, cx);
                        layout.after = Some(el);
                    }

                    // Prepaint sticky bar LAST so its hitboxes win over rows scrolled behind it.
                    if let Some(mut el) = sticky {
                        el.prepaint_at(point(col_x, bounds.origin.y + y_sticky), window, cx);
                        layout.sticky = Some(el);
                        if let Some(ref fade) = self.sticky_fade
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
        self.base.interactivity().paint(
            global_id,
            inspector_id,
            bounds,
            hitbox.as_ref(),
            window,
            cx,
            |_, window, cx| {
                if let Some(el) = &mut layout.before {
                    el.paint(window, cx);
                }
                for item in &mut layout.items {
                    item.paint(window, cx);
                }
                if let Some(el) = &mut layout.after {
                    el.paint(window, cx);
                }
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
    use super::{compute_sticky_y, mixed_visible_range, uniform_visible_range};
    use gpui_kit::px;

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
}
