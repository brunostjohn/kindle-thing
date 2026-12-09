use gpui_kit::*;
use std::{cell::Cell, rc::Rc};

/// Compute the next clamped vertical scroll offset (`y <= 0`, `y >= -max_y`).
pub fn clamp_scroll_y(current_y: Pixels, delta_y: Pixels, max_y: Pixels) -> Pixels {
    let max_y = max_y.max(px(0.));
    (current_y + delta_y).clamp(-max_y, px(0.))
}

/// Compute a comfortable single-page scroll step for a viewport of height `viewport_h`.
pub fn page_step_for_viewport(viewport_h: Pixels) -> Pixels {
    if viewport_h > px(0.) {
        (viewport_h * 0.85).max(px(120.))
    } else {
        px(420.)
    }
}

/// Compute the target vertical scroll offset needed to keep an item spanning
/// `[abs_top, abs_top + item_h]` visible inside `[sticky_h, viewport_h]`.
pub fn reveal_item_scroll_y(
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

/// Scroll handle for [`super::StickyVirtualPage`] supporting seamless `scroll_to_list_top()`,
/// keyboard paging, and automatic scroll-into-view when moving row selection.
#[derive(Clone)]
pub struct StickyScrollHandle {
    pub(super) handle: ScrollHandle,
    pub(super) snap_to_list_top: Rc<Cell<bool>>,
    pub(super) pending_reveal_item: Rc<Cell<Option<usize>>>,
}

impl Default for StickyScrollHandle {
    fn default() -> Self {
        Self::new()
    }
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
