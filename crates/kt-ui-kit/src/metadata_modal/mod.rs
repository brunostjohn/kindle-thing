mod auto_group;
mod bulk;
mod bulk_render;
mod device;
mod device_fields;
mod match_apply;
mod match_covers;
mod match_diff;
mod match_modal;
mod match_state;
mod pdoc_upgrade;
mod pdoc_upgrade_row;
#[cfg(test)]
mod tests;

pub use auto_group::{AutoGroupModalCallbacks, AutoGroupModalState, render_auto_group_modal};
pub use bulk::{BulkMetadataModalState, BulkModalCallbacks, apply_bulk_metadata_to_books};
pub use bulk_render::render_bulk_metadata_modal;
pub use device::{DeviceMetadataModalState, DeviceModalCallbacks, render_device_metadata_modal};
pub use match_apply::{apply_candidate_to_book, build_diff_rows};
pub use match_modal::render_metadata_match_modal;
pub use match_state::{
    MetadataDiffRow, MetadataFieldSelection, MetadataMatchModalState, MetadataModalCallbacks,
    MetadataModalTab,
};
pub use pdoc_upgrade::{
    PdocUpgradeModalCallbacks, PdocUpgradeModalState, render_pdoc_upgrade_modal,
};

use gpui_kit::{
    assets::IconName as I,
    component::{Icon, ThemeColor},
    prelude::FluentBuilder,
    *,
};
use kt_core::settings::{ComicPanelMode, SeriesTitleFormat};
use std::rc::Rc;

pub type ModalActionCallback = Rc<dyn Fn(&mut Window, &mut App)>;
pub type ModalTabCallback = Rc<dyn Fn(MetadataModalTab, &mut Window, &mut App)>;
pub type ModalIndexCallback = Rc<dyn Fn(usize, &mut Window, &mut App)>;
pub type ModalFieldToggleCallback = Rc<dyn Fn(&'static str, &mut Window, &mut App)>;
pub type ModalCoverApplyCallback = Rc<dyn Fn(String, bool, &mut Window, &mut App)>;
pub type BulkDirectionCallback = Rc<dyn Fn(Option<String>, &mut Window, &mut App)>;
pub type BulkPanelModeCallback = Rc<dyn Fn(Option<ComicPanelMode>, &mut Window, &mut App)>;
pub type BulkPresetCallback = Rc<dyn Fn(bool, Option<String>, &mut Window, &mut App)>;
pub type DeviceSeriesFormatCallback = Rc<dyn Fn(SeriesTitleFormat, &mut Window, &mut App)>;
pub type DeviceStartIndexCallback = Rc<dyn Fn(u32, &mut Window, &mut App)>;
pub type AutoGroupToggleCallback = Rc<dyn Fn(usize, &mut Window, &mut App)>;

fn checkbox_row(
    id: &'static str,
    label: &'static str,
    checked: bool,
    colors: ThemeColor,
    cb: ModalActionCallback,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_2()
        .cursor_pointer()
        .on_click(move |_, window, cx| cb(window, cx))
        .child(
            Icon::new(if checked { I::SquareCheck } else { I::Square })
                .size_4()
                .text_color(if checked {
                    colors.foreground
                } else {
                    colors.muted_foreground
                }),
        )
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(colors.foreground)
                .child(label),
        )
}

fn series_format_pills(
    id_prefix: &'static str,
    selected: SeriesTitleFormat,
    colors: ThemeColor,
    on_select: DeviceSeriesFormatCallback,
) -> Vec<AnyElement> {
    SeriesTitleFormat::all()
        .iter()
        .enumerate()
        .map(|(ix, &fmt)| {
            let active = selected == fmt;
            let cb = on_select.clone();
            div()
                .id(SharedString::from(format!("{id_prefix}-{ix}")))
                .h(px(26.))
                .px_2p5()
                .rounded(px(5.))
                .flex()
                .items_center()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .when(active, |el| {
                    el.bg(colors.background).text_color(colors.foreground)
                })
                .when(!active, |el| {
                    el.text_color(colors.muted_foreground)
                        .hover(move |s| s.text_color(colors.foreground))
                })
                .on_click(move |_, window, cx| cb(fmt, window, cx))
                .child(fmt.label())
                .into_any_element()
        })
        .collect()
}
