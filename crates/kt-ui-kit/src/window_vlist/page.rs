use gpui_kit::{component::scroll::Scrollbar, *};
use std::{ops::Range, rc::Rc};

use super::StickyScrollHandle;

pub(super) type RenderItemsFn =
    Box<dyn for<'a> Fn(Range<usize>, &'a mut Window, &'a mut App) -> Vec<AnyElement>>;
pub(super) type RenderBlockFn =
    Box<dyn for<'a> Fn(usize, &'a mut Window, &'a mut App) -> AnyElement>;

pub(super) struct StickyFade {
    pub(super) color: Hsla,
    pub(super) height: Pixels,
    pub(super) inset_x: Pixels,
}

pub(super) struct BeforeBlocks {
    pub(super) layout_key: u64,
    pub(super) count: usize,
    pub(super) gap: Pixels,
    pub(super) margin_bottom: Pixels,
    pub(super) render: RenderBlockFn,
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
    pub(super) id: ElementId,
    pub(super) base: Stateful<Div>,
    pub(super) scroll_handle: StickyScrollHandle,
    pub(super) max_width: Pixels,
    pub(super) pad_x: Pixels,
    pub(super) pad_top: Pixels,
    pub(super) pad_bottom: Pixels,
    pub(super) before: Option<AnyElement>,
    pub(super) before_blocks: Option<BeforeBlocks>,
    pub(super) sticky: Option<AnyElement>,
    pub(super) sticky_fade: Option<StickyFade>,
    pub(super) after: Option<AnyElement>,
    /// Per-item height class: `0` = standard row, `1` = tall/active row.
    pub(super) item_kinds: Rc<Vec<u8>>,
    pub(super) render_items: RenderItemsFn,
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

pub(super) struct StickyVirtualPageInner(pub(super) StickyVirtualPage);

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
    pub(super) before: Vec<AnyElement>,
    pub(super) before_mask: ContentMask<Pixels>,
    pub(super) items: Vec<AnyElement>,
    pub(super) after: Option<AnyElement>,
    pub(super) list_mask: ContentMask<Pixels>,
    pub(super) sticky: Option<AnyElement>,
    pub(super) fade_overlay: Option<(Bounds<Pixels>, Hsla)>,
}
