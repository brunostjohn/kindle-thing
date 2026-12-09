use super::{
    StickyScrollHandle, block_is_visible, clamp_scroll_y, compute_sticky_y, mixed_visible_range,
    page_step_for_viewport, reveal_item_scroll_y, scroll_handle_by, scroll_handle_page,
    scroll_handle_to_bottom, scroll_handle_to_top, uniform_visible_range,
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
