use super::{
    DeviceMetadataModalState, DeviceSeriesFormatCallback, DeviceStartIndexCallback,
    ModalActionCallback, ModalFieldToggleCallback, checkbox_row, series_format_pills,
};
use crate::components::{MutedText, SegmentedGroup};
use gpui_kit::{
    component::{Disableable as _, Sizable as _, ThemeColor, button::Button, input::Input},
    prelude::FluentBuilder,
    *,
};
use kt_core::settings::DeviceFolderLayout;
use std::rc::Rc;

pub(super) fn render_device_form_fields(
    state: &DeviceMetadataModalState,
    on_toggle_field: ModalFieldToggleCallback,
    on_set_start_index: DeviceStartIndexCallback,
    on_set_series_format: DeviceSeriesFormatCallback,
    colors: ThemeColor,
) -> Div {
    let editable = state.kfx_editable_count;
    let toggle = |key: &'static str| {
        let cb = on_toggle_field.clone();
        Rc::new(move |window: &mut Window, cx: &mut App| cb(key, window, cx)) as ModalActionCallback
    };

    let format_pills = series_format_pills(
        "dev-meta-sfmt",
        state.series_title_format,
        colors,
        on_set_series_format,
    );

    let start_idx = state.start_index.max(1);
    let on_dec_idx = on_set_start_index.clone();
    let on_inc_idx = on_set_start_index;
    let numbering_preview = if editable >= 3 {
        format!(
            "Numbers #{start_idx}, #{}, #{}… in list order",
            start_idx.saturating_add(1),
            start_idx.saturating_add(2),
        )
    } else if editable == 2 {
        format!(
            "Numbers #{start_idx} and #{} in list order",
            start_idx.saturating_add(1),
        )
    } else {
        format!("Assigns #{start_idx}")
    };

    let warning_note = if state.non_kfx_count > 0 || state.drm_count > 0 {
        let mut parts = Vec::new();
        if state.non_kfx_count > 0 {
            parts.push(format!(
                "{} non-KFX file{} (use Reprocess to convert to KFX first)",
                state.non_kfx_count,
                if state.non_kfx_count == 1 { "" } else { "s" }
            ));
        }
        if state.drm_count > 0 {
            parts.push(format!(
                "{} DRM-protected store book{}",
                state.drm_count,
                if state.drm_count == 1 { "" } else { "s" }
            ));
        }
        Some(format!("Will skip {}.", parts.join(" and ")))
    } else {
        None
    };

    let organize_label = match state.folder_layout {
        DeviceFolderLayout::Flat => "Move into documents/Kindle Thing/",
        DeviceFolderLayout::ByAuthor => "Organize into Kindle Thing / Author folders",
        DeviceFolderLayout::BySeries => "Organize into Kindle Thing / Series folders",
        DeviceFolderLayout::ByAuthorSeries => "Organize into Kindle Thing / Author / Series",
    };

    div()
        .w_full()
        .p_4()
        .flex()
        .flex_col()
        .gap_3p5()
        .when_some(warning_note, |body, warn| {
            body.child(
                div()
                    .rounded_md()
                    .border_1()
                    .border_color(colors.warning)
                    .bg(colors.secondary)
                    .px_3()
                    .py_2()
                    .text_xs()
                    .text_color(colors.foreground)
                    .child(warn),
            )
        })
        .when(state.is_single, |body| {
            body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(checkbox_row(
                        "dev-meta-chk-title",
                        "Title",
                        state.apply_title,
                        colors,
                        toggle("title"),
                    ))
                    .child(Input::new(&state.title_input).disabled(!state.apply_title)),
            )
        })
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(checkbox_row(
                    "dev-meta-chk-author",
                    "Author",
                    state.apply_author,
                    colors,
                    toggle("author"),
                ))
                .child(Input::new(&state.author_input).disabled(!state.apply_author)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(checkbox_row(
                    "dev-meta-chk-series",
                    "Series",
                    state.apply_series,
                    colors,
                    toggle("series"),
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&state.series_input).disabled(!state.apply_series),
                            ),
                        )
                        .when(state.is_single, |row| {
                            row.child(div().w(px(96.)).flex_shrink_0().child(
                                Input::new(&state.series_index_input).disabled(!state.apply_series),
                            ))
                        }),
                )
                .when(!state.is_single, |col| {
                    col.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(checkbox_row(
                                "dev-meta-chk-autonum",
                                "Auto-number volumes",
                                state.auto_number_series,
                                colors,
                                toggle("auto_number"),
                            ))
                            .when(state.auto_number_series, |row| {
                                row.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            Button::new("dev-meta-idx-dec")
                                                .outline()
                                                .xsmall()
                                                .label("-")
                                                .disabled(start_idx <= 1)
                                                .on_click(move |_, w, cx| {
                                                    on_dec_idx(
                                                        start_idx.saturating_sub(1).max(1),
                                                        w,
                                                        cx,
                                                    );
                                                }),
                                        )
                                        .child(
                                            div()
                                                .px_1p5()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(format!("Start #{start_idx}")),
                                        )
                                        .child(
                                            Button::new("dev-meta-idx-inc")
                                                .outline()
                                                .xsmall()
                                                .label("+")
                                                .on_click(move |_, w, cx| {
                                                    on_inc_idx(start_idx.saturating_add(1), w, cx);
                                                }),
                                        ),
                                )
                            }),
                    )
                    .when(state.auto_number_series, |col| {
                        col.child(MutedText::new(numbering_preview))
                    })
                })
                .when(state.apply_series || state.auto_number_series, |col| {
                    col.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .child("Kindle Library grouping"),
                            )
                            .child(SegmentedGroup::new(format_pills).wrap())
                            .child(MutedText::new(state.series_title_format.description())),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(checkbox_row(
                    "dev-meta-chk-tags",
                    "Tags (comma-separated)",
                    state.apply_tags,
                    colors,
                    toggle("tags"),
                ))
                .child(Input::new(&state.tags_input).disabled(!state.apply_tags)),
        )
        .child(
            div()
                .flex()
                .items_start()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(checkbox_row(
                            "dev-meta-chk-publisher",
                            "Publisher",
                            state.apply_publisher,
                            colors,
                            toggle("publisher"),
                        ))
                        .child(Input::new(&state.publisher_input).disabled(!state.apply_publisher)),
                )
                .child(
                    div()
                        .w(px(130.))
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(checkbox_row(
                            "dev-meta-chk-language",
                            "Language",
                            state.apply_language,
                            colors,
                            toggle("language"),
                        ))
                        .child(Input::new(&state.language_input).disabled(!state.apply_language)),
                ),
        )
        .when(state.is_single, |body| {
            body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(checkbox_row(
                        "dev-meta-chk-asin",
                        "ASIN (blank = personal doc)",
                        state.apply_asin,
                        colors,
                        toggle("asin"),
                    ))
                    .child(Input::new(&state.asin_input).disabled(!state.apply_asin)),
            )
        })
        .child(
            div()
                .pt_1()
                .border_t_1()
                .border_color(colors.border)
                .child(checkbox_row(
                    "dev-meta-chk-organize",
                    organize_label,
                    state.organize_folders,
                    colors,
                    toggle("organize"),
                )),
        )
}
