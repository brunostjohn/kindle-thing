use gpui_kit::{
    assets::IconName,
    component::{ActiveTheme as _, Icon},
    prelude::FluentBuilder,
    *,
};
use std::sync::Arc;

/// Stateless `RenderOnce` muted caption text.
#[derive(IntoElement)]
pub struct MutedText {
    text: SharedString,
}

impl MutedText {
    pub fn new(text: impl Into<SharedString>) -> Self {
        Self { text: text.into() }
    }
}

impl RenderOnce for MutedText {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        div()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(self.text)
    }
}

/// Stateless `RenderOnce` small section heading above a bordered card.
#[derive(IntoElement)]
pub struct SectionCard {
    title: SharedString,
    content: AnyElement,
}

impl SectionCard {
    pub fn new(title: impl Into<SharedString>, content: impl IntoElement) -> Self {
        Self {
            title: title.into(),
            content: content.into_any_element(),
        }
    }
}

impl RenderOnce for SectionCard {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .px_1()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(cx.theme().muted_foreground)
                    .child(self.title),
            )
            .child(self.content)
    }
}

/// Stateless `RenderOnce` setting row with title, descriptive subtitle, and trailing control.
#[derive(IntoElement)]
pub struct SettingRow {
    title: SharedString,
    subtitle: SharedString,
    control: AnyElement,
    border_bottom: bool,
}

impl SettingRow {
    pub fn new(
        title: impl Into<SharedString>,
        subtitle: impl Into<SharedString>,
        control: impl IntoElement,
    ) -> Self {
        Self {
            title: title.into(),
            subtitle: subtitle.into(),
            control: control.into_any_element(),
            border_bottom: true,
        }
    }

    pub fn last(mut self) -> Self {
        self.border_bottom = false;
        self
    }
}

impl RenderOnce for SettingRow {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors;
        div()
            .p_4()
            .when(self.border_bottom, |el| {
                el.border_b_1().border_color(colors.border)
            })
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(self.title),
                    )
                    .child(MutedText::new(self.subtitle)),
            )
            .child(div().flex_shrink_0().child(self.control))
    }
}

/// Stateless `RenderOnce` content-hugging segmented pill group (never stretches wider than its pills).
#[derive(IntoElement)]
pub struct SegmentedGroup {
    items: Vec<AnyElement>,
    wrap: bool,
}

impl SegmentedGroup {
    pub fn new(items: impl IntoIterator<Item = impl IntoElement>) -> Self {
        Self {
            items: items
                .into_iter()
                .map(IntoElement::into_any_element)
                .collect(),
            wrap: false,
        }
    }

    pub fn wrap(mut self) -> Self {
        self.wrap = true;
        self
    }
}

impl RenderOnce for SegmentedGroup {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        // Wrap in a flex container so inside flex_col() this pill bar hugs its contents,
        // while `.wrap()` permits wrapping within the parent's available width.
        div()
            .flex()
            .when(self.wrap, |el| el.w_full().min_w_0())
            .when(!self.wrap, |el| el.flex_shrink_0())
            .child(
                div()
                    .p(px(3.))
                    .rounded(cx.theme().radius)
                    .bg(cx.theme().muted)
                    .flex()
                    .when(self.wrap, |el| el.max_w_full().flex_wrap())
                    .items_center()
                    .gap_1()
                    .children(self.items),
            )
    }
}

/// Stateless `RenderOnce` horizontal progress bar.
#[derive(IntoElement)]
pub struct ProgressMeter {
    fraction: f32,
    height: Pixels,
}

impl ProgressMeter {
    pub fn new(fraction: f32, height: Pixels) -> Self {
        Self {
            fraction: fraction.clamp(0.0, 1.0),
            height,
        }
    }
}

impl RenderOnce for ProgressMeter {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors;
        div()
            .h(self.height)
            .w_full()
            .rounded_full()
            .bg(colors.border)
            .overflow_hidden()
            .child(
                div()
                    .h_full()
                    .w(relative(self.fraction))
                    .rounded_full()
                    .bg(colors.foreground),
            )
    }
}

/// Stateless `RenderOnce` rounded cover art thumbnail frame backed by a pre-decoded
/// bounded-LRU `RenderImage` so virtualized lists never leak GPU/RAM textures.
#[derive(IntoElement)]
pub struct BookCoverThumb {
    image: Option<Arc<RenderImage>>,
    width: Pixels,
    height: Pixels,
    fit: ObjectFit,
    bordered: bool,
}

impl BookCoverThumb {
    pub fn new(image: Option<Arc<RenderImage>>, width: Pixels, height: Pixels) -> Self {
        Self {
            image,
            width,
            height,
            fit: ObjectFit::Cover,
            bordered: true,
        }
    }

    pub fn contain(mut self) -> Self {
        self.fit = ObjectFit::Contain;
        self
    }

    pub fn borderless(mut self) -> Self {
        self.bordered = false;
        self
    }
}

impl RenderOnce for BookCoverThumb {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors;
        div()
            .w(self.width)
            .h(self.height)
            .flex_shrink_0()
            .rounded_sm()
            .when(self.bordered, |el| {
                el.border_1().border_color(colors.border)
            })
            .bg(colors.secondary)
            .overflow_hidden()
            .when_some(self.image, |box_el, cov| {
                box_el.child(img(cov).size_full().rounded_sm().object_fit(self.fit))
            })
    }
}

/// Stateless `RenderOnce` empty state placeholder.
#[derive(IntoElement)]
pub struct EmptyState {
    icon: IconName,
    title: SharedString,
}

impl EmptyState {
    pub fn new(icon: IconName, title: impl Into<SharedString>) -> Self {
        Self {
            icon,
            title: title.into(),
        }
    }
}

impl RenderOnce for EmptyState {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors;
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .px_6()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .text_color(colors.muted_foreground)
            .child(Icon::new(self.icon).size_8())
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.foreground)
                    .child(self.title),
            )
    }
}
