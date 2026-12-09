use super::BookDetailsWindow;
use crate::model::{Status, human_bytes};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
    },
    prelude::FluentBuilder,
    *,
};

impl BookDetailsWindow {
    pub(super) fn render_footer(&self, cx: &mut Context<Self>) -> Div {
        let colors = cx.theme().colors;
        let snap = &self.snapshot;
        let book = &snap.book;
        let is_active = snap.is_active;
        let any_active = snap.any_active;
        let engine_ready = snap.engine_ready;
        let book_id = book.id.clone();

        let id_export = book_id.clone();
        let id_reveal_out = book_id.clone();
        let id_retry = book_id.clone();
        let id_requeue = book_id.clone();
        let id_source = book_id.clone();
        let id_remove = book_id;

        let status_summary = if book.output_bytes > 0 {
            format!(
                "{} · {}",
                book.status.label(),
                human_bytes(book.output_bytes)
            )
        } else {
            book.status.label().to_owned()
        };

        div()
            .px_5()
            .py_3()
            .flex_shrink_0()
            .border_t_1()
            .border_color(colors.border)
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_x_3()
            .gap_y_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_shrink_0()
                    .child(
                        Icon::new(match book.status {
                            Status::Complete => I::CircleCheck,
                            Status::Failed => I::CircleAlert,
                            _ => I::Info,
                        })
                        .size_4()
                        .text_color(match book.status {
                            Status::Complete => colors.success,
                            Status::Failed => colors.warning,
                            _ => colors.muted_foreground,
                        }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.muted_foreground)
                            .child(status_summary),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .min_w_0()
                    .gap_1p5()
                    .when(book.output.is_some(), |row| {
                        row.child(
                            Button::new("book-win-export")
                                .outline()
                                .small()
                                .icon(I::Download)
                                .label("Export KFX…")
                                .tooltip("Export converted KFX and sidecars to a folder")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.flush_on_close(window, cx);
                                    let id = id_export.clone();
                                    let _ = this.parent.update(cx, |app, cx| {
                                        app.export_book_by_id(&id, window, cx);
                                    });
                                })),
                        )
                        .child(
                            Button::new("book-win-reveal-output")
                                .outline()
                                .small()
                                .icon(I::FolderOpen)
                                .label("Show output")
                                .tooltip("Show converted book in Finder")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let id = id_reveal_out.clone();
                                    let _ = this.parent.update(cx, |app, _| {
                                        app.reveal_book_output(&id);
                                    });
                                })),
                        )
                    })
                    .when(book.status == Status::Failed, |row| {
                        row.child(
                            Button::new("book-win-retry")
                                .primary()
                                .small()
                                .label("Retry")
                                .disabled(any_active || !engine_ready)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.flush_on_close(window, cx);
                                    let id = id_retry.clone();
                                    let _ = this.parent.update(cx, |app, cx| {
                                        app.retry_book(&id, cx);
                                    });
                                })),
                        )
                    })
                    .when(book.status == Status::Complete, |row| {
                        row.child(
                            Button::new("book-win-requeue")
                                .outline()
                                .small()
                                .label("Queue again")
                                .disabled(is_active)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let id = id_requeue.clone();
                                    let _ = this.parent.update(cx, |app, cx| {
                                        app.requeue_book(&id, window, cx);
                                    });
                                })),
                        )
                    })
                    .child(
                        Button::new("book-win-source")
                            .ghost()
                            .small()
                            .label("Show source")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let id = id_source.clone();
                                let _ = this.parent.update(cx, |app, _| {
                                    app.reveal_book_source(&id);
                                });
                            })),
                    )
                    .when(!book.status.active() && !is_active, |row| {
                        row.child(
                            Button::new("book-win-remove")
                                .ghost()
                                .small()
                                .icon(I::Trash)
                                .label("Remove")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.metadata_dirty = false;
                                    this.clear_resources(cx);
                                    let id = id_remove.clone();
                                    let _ = this.parent.update(cx, |app, cx| {
                                        app.remove_book(&id, cx);
                                    });
                                    this.notify_parent_closed(cx);
                                    window.remove_window();
                                })),
                        )
                    }),
            )
    }
}
