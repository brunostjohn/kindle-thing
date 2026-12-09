use gpui_kit::*;

use super::{
    layout_math::{
        StickyVirtualCache, block_is_visible, compute_sticky_y, mixed_visible_range,
        uniform_visible_range,
    },
    page::{StickyVirtualFrameState, StickyVirtualPageInner},
    scroll::reveal_item_scroll_y,
};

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
        let (first_normal, first_tall, endpoints_changed) =
            cache.ensure_kind_endpoints(&this.item_kinds);
        if endpoints_changed {
            cache_dirty = true;
        }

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
