use super::super::actions::*;
use super::super::*;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    assets::IconName as I,
    component::{native_menu::NativeMenu, *},
};

impl KindleThing {
    pub(super) fn book_row_title_line(
        &self,
        book: &Book,
        book_ix: usize,
        completed: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = cx.theme().colors;
        let kindle_match = if completed {
            None
        } else {
            self.book_on_kindle.get(book_ix).and_then(Option::as_ref)
        };
        let is_replaces_on_kindle = !completed && book.device_origin_path.is_some();
        let is_duplicate = !completed
            && self
                .book_is_duplicate
                .get(book_ix)
                .copied()
                .unwrap_or(false);
        let can_toggle_upgrade =
            book.editable() && self.active.as_deref() != Some(book.id.as_str());
        let series_badge =
            crate::engine::metadata::format_series_badge(&book.series, &book.series_index);
        let override_count = book.overrides.count();
        let is_trimmed =
            book.kind == "comic" && (book.trim_leading_pages > 0 || book.trim_trailing_pages > 0);
        let is_pdf = book_is_pdf(book);
        let pdf_editable =
            is_pdf && book.editable() && self.active.as_deref() != Some(book.id.as_str());
        let effective_pdf_mode = is_pdf.then(|| book.effective_pdf_mode(&self.settings));
        let pdf_is_auto = book.overrides.pdf_mode.is_none() && book.overrides.pdf_reflow.is_none();
        let pdf_is_replica = book.overrides.pdf_mode == Some(PdfMode::PrintReplica)
            || (book.overrides.pdf_mode.is_none() && book.overrides.pdf_reflow == Some(false));
        let pdf_is_reflow = book.overrides.pdf_mode == Some(PdfMode::Reflow)
            || (book.overrides.pdf_mode.is_none() && book.overrides.pdf_reflow == Some(true));
        let pdf_is_comic = book.overrides.pdf_mode == Some(PdfMode::Comic);

        div()
            .h(px(20.))
            .flex()
            .items_center()
            .gap_1p5()
            .min_w_0()
            .child(
                div()
                    .min_w_0()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .truncate()
                    .child(book.title.clone()),
            )
            .when_some(series_badge, |row, badge| {
                row.child(
                    div()
                        .flex_shrink_0()
                        .max_w(px(220.))
                        .h(px(18.))
                        .px_1p5()
                        .rounded_sm()
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.secondary)
                        .flex()
                        .items_center()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.muted_foreground)
                        .child(div().min_w_0().truncate().child(badge)),
                )
            })
            .when(is_replaces_on_kindle, |row| {
                row.child(
                    div()
                        .id(("replace-kindle-pill", book_ix))
                        .flex_shrink_0()
                        .h(px(18.))
                        .px_1p5()
                        .rounded_sm()
                        .bg(colors.primary.opacity(0.16))
                        .border_1()
                        .border_color(colors.primary.opacity(0.35))
                        .flex()
                        .items_center()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.primary)
                        .when(can_toggle_upgrade, |el| {
                            el.cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        let Some((id, cur_path)) = this
                                            .books
                                            .get(book_ix)
                                            .map(|b| (b.id.clone(), b.device_origin_path.clone()))
                                        else {
                                            return;
                                        };
                                        this.toggle_book_upgrade_replace(&id, cur_path, cx);
                                    }),
                                )
                                .on_click(|_, _, cx| cx.stop_propagation())
                        })
                        .child("Replaces on Kindle"),
                )
            })
            .when(!is_replaces_on_kindle, |row| {
                row.when_some(kindle_match, |row, km| {
                    if km.is_upgradeable_to_kfx() {
                        row.child(
                            div()
                                .id(("upgrade-kindle-pill", book_ix))
                                .flex_shrink_0()
                                .h(px(18.))
                                .px_1p5()
                                .rounded_sm()
                                .bg(colors.primary.opacity(0.14))
                                .border_1()
                                .border_color(colors.primary.opacity(0.3))
                                .flex()
                                .items_center()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(colors.primary)
                                .when(can_toggle_upgrade, |el| {
                                    el.cursor_pointer()
                                        .hover(move |s| s.bg(colors.primary.opacity(0.24)))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                let Some(id) =
                                                    this.books.get(book_ix).map(|b| b.id.clone())
                                                else {
                                                    return;
                                                };
                                                let target_path = this
                                                    .book_on_kindle
                                                    .get(book_ix)
                                                    .and_then(Option::as_ref)
                                                    .map(|m| m.documents_path.clone());
                                                if target_path.is_some() {
                                                    this.toggle_book_upgrade_replace(
                                                        &id,
                                                        target_path,
                                                        cx,
                                                    );
                                                }
                                            }),
                                        )
                                        .on_click(|_, _, cx| cx.stop_propagation())
                                })
                                .child(format!("Upgrade {} → KFX", km.format)),
                        )
                    } else {
                        let (label, fg, bg) = if km.is_drm_protected {
                            (
                                "On Kindle (DRM)".to_owned(),
                                colors.warning,
                                colors.warning.opacity(0.14),
                            )
                        } else if km.is_kfx {
                            (
                                "On Kindle (KFX)".to_owned(),
                                colors.success,
                                colors.success.opacity(0.14),
                            )
                        } else {
                            (
                                "On Kindle".to_owned(),
                                colors.success,
                                colors.success.opacity(0.14),
                            )
                        };
                        row.child(
                            div()
                                .flex_shrink_0()
                                .h(px(18.))
                                .px_1p5()
                                .rounded_sm()
                                .bg(bg)
                                .flex()
                                .items_center()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(fg)
                                .child(label),
                        )
                    }
                })
            })
            .when(is_duplicate, |row| {
                row.child(
                    div()
                        .flex_shrink_0()
                        .h(px(18.))
                        .px_1p5()
                        .rounded_sm()
                        .bg(colors.warning.opacity(0.14))
                        .flex()
                        .items_center()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.warning)
                        .child("Duplicate"),
                )
            })
            .when_some(effective_pdf_mode, |row, mode| {
                let badge_label = match mode {
                    PdfMode::PrintReplica => "Print Replica",
                    PdfMode::Reflow => "Reflowable",
                    PdfMode::Comic => "Comic PDF",
                };
                let pill = div()
                    .id(("pdf-mode-pill", book_ix))
                    .flex_shrink_0()
                    .h(px(18.))
                    .px_1p5()
                    .rounded_sm()
                    .border_1()
                    .border_color(if !pdf_is_auto {
                        colors.ring.opacity(0.55)
                    } else {
                        colors.border
                    })
                    .bg(colors.secondary)
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if !pdf_is_auto {
                        colors.foreground
                    } else {
                        colors.muted_foreground
                    })
                    .when(pdf_editable, |el| {
                        el.cursor_pointer()
                            .hover(move |s| {
                                s.bg(colors.secondary_hover).text_color(colors.foreground)
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                    cx.stop_propagation();
                                    let Some(id_pdf_menu) =
                                        this.books.get(book_ix).map(|b| b.id.clone())
                                    else {
                                        return;
                                    };
                                    this.focus.focus(window, cx);
                                    NativeMenu::new()
                                        .menu_with_check(
                                            "Auto (Global default)",
                                            pdf_is_auto,
                                            Box::new(SetBookPdfModeAction {
                                                book_id: id_pdf_menu.clone(),
                                                mode: None,
                                            }),
                                        )
                                        .separator()
                                        .menu_with_check(
                                            "Print Replica (fixed pages)",
                                            pdf_is_replica,
                                            Box::new(SetBookPdfModeAction {
                                                book_id: id_pdf_menu.clone(),
                                                mode: Some(PdfMode::PrintReplica),
                                            }),
                                        )
                                        .menu_with_check(
                                            "Reflowable (extract text)",
                                            pdf_is_reflow,
                                            Box::new(SetBookPdfModeAction {
                                                book_id: id_pdf_menu.clone(),
                                                mode: Some(PdfMode::Reflow),
                                            }),
                                        )
                                        .menu_with_check(
                                            "Comic (image panels)",
                                            pdf_is_comic,
                                            Box::new(SetBookPdfModeAction {
                                                book_id: id_pdf_menu,
                                                mode: Some(PdfMode::Comic),
                                            }),
                                        )
                                        .show(ev.position, window, cx);
                                }),
                            )
                            .on_click(|_, _, cx| cx.stop_propagation())
                    })
                    .child(badge_label)
                    .when(pdf_editable, |el| {
                        el.child(Icon::new(I::ChevronDown).size_3())
                    });
                row.child(pill)
            })
            .when(override_count > 0, |row| {
                row.child(
                    div()
                        .flex_shrink_0()
                        .h(px(18.))
                        .px_1p5()
                        .rounded_sm()
                        .bg(colors.muted)
                        .flex()
                        .items_center()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.muted_foreground)
                        .child(format!(
                            "{override_count} override{}",
                            if override_count == 1 { "" } else { "s" }
                        )),
                )
            })
            .when(is_trimmed, |row| {
                row.child(
                    div()
                        .flex_shrink_0()
                        .h(px(18.))
                        .px_1p5()
                        .rounded_sm()
                        .bg(colors.muted)
                        .flex()
                        .items_center()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.muted_foreground)
                        .child("Trimmed"),
                )
            })
    }
}
