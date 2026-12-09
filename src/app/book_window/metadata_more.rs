use super::{BookDetailsWindow, extra_metadata_count, truncate_message};
use crate::app::components::format_language_display;
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, Textarea},
        select::Select,
    },
    prelude::FluentBuilder,
    *,
};

impl BookDetailsWindow {
    pub(super) fn render_more_metadata_section(&self, editable: bool, cx: &Context<Self>) -> Div {
        let colors = cx.theme().colors;
        let book = &self.snapshot.book;
        let extra_count = extra_metadata_count(book);
        let can_autofill = !book.title.trim().is_empty() || !book.author.trim().is_empty();
        let tags_display = book.tags.join(", ");

        let field_label = |text: &'static str| {
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(colors.muted_foreground)
                .child(text)
        };

        let readonly_value = |value: &str| {
            div().text_sm().child(if value.is_empty() {
                "—".to_owned()
            } else {
                value.to_owned()
            })
        };

        let more_meta_summary = if extra_count > 0 {
            format!("{extra_count} set")
        } else {
            "Description, publisher, tags, sorting".to_owned()
        };

        div()
            .border_t_1()
            .border_color(colors.border)
            .flex()
            .flex_col()
            .child(
                div()
                    .id("book-win-more-meta-toggle")
                    .px_4()
                    .py_2p5()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .cursor_pointer()
                    .hover(move |s| s.bg(colors.secondary_hover))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.more_meta_open = !this.more_meta_open;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Icon::new(if self.more_meta_open {
                                    I::ChevronDown
                                } else {
                                    I::ChevronRight
                                })
                                .size_3p5()
                                .text_color(colors.muted_foreground),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("More metadata"),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .child(more_meta_summary),
                    ),
            )
            .when(self.more_meta_open, |sec| {
                sec.child(
                    div()
                        .px_4()
                        .pb_4()
                        .pt_1()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(field_label("Description / Synopsis"))
                                .child(if editable {
                                    Textarea::new(&self.description_textarea)
                                        .h(px(92.))
                                        .w_full()
                                        .bordered(true)
                                        .aria_label("Description")
                                        .into_any_element()
                                } else {
                                    div()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(colors.border)
                                        .bg(colors.secondary)
                                        .p_2p5()
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .child(if book.description.trim().is_empty() {
                                            "—".to_owned()
                                        } else {
                                            truncate_message(book.description.trim(), 480)
                                        })
                                        .into_any_element()
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_3()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(field_label("Publisher"))
                                        .child(if editable {
                                            Input::new(&self.publisher_input).into_any_element()
                                        } else {
                                            readonly_value(&book.publisher).into_any_element()
                                        }),
                                )
                                .child(
                                    div()
                                        .w(px(148.))
                                        .flex_shrink_0()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(field_label("Published"))
                                        .child(if editable {
                                            Input::new(&self.pub_date_input).into_any_element()
                                        } else {
                                            readonly_value(&book.pub_date).into_any_element()
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_3()
                                .child(
                                    div()
                                        .w(px(195.))
                                        .flex_shrink_0()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(field_label("Language"))
                                        .child(if editable {
                                            Select::new(&self.language_select)
                                                .cleanable(true)
                                                .placeholder("Select language…")
                                                .search_placeholder("Search language…")
                                                .menu_width(px(260.))
                                                .accessibility_label("Language")
                                                .into_any_element()
                                        } else {
                                            let formatted = format_language_display(&book.language);
                                            readonly_value(&formatted).into_any_element()
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(field_label("Tags"))
                                        .child(if editable {
                                            Input::new(&self.tags_input).into_any_element()
                                        } else {
                                            readonly_value(&tags_display).into_any_element()
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1p5()
                                .child(
                                    div()
                                        .flex()
                                        .gap_3()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .flex()
                                                .flex_col()
                                                .gap_1()
                                                .child(field_label("Sort Title"))
                                                .child(if editable {
                                                    Input::new(&self.sort_title_input)
                                                        .into_any_element()
                                                } else {
                                                    readonly_value(&book.sort_title)
                                                        .into_any_element()
                                                }),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .flex()
                                                .flex_col()
                                                .gap_1()
                                                .child(field_label("Author Sort"))
                                                .child(if editable {
                                                    Input::new(&self.author_sort_input)
                                                        .into_any_element()
                                                } else {
                                                    readonly_value(&book.author_sort)
                                                        .into_any_element()
                                                }),
                                        ),
                                )
                                .when(editable, |col| {
                                    col.child(
                                        div().flex().justify_end().child(
                                            Button::new("book-win-autofill-sorts")
                                                .ghost()
                                                .small()
                                                .label("Auto-fill sorts")
                                                .tooltip(
                                                    "Generate sort title and author sort from Title and Author",
                                                )
                                                .disabled(!can_autofill)
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.auto_fill_sorts(window, cx);
                                                })),
                                        ),
                                    )
                                }),
                        ),
                )
            })
    }
}
