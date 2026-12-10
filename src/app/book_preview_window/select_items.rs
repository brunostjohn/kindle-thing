use crate::{
    engine::typography::PreviewViewport,
    settings::{KindleModel, SavedTypographyPreset},
};
use gpui_kit::{
    component::{ActiveTheme as _, select::SelectItem},
    prelude::FluentBuilder,
    *,
};

pub(super) fn viewport_for_kindle_model(model: KindleModel) -> PreviewViewport {
    match model {
        KindleModel::Scribe | KindleModel::Scribe11 | KindleModel::ScribeColorsoft => {
            PreviewViewport::Scribe
        }
        KindleModel::Basic => PreviewViewport::Basic,
        KindleModel::Auto
        | KindleModel::Paperwhite11
        | KindleModel::Paperwhite12
        | KindleModel::Colorsoft
        | KindleModel::Oasis => PreviewViewport::Paperwhite,
    }
}

#[derive(Clone, Debug)]
pub(super) struct ChapterSelectItem {
    pub index: usize,
    pub title: String,
    pub is_cover: bool,
}

impl SelectItem for ChapterSelectItem {
    type Value = usize;

    fn title(&self) -> SharedString {
        SharedString::from(self.title.clone())
    }

    fn render(&self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(self.title.clone()),
            )
            .when(self.is_cover, |el| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(muted)
                        .child("Cover"),
                )
            })
    }

    fn matches(&self, query: &str) -> bool {
        let q = query.trim().to_ascii_lowercase();
        q.is_empty() || self.title.to_ascii_lowercase().contains(&q)
    }

    fn value(&self) -> &Self::Value {
        &self.index
    }
}

#[derive(Clone, Debug)]
pub(super) struct PresetSelectItem {
    pub id: Option<String>,
    pub label: String,
    pub summary: String,
}

impl SelectItem for PresetSelectItem {
    type Value = Option<String>;

    fn title(&self) -> SharedString {
        SharedString::from(self.label.clone())
    }

    fn render(&self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_0p5()
            .py_0p5()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .truncate()
                    .child(self.label.clone()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .truncate()
                    .child(self.summary.clone()),
            )
    }

    fn value(&self) -> &Self::Value {
        &self.id
    }
}

pub(super) fn build_preset_select_items(
    presets: &[SavedTypographyPreset],
) -> Vec<PresetSelectItem> {
    let mut items = Vec::with_capacity(presets.len() + 1);
    items.push(PresetSelectItem {
        id: None,
        label: "Publisher defaults".to_owned(),
        summary: "Keep original book styling".to_owned(),
    });
    for p in presets {
        items.push(PresetSelectItem {
            id: Some(p.id.clone()),
            label: p.name.clone(),
            summary: p.summary(),
        });
    }
    items
}
