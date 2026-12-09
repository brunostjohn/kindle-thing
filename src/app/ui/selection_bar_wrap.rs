use super::super::*;
use super::CONTENT_MAX_W;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder;
use std::time::Duration;

impl KindleThing {
    pub(super) fn wrap_page_with_bottom_selection_bar(
        &mut self,
        page: impl IntoElement,
        live_snapshot: Option<SelectionBarSnapshot>,
        bar_id: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let reduce_motion = cx.reduce_motion();

        // Sync animation state machine per `bar_id` (resets immediately on view change so a
        // previous screen's exiting bar never ghosts onto a newly navigated screen).
        if self.selection_bar_anim.bar_id != Some(bar_id) {
            self.selection_bar_anim.bar_id = Some(bar_id);
            self.selection_bar_anim.closing = false;
            if let Some(snap) = live_snapshot {
                self.selection_bar_anim.open = true;
                self.selection_bar_anim.anim_gen = self.selection_bar_anim.anim_gen.wrapping_add(1);
                self.selection_bar_anim.snapshot = Some(snap);
            } else {
                self.selection_bar_anim.open = false;
                self.selection_bar_anim.snapshot = None;
            }
        } else if let Some(snap) = live_snapshot {
            if !self.selection_bar_anim.open || self.selection_bar_anim.closing {
                self.selection_bar_anim.open = true;
                self.selection_bar_anim.closing = false;
                self.selection_bar_anim.anim_gen = self.selection_bar_anim.anim_gen.wrapping_add(1);
            }
            self.selection_bar_anim.snapshot = Some(snap);
        } else if self.selection_bar_anim.open && !self.selection_bar_anim.closing {
            if reduce_motion {
                self.selection_bar_anim.open = false;
                self.selection_bar_anim.closing = false;
                self.selection_bar_anim.snapshot = None;
            } else {
                self.selection_bar_anim.open = false;
                self.selection_bar_anim.closing = true;
                self.selection_bar_anim.anim_gen = self.selection_bar_anim.anim_gen.wrapping_add(1);
                let exit_gen = self.selection_bar_anim.anim_gen;
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(SELECTION_BAR_EXIT_UNMOUNT_MS))
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        if this.selection_bar_anim.closing
                            && this.selection_bar_anim.anim_gen == exit_gen
                        {
                            this.selection_bar_anim.closing = false;
                            this.selection_bar_anim.snapshot = None;
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
        }

        let closing = self.selection_bar_anim.closing;
        let anim_gen = self.selection_bar_anim.anim_gen;
        let bar_content = if self.selection_bar_anim.open || closing {
            self.selection_bar_anim
                .snapshot
                .clone()
                .map(|snap| self.render_selection_bar_content(&snap, closing, cx))
        } else {
            None
        };

        div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(page)
            .when_some(bar_content, |root, bar_el| {
                let dur_ms = if reduce_motion {
                    1
                } else if closing {
                    SELECTION_BAR_EXIT_MS
                } else {
                    SELECTION_BAR_ENTER_MS
                };
                root.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_4()
                        .px_6()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .id(bar_id)
                                .w_full()
                                .max_w(px(CONTENT_MAX_W))
                                .rounded_xl()
                                .border_1()
                                .border_color(colors.ring)
                                .bg(colors.secondary)
                                .shadow_lg()
                                .px_3()
                                .py_2()
                                .when(!closing, |el| {
                                    el.occlude().on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                })
                                .child(bar_el)
                                .with_animation(
                                    (bar_id, anim_gen),
                                    Animation::new(Duration::from_millis(dur_ms)).with_easing(
                                        |t| {
                                            let inv = 1.0 - t.clamp(0.0, 1.0);
                                            1.0 - inv * inv * inv
                                        },
                                    ),
                                    move |el, delta| {
                                        let t = delta.clamp(0.0, 1.0);
                                        if closing {
                                            el.mb(px(-14.0 * t)).opacity(1.0 - t)
                                        } else {
                                            el.mb(px(-14.0 * (1.0 - t))).opacity(t)
                                        }
                                    },
                                ),
                        ),
                )
            })
            .into_any_element()
    }
}
