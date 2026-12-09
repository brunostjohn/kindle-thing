use super::super::KindleThing;
use super::images::decode_downscaled_render_image;
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, TITLE_BAR_HEIGHT, TitleBar,
        button::{Button, ButtonVariants as _},
    },
    prelude::FluentBuilder,
    *,
};
use std::{path::PathBuf, rc::Rc, sync::Arc};

/// Cached application title bar entity so progress ticks and typing skip re-rendering it.
pub struct CachedTitleBarView {
    parent: WeakEntity<KindleThing>,
}

impl CachedTitleBarView {
    pub fn new(parent: WeakEntity<KindleThing>) -> Self {
        Self { parent }
    }

    pub fn cache_style() -> StyleRefinement {
        let mut s = StyleRefinement::default();
        s.size.width = Some(relative(1.0).into());
        s.size.height = Some(TITLE_BAR_HEIGHT.into());
        s.flex_shrink = Some(0.0);
        s
    }
}

impl Render for CachedTitleBarView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = self.parent.clone();
        TitleBar::new()
            .bg(cx.theme().background)
            .border_color(cx.theme().border)
            .on_close_window(move |_, window, cx| {
                let allow = weak
                    .update(cx, |this, cx| this.can_close(cx))
                    .unwrap_or(true);
                if allow {
                    window.remove_window();
                }
            })
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(cx.theme().muted_foreground)
                    .child(if cfg!(feature = "fake-ui") {
                        "Kindle Thing · Fake UI Mode"
                    } else {
                        "Kindle Thing"
                    }),
            )
    }
}

pub type WindowCloseCallback = Rc<dyn Fn(&mut Window, &mut App)>;

/// Cached secondary-window title bar entity so scrolling, hovering, and typing skip
/// re-rendering window chrome unless the title or theme actually changes.
pub struct CachedWindowTitleBar {
    title: SharedString,
    on_close: Option<WindowCloseCallback>,
}

impl CachedWindowTitleBar {
    pub fn new(title: impl Into<SharedString>, on_close: Option<WindowCloseCallback>) -> Self {
        Self {
            title: title.into(),
            on_close,
        }
    }

    pub fn set_title(&mut self, next: impl Into<SharedString>, cx: &mut Context<Self>) -> bool {
        let next = next.into();
        if self.title != next {
            self.title = next;
            cx.notify();
            true
        } else {
            false
        }
    }

    pub fn cache_style() -> StyleRefinement {
        CachedTitleBarView::cache_style()
    }
}

impl Render for CachedWindowTitleBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let bar = TitleBar::new()
            .bg(colors.background)
            .border_color(colors.border)
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.muted_foreground)
                    .truncate()
                    .child(self.title.clone()),
            );
        if let Some(on_close) = self.on_close.clone() {
            bar.on_close_window(move |_, window, cx| on_close(window, cx))
        } else {
            bar
        }
    }
}

/// Cached 56px Settings header bar so scrolling through Settings never rebuilds it.
pub struct CachedSettingsHeaderView {
    parent: WeakEntity<KindleThing>,
}

impl CachedSettingsHeaderView {
    pub fn new(parent: WeakEntity<KindleThing>) -> Self {
        Self { parent }
    }

    pub fn cache_style() -> StyleRefinement {
        let mut s = StyleRefinement::default();
        s.size.width = Some(relative(1.0).into());
        s.size.height = Some(px(56.).into());
        s.flex_shrink = Some(0.0);
        s
    }
}

impl Render for CachedSettingsHeaderView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let weak = self.parent.clone();
        div()
            .size_full()
            .px_6()
            .border_b_1()
            .border_color(colors.border)
            .flex()
            .items_center()
            .child(
                div()
                    .w_full()
                    .max_w(px(860.))
                    .mx_auto()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        Button::new("settings-back")
                            .ghost()
                            .icon(IconName::ArrowLeft)
                            .tooltip("Back")
                            .on_click(move |_, _, cx| {
                                let _ = weak.update(cx, |this, cx| this.close_settings(cx));
                            }),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Settings"),
                    ),
            )
    }
}

/// Cached book details cover art entity (100 × 140 px).
/// Decodes & downscales off-thread into a bounded `200×280` `Arc<RenderImage>` once per
/// cover path so scrolling never samples giant raw images or re-hashes disk paths.
pub struct CachedBookCoverView {
    cover_path: Option<PathBuf>,
    image: Option<Arc<RenderImage>>,
    load_gen: u64,
}

impl CachedBookCoverView {
    pub fn new() -> Self {
        Self {
            cover_path: None,
            image: None,
            load_gen: 0,
        }
    }

    pub fn set_cover(&mut self, path: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.cover_path == path {
            return;
        }
        self.cover_path = path.clone();
        self.load_gen = self.load_gen.wrapping_add(1);
        let generation = self.load_gen;
        let Some(path) = path else {
            if let Some(prev) = self.image.take() {
                cx.drop_image(prev, None);
            }
            cx.notify();
            return;
        };
        cx.spawn(async move |this, cx| {
            let decoded = cx
                .background_executor()
                .spawn(async move { decode_downscaled_render_image(&path, 200, 280) })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.load_gen != generation {
                    if let Some(img) = decoded {
                        cx.drop_image(img, None);
                    }
                    return;
                }
                if let Some(prev) = std::mem::replace(&mut view.image, decoded) {
                    cx.drop_image(prev, None);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn clear(&mut self, cx: &mut App) {
        self.cover_path = None;
        self.load_gen = self.load_gen.wrapping_add(1);
        if let Some(prev) = self.image.take() {
            cx.drop_image(prev, None);
        }
    }

    pub fn cache_style() -> StyleRefinement {
        let mut s = StyleRefinement::default();
        s.size.width = Some(px(100.).into());
        s.size.height = Some(px(140.).into());
        s.flex_shrink = Some(0.0);
        s
    }
}

impl Render for CachedBookCoverView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        div()
            .size_full()
            .rounded_md()
            .overflow_hidden()
            .bg(colors.muted)
            .when_some(self.image.clone(), |view, image| {
                view.child(
                    img(image)
                        .size_full()
                        .rounded_md()
                        .object_fit(ObjectFit::Contain),
                )
            })
    }
}
