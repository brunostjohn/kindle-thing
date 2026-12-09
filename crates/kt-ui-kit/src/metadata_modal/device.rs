use super::{
    DeviceSeriesFormatCallback, DeviceStartIndexCallback, ModalActionCallback,
    ModalFieldToggleCallback, device_fields::render_device_form_fields,
};
use crate::components::MutedText;
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::InputState,
        scroll::ScrollableElement as _,
    },
    *,
};
use kt_core::settings::{DeviceFolderLayout, SeriesTitleFormat};

pub struct DeviceMetadataModalState {
    pub targets: Vec<String>,
    pub kfx_editable_count: usize,
    pub non_kfx_count: usize,
    pub drm_count: usize,
    pub is_single: bool,
    pub apply_title: bool,
    pub apply_author: bool,
    pub apply_series: bool,
    pub apply_tags: bool,
    pub apply_publisher: bool,
    pub apply_language: bool,
    pub apply_asin: bool,
    pub auto_number_series: bool,
    pub start_index: u32,
    pub series_title_format: SeriesTitleFormat,
    pub organize_folders: bool,
    pub folder_layout: DeviceFolderLayout,
    pub title_input: Entity<InputState>,
    pub author_input: Entity<InputState>,
    pub series_input: Entity<InputState>,
    pub series_index_input: Entity<InputState>,
    pub tags_input: Entity<InputState>,
    pub publisher_input: Entity<InputState>,
    pub language_input: Entity<InputState>,
    pub asin_input: Entity<InputState>,
}

impl DeviceMetadataModalState {
    pub fn has_any_change(&self) -> bool {
        self.apply_title
            || self.apply_author
            || self.apply_series
            || self.apply_tags
            || self.apply_publisher
            || self.apply_language
            || self.apply_asin
            || self.auto_number_series
            || self.organize_folders
    }
}

pub struct DeviceModalCallbacks {
    pub on_close: ModalActionCallback,
    pub on_toggle_field: ModalFieldToggleCallback,
    pub on_set_start_index: DeviceStartIndexCallback,
    pub on_set_series_format: DeviceSeriesFormatCallback,
    pub on_apply: ModalActionCallback,
}

pub fn render_device_metadata_modal(
    state: &DeviceMetadataModalState,
    callbacks: DeviceModalCallbacks,
    cx: &mut App,
) -> AnyElement {
    let colors = cx.theme().colors;
    let total = state.targets.len();
    let editable = state.kfx_editable_count;
    let can_apply = editable > 0 && state.has_any_change();

    let on_close_backdrop = callbacks.on_close.clone();
    let on_close_header = callbacks.on_close.clone();
    let on_close_cancel = callbacks.on_close;
    let on_apply = callbacks.on_apply;

    let subtitle = if state.is_single {
        "Patches this KFX file directly on your Kindle in-place.".to_owned()
    } else {
        format!(
            "Updates {editable} DRM-free KFX book{} directly on your Kindle in-place.",
            if editable == 1 { "" } else { "s" }
        )
    };

    let form_fields = render_device_form_fields(
        state,
        callbacks.on_toggle_field,
        callbacks.on_set_start_index,
        callbacks.on_set_series_format,
        colors,
    );

    div()
        .id("dev-meta-backdrop")
        .absolute()
        .inset_0()
        .bg(hsla(0., 0., 0., 0.45))
        .occlude()
        .p_6()
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            on_close_backdrop(window, cx);
        })
        .child(
            div()
                .id("dev-meta-dialog")
                .w(px(540.))
                .max_w_full()
                .max_h_full()
                .rounded_xl()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .shadow_xl()
                .overflow_hidden()
                .flex()
                .flex_col()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .flex_shrink_0()
                        .border_b_1()
                        .border_color(colors.border)
                        .flex()
                        .items_center()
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
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(colors.foreground)
                                        .child(if state.is_single {
                                            "Edit Book on Kindle".to_owned()
                                        } else {
                                            format!("Edit {total} Books on Kindle")
                                        }),
                                )
                                .child(MutedText::new(subtitle)),
                        )
                        .child(
                            Button::new("dev-meta-close")
                                .ghost()
                                .small()
                                .icon(I::X)
                                .accessibility_label("Close on-device metadata editor")
                                .on_click(move |_, window, cx| on_close_header(window, cx)),
                        ),
                )
                .child(
                    div()
                        .id("dev-meta-scroll")
                        .min_h_0()
                        .flex_shrink(1.0)
                        .overflow_y_scrollbar()
                        .child(form_fields),
                )
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .flex_shrink_0()
                        .border_t_1()
                        .border_color(colors.border)
                        .bg(colors.secondary)
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("dev-meta-cancel")
                                .outline()
                                .small()
                                .label("Cancel")
                                .on_click(move |_, window, cx| on_close_cancel(window, cx)),
                        )
                        .child(
                            Button::new("dev-meta-apply")
                                .primary()
                                .small()
                                .icon(I::Check)
                                .label(if editable <= 1 {
                                    "Update on Kindle".to_owned()
                                } else {
                                    format!("Update {editable} on Kindle")
                                })
                                .disabled(!can_apply)
                                .on_click(move |_, window, cx| on_apply(window, cx)),
                        ),
                ),
        )
        .into_any_element()
}
