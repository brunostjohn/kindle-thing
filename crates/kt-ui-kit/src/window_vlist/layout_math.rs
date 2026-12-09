use gpui_kit::*;
use std::{ops::Range, rc::Rc};

#[derive(Default, Clone)]
pub(super) struct MixedLayoutCache {
    pub(super) kinds: Rc<Vec<u8>>,
    pub(super) normal_h: Pixels,
    pub(super) tall_h: Pixels,
    pub(super) origins: Rc<[Pixels]>,
    pub(super) sizes: Rc<[Pixels]>,
    pub(super) total_h: Pixels,
}

impl MixedLayoutCache {
    pub(super) fn ensure(&mut self, kinds: &Rc<Vec<u8>>, normal_h: Pixels, tall_h: Pixels) -> bool {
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
pub(super) struct StickyVirtualCache {
    pub(super) col_w: Pixels,
    pub(super) rem_size: Pixels,
    pub(super) normal_h: Option<Pixels>,
    pub(super) tall_h: Option<Pixels>,
    pub(super) kinds_checked: Rc<Vec<u8>>,
    pub(super) first_normal: Option<usize>,
    pub(super) first_tall: Option<usize>,
    pub(super) before_layout_key: u64,
    pub(super) before_gap: Pixels,
    pub(super) before_margin_bottom: Pixels,
    pub(super) before_origins: Rc<[Pixels]>,
    pub(super) before_heights: Rc<[Pixels]>,
    pub(super) before_total_h: Pixels,
    pub(super) before_valid: bool,
    pub(super) mixed: MixedLayoutCache,
}

impl StickyVirtualCache {
    /// Cache `(first_normal, first_tall)` keyed by `Rc::ptr_eq` on `item_kinds` so steady-state
    /// 120fps scroll/hover frames do an O(1) pointer compare instead of scanning the full list.
    pub(super) fn ensure_kind_endpoints(
        &mut self,
        kinds: &Rc<Vec<u8>>,
    ) -> (Option<usize>, Option<usize>, bool) {
        if Rc::ptr_eq(&self.kinds_checked, kinds) {
            return (self.first_normal, self.first_tall, false);
        }
        let mut first_normal = None;
        let mut first_tall = None;
        for (ix, &k) in kinds.iter().enumerate() {
            if k == 0 && first_normal.is_none() {
                first_normal = Some(ix);
            } else if k == 1 && first_tall.is_none() {
                first_tall = Some(ix);
            }
            if first_normal.is_some() && first_tall.is_some() {
                break;
            }
        }
        self.kinds_checked = kinds.clone();
        self.first_normal = first_normal;
        self.first_tall = first_tall;
        (first_normal, first_tall, true)
    }
}

/// Compute CSS `position: sticky; top: 0` viewport Y offset for a header scoped between
/// `natural_vp_y` (bottom of `before`) and `section_bottom_vp_y` (bottom of the list).
pub fn compute_sticky_y(
    natural_vp_y: Pixels,
    section_bottom_vp_y: Pixels,
    sticky_h: Pixels,
) -> Pixels {
    natural_vp_y.max(px(0.)).min(section_bottom_vp_y - sticky_h)
}

/// Returns true if a block spanning `[top, top + height]` intersects the viewport `[0, vp_h]`
/// (with `overscan` px margin above and below).
pub fn block_is_visible(top: Pixels, height: Pixels, vp_h: Pixels, overscan: Pixels) -> bool {
    top + height > -overscan && top < vp_h + overscan
}

/// O(1) visible range calculation for uniform-height rows with 1-row overscan on each side.
pub fn uniform_visible_range(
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
pub fn mixed_visible_range(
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
