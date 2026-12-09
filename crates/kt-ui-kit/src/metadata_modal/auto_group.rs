use super::{
    AutoGroupToggleCallback, DeviceSeriesFormatCallback, ModalActionCallback, series_format_pills,
};
use crate::components::{MutedText, SegmentedGroup};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        scroll::Scrollbar,
    },
    prelude::FluentBuilder,
    *,
};
use kt_core::settings::SeriesTitleFormat;
use kt_device::auto_group::AutoGroupPlan;
use std::rc::Rc;

pub struct AutoGroupModalState {
    pub plan: Rc<AutoGroupPlan>,
    pub format: SeriesTitleFormat,
    pub preview_lines: Rc<Vec<String>>,
    pub selected_groups: usize,
    pub selected_books: usize,
    pub list_state: ListState,
}

impl AutoGroupModalState {
    pub fn new(plan: AutoGroupPlan, format: SeriesTitleFormat) -> Self {
        let count = plan.proposals.len();
        let mut state = Self {
            plan: Rc::new(plan),
            format,
            preview_lines: Rc::new(Vec::new()),
            selected_groups: 0,
            selected_books: 0,
            list_state: ListState::new(count, ListAlignment::Top, px(240.)),
        };
        state.rebuild_cache();
        state
    }

    pub fn replace_plan(&mut self, plan: AutoGroupPlan, format: SeriesTitleFormat) {
        self.list_state.reset(plan.proposals.len());
        self.plan = Rc::new(plan);
        self.format = format;
        self.rebuild_cache();
    }

    pub fn toggle_group(&mut self, group_ix: usize) -> bool {
        let plan = Rc::make_mut(&mut self.plan);
        let Some(prop) = plan.proposals.get_mut(group_ix) else {
            return false;
        };
        prop.enabled = !prop.enabled;
        let members = prop.members.len();
        if prop.enabled {
            self.selected_groups += 1;
            self.selected_books += members;
        } else {
            self.selected_groups = self.selected_groups.saturating_sub(1);
            self.selected_books = self.selected_books.saturating_sub(members);
        }
        true
    }

    fn rebuild_cache(&mut self) {
        let mut selected_groups = 0usize;
        let mut selected_books = 0usize;
        let mut lines = Vec::with_capacity(self.plan.proposals.len());
        for prop in &self.plan.proposals {
            if prop.enabled {
                selected_groups += 1;
                selected_books += prop.members.len();
            }
            let preview_items: String = prop
                .members
                .iter()
                .take(6)
                .map(|m| {
                    if m.proposed_index.is_empty() {
                        m.current_title.clone()
                    } else {
                        format!("#{} {}", m.proposed_index, m.proposed_display_title)
                    }
                })
                .collect::<Vec<_>>()
                .join(" · ");
            let line = if prop.members.len() > 6 {
                format!("{preview_items} (+{} more)", prop.members.len() - 6)
            } else {
                preview_items
            };
            lines.push(line);
        }
        self.selected_groups = selected_groups;
        self.selected_books = selected_books;
        self.preview_lines = Rc::new(lines);
    }
}

pub struct AutoGroupModalCallbacks {
    pub on_close: ModalActionCallback,
    pub on_toggle_group: AutoGroupToggleCallback,
    pub on_set_format: DeviceSeriesFormatCallback,
    pub on_apply: ModalActionCallback,
}

pub fn render_auto_group_modal(
    state: &AutoGroupModalState,
    callbacks: AutoGroupModalCallbacks,
    cx: &mut App,
) -> AnyElement {
    let colors = cx.theme().colors;
    let selected_groups = state.selected_groups;
    let selected_books = state.selected_books;
    let can_apply = selected_books > 0;

    let on_close_backdrop = callbacks.on_close.clone();
    let on_close_header = callbacks.on_close.clone();
    let on_close_cancel = callbacks.on_close;
    let on_apply = callbacks.on_apply;

    let format_pills = series_format_pills(
        "auto-group-sfmt",
        state.format,
        colors,
        callbacks.on_set_format,
    );

    let mut skipped_parts: Vec<String> = Vec::new();
    if state.plan.already_grouped > 0 {
        skipped_parts.push(format!("{} already grouped", state.plan.already_grouped));
    }
    if state.plan.skipped_non_kfx > 0 {
        skipped_parts.push(format!("{} non-KFX", state.plan.skipped_non_kfx));
    }
    if state.plan.skipped_drm > 0 {
        skipped_parts.push(format!("{} DRM", state.plan.skipped_drm));
    }
    let skipped_summary = if skipped_parts.is_empty() {
        String::new()
    } else {
        format!("Untouched: {}", skipped_parts.join(" · "))
    };

    let body: AnyElement = if state.plan.proposals.is_empty() {
        div()
            .p_5()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.foreground)
                    .child("No ungrouped multi-volume KFX series detected."),
            )
            .child(MutedText::new(if skipped_summary.is_empty() {
                "Connect your Kindle with 2 or more DRM-free KFX books from the same series."
                    .to_owned()
            } else {
                skipped_summary.clone()
            }))
            .into_any_element()
    } else {
        let plan_rc = state.plan.clone();
        let preview_lines = state.preview_lines.clone();
        let on_toggle_group = callbacks.on_toggle_group;
        let total_props = plan_rc.proposals.len();

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                div()
                    .px_4()
                    .pt_3p5()
                    .pb_3()
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(colors.border)
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.muted_foreground)
                            .child("Kindle library grouping format"),
                    )
                    .child(SegmentedGroup::new(format_pills).wrap())
                    .child(MutedText::new(state.format.description()))
                    .when(!skipped_summary.is_empty(), |col| {
                        col.child(
                            div()
                                .pt_0p5()
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .child(skipped_summary),
                        )
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .overflow_hidden()
                    .child(
                        list(state.list_state.clone(), move |ix, _, _| {
                            let Some(prop) = plan_rc.proposals.get(ix) else {
                                return div().into_any_element();
                            };
                            let cb = on_toggle_group.clone();
                            let preview_line = preview_lines.get(ix).cloned().unwrap_or_default();
                            div()
                                .w_full()
                                .px_4()
                                .when(ix == 0, |el| el.pt_3())
                                .pb(if ix + 1 == total_props {
                                    px(14.)
                                } else {
                                    px(10.)
                                })
                                .child(
                                    div()
                                        .id(("auto-group-prop", ix))
                                        .w_full()
                                        .rounded_lg()
                                        .border_1()
                                        .border_color(if prop.enabled {
                                            colors.ring.opacity(0.45)
                                        } else {
                                            colors.border
                                        })
                                        .bg(if prop.enabled {
                                            colors.secondary.opacity(0.6)
                                        } else {
                                            colors.background
                                        })
                                        .p_3()
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(colors.secondary))
                                        .on_click(move |_, window, cx| cb(ix, window, cx))
                                        .flex()
                                        .items_start()
                                        .gap_2p5()
                                        .child(
                                            Icon::new(if prop.enabled {
                                                I::SquareCheck
                                            } else {
                                                I::Square
                                            })
                                            .size_4()
                                            .mt(px(2.))
                                            .text_color(if prop.enabled {
                                                colors.foreground
                                            } else {
                                                colors.muted_foreground
                                            }),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .flex()
                                                .flex_col()
                                                .gap_1()
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .justify_between()
                                                        .gap_2()
                                                        .child(
                                                            div()
                                                                .text_sm()
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(colors.foreground)
                                                                .truncate()
                                                                .child(prop.series_name.clone()),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_shrink_0()
                                                                .px_2()
                                                                .py_0p5()
                                                                .rounded_sm()
                                                                .bg(colors.background)
                                                                .border_1()
                                                                .border_color(colors.border)
                                                                .text_xs()
                                                                .text_color(colors.muted_foreground)
                                                                .child(format!(
                                                                    "{} books",
                                                                    prop.members.len()
                                                                )),
                                                        ),
                                                )
                                                .when(!prop.author.is_empty(), |col| {
                                                    col.child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(colors.muted_foreground)
                                                            .truncate()
                                                            .child(prop.author.clone()),
                                                    )
                                                })
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(colors.muted_foreground)
                                                        .child(preview_line),
                                                ),
                                        ),
                                )
                                .into_any_element()
                        })
                        .size_full(),
                    )
                    .child(
                        div().absolute().inset_0().child(
                            Scrollbar::vertical(&state.list_state)
                                .id("auto-group-modal-scrollbar")
                                .viewport_from_layout(),
                        ),
                    ),
            )
            .into_any_element()
    };

    div()
        .id("auto-group-modal-backdrop")
        .absolute()
        .inset_0()
        .bg(colors.background.opacity(0.68))
        .flex()
        .items_center()
        .justify_center()
        .p_6()
        .on_click(move |_, window, cx| on_close_backdrop(window, cx))
        .child(
            div()
                .id("auto-group-modal-card")
                .w(px(620.))
                .max_h(px(620.))
                .rounded_xl()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .shadow_xl()
                .overflow_hidden()
                .flex()
                .flex_col()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .px_4()
                        .py_3p5()
                        .border_b_1()
                        .border_color(colors.border)
                        .flex()
                        .items_start()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_base()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(colors.foreground)
                                        .child("Auto-Group Series on Kindle"),
                                )
                                .child(MutedText::new(
                                    "Detects ungrouped series across DRM-free KFX books and patches series metadata in-place without losing reading progress.",
                                )),
                        )
                        .child(
                            Button::new("auto-group-modal-close")
                                .ghost()
                                .small()
                                .icon(I::X)
                                .tooltip("Close")
                                .on_click(move |_, window, cx| on_close_header(window, cx)),
                        ),
                )
                .child(body)
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .border_t_1()
                        .border_color(colors.border)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .truncate()
                                .child(if selected_books > 0 {
                                    format!(
                                        "{selected_groups} series · {selected_books} KFX {} will be patched in-place.",
                                        if selected_books == 1 { "book" } else { "books" },
                                    )
                                } else {
                                    "Select one or more series to group on your Kindle.".to_owned()
                                }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Button::new("auto-group-modal-cancel")
                                        .outline()
                                        .small()
                                        .label("Cancel")
                                        .on_click(move |_, window, cx| on_close_cancel(window, cx)),
                                )
                                .child(
                                    Button::new("auto-group-modal-apply")
                                        .primary()
                                        .small()
                                        .icon(I::Check)
                                        .label(if selected_books > 0 {
                                            format!("Apply ({selected_books})")
                                        } else {
                                            "Apply".to_owned()
                                        })
                                        .disabled(!can_apply)
                                        .on_click(move |_, window, cx| on_apply(window, cx)),
                                ),
                        ),
                ),
        )
        .into_any_element()
}
