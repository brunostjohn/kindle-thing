use super::KindleThing;
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, TITLE_BAR_HEIGHT, TitleBar,
        button::{Button, ButtonVariants as _},
    },
    prelude::FluentBuilder,
    *,
};
use std::{
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

/// Convert an `RgbImage` directly into a GPUI `RenderImage` (BGRA byte order) so `img(...)`
/// renders synchronously on the exact same frame with zero async-load flicker.
pub fn rgb_to_render_image(rgb: &image::RgbImage) -> Arc<RenderImage> {
    let (w, h) = rgb.dimensions();
    let mut bgra = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for px in rgb.pixels() {
        bgra.push(px[2]);
        bgra.push(px[1]);
        bgra.push(px[0]);
        bgra.push(255);
    }
    let buf = image::RgbaImage::from_raw(w, h, bgra).expect("valid BGRA dimensions");
    Arc::new(RenderImage::new(vec![image::Frame::new(buf)]))
}

fn ui_image_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(64 * 1024 * 1024);
    limits
}

/// Decode an image file on disk into a pre-decoded GPUI `RenderImage` (BGRA byte order)
/// so swapping images never causes a blank async-decode frame.
#[allow(dead_code)]
pub fn decode_render_image_from_path(path: &Path) -> Option<Arc<RenderImage>> {
    let mut reader = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?;
    reader.limits(ui_image_limits());
    let mut rgba = reader.decode().ok()?.into_rgba8();
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])))
}

/// Decode in-memory image bytes into a pre-decoded GPUI `RenderImage` (BGRA byte order).
pub fn decode_render_image_from_bytes(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.limits(ui_image_limits());
    let mut rgba = reader.decode().ok()?.into_rgba8();
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])))
}

fn dynamic_image_to_downscaled_render_image(
    decoded: image::DynamicImage,
    max_w: u32,
    max_h: u32,
) -> Arc<RenderImage> {
    let resized = if decoded.width() > max_w || decoded.height() > max_h {
        decoded.resize(max_w, max_h, image::imageops::FilterType::Triangle)
    } else {
        decoded
    };
    let mut rgba = resized.into_rgba8();
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![image::Frame::new(rgba)]))
}

/// Decode and downscale an image file on disk into a bounded-resolution BGRA `RenderImage`
/// so covers never upload multi-megapixel textures for small UI frames.
pub fn decode_downscaled_render_image(
    path: &Path,
    max_w: u32,
    max_h: u32,
) -> Option<Arc<RenderImage>> {
    let mut reader = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?;
    reader.limits(ui_image_limits());
    let decoded = reader.decode().ok()?;
    Some(dynamic_image_to_downscaled_render_image(
        decoded, max_w, max_h,
    ))
}

/// Decode and downscale in-memory image bytes into a bounded-resolution BGRA `RenderImage`
/// so embedded or remote covers never upload oversized textures for small UI frames.
pub fn decode_downscaled_render_image_bytes(
    bytes: &[u8],
    max_w: u32,
    max_h: u32,
) -> Option<Arc<RenderImage>> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.limits(ui_image_limits());
    let decoded = reader.decode().ok()?;
    Some(dynamic_image_to_downscaled_render_image(
        decoded, max_w, max_h,
    ))
}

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

// ============================================================================
// Entity-backed cached views (`Entity::cached(StyleRefinement)`)
// ============================================================================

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

/// Cached live Kindle-viewport e-ink typography preview entity (252 × 336 px portrait 3:4).
/// Uses a pre-decoded `Arc<RenderImage>` so preset/override swaps paint synchronously
/// with zero flicker, and re-renders ONLY when the image changes.
pub struct CachedTypographyPreviewView {
    preview_image: Option<Arc<RenderImage>>,
}

impl CachedTypographyPreviewView {
    pub fn new() -> Self {
        Self {
            preview_image: None,
        }
    }

    pub fn set_image(&mut self, image: Option<Arc<RenderImage>>, cx: &mut Context<Self>) {
        if let Some(prev) = self.preview_image.replace_or_clear(image) {
            cx.drop_image(prev, None);
        }
        cx.notify();
    }

    pub fn cache_style() -> StyleRefinement {
        let mut s = StyleRefinement::default();
        s.size.width = Some(px(252.).into());
        s.size.height = Some(px(336.).into());
        s.flex_shrink = Some(0.0);
        s
    }
}

trait OptionReplaceExt<T> {
    fn replace_or_clear(&mut self, next: Option<T>) -> Option<T>;
}

impl<T> OptionReplaceExt<T> for Option<T> {
    fn replace_or_clear(&mut self, next: Option<T>) -> Option<T> {
        std::mem::replace(self, next)
    }
}

impl Render for CachedTypographyPreviewView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let screen = if let Some(image) = self.preview_image.clone() {
            div()
                .size_full()
                .rounded_md()
                .overflow_hidden()
                .child(img(image).size_full().object_fit(ObjectFit::Contain))
        } else {
            div()
                .size_full()
                .rounded_md()
                .overflow_hidden()
                .bg(colors.background)
                .px_4()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .text_xs()
                        .text_color(colors.muted_foreground)
                        .text_center()
                        .child("Rendering preview…"),
                )
        };
        div()
            .size_full()
            .rounded_xl()
            .p_2()
            .border_1()
            .border_color(colors.border)
            .bg(colors.secondary)
            .child(screen)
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
