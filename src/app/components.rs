use super::KindleThing;
use crate::{
    engine::typography::{
        LivePalette, LiveTextAlign, PreviewRenderOptions, PreviewViewport, ReadingPreset,
        TypographyConfig, default_live_excerpt, mix_rgb, parse_custom_css_overrides,
        split_drop_cap_char,
    },
    settings::KindleModel,
};
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, TITLE_BAR_HEIGHT, TitleBar,
        button::{Button, ButtonVariants as _},
        select::SelectItem,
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
#[allow(dead_code)]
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
/// Uses the SIMD `zune-jpeg` + `pic-scale` fast path for standard JPEGs.
pub fn decode_downscaled_render_image(
    path: &Path,
    max_w: u32,
    max_h: u32,
) -> Option<Arc<RenderImage>> {
    if let Ok(meta) = std::fs::metadata(path)
        && meta.len() > 0
        && meta.len() <= 24 * 1024 * 1024
        && let Ok(bytes) = std::fs::read(path)
    {
        return decode_downscaled_render_image_bytes(&bytes, max_w, max_h);
    }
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
/// Uses the SIMD `zune-jpeg` + `pic-scale` fast path for JPEGs.
pub fn decode_downscaled_render_image_bytes(
    bytes: &[u8],
    max_w: u32,
    max_h: u32,
) -> Option<Arc<RenderImage>> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF])
        && let Some(rgb) = crate::engine::images::try_decode_simple_jpeg_rgb(bytes)
    {
        let (w, h) = rgb.dimensions();
        if w > max_w || h > max_h {
            let (tw, th) = crate::engine::images::fit_dimensions(w, h, max_w, max_h);
            let resized = crate::engine::filters::resize_rgb_fast(
                &rgb,
                tw,
                th,
                pic_scale::ResamplingFunction::Bilinear,
            );
            return Some(rgb_to_render_image(&resized));
        }
        return Some(rgb_to_render_image(&rgb));
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.limits(ui_image_limits());
    let decoded = reader.decode().ok()?;
    Some(dynamic_image_to_downscaled_render_image(
        decoded, max_w, max_h,
    ))
}

/// Decode and downscale remote cover bytes into a BGRA `RenderImage` AND a compact baseline JPEG
/// suitable for persistent on-disk thumbnail caching (single SIMD decode + resize pass).
pub fn decode_and_encode_thumb_jpeg(
    bytes: &[u8],
    max_w: u32,
    max_h: u32,
) -> Option<(Arc<RenderImage>, Option<Vec<u8>>)> {
    let rgb = if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        if let Some(fast) = crate::engine::images::try_decode_simple_jpeg_rgb(bytes) {
            fast
        } else {
            let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
                .with_guessed_format()
                .ok()?;
            reader.limits(ui_image_limits());
            crate::engine::images::into_flatten_to_rgb(reader.decode().ok()?)
        }
    } else {
        let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .ok()?;
        reader.limits(ui_image_limits());
        crate::engine::images::into_flatten_to_rgb(reader.decode().ok()?)
    };

    let (w, h) = rgb.dimensions();
    let final_rgb = if w > max_w || h > max_h {
        let (tw, th) = crate::engine::images::fit_dimensions(w, h, max_w, max_h);
        crate::engine::filters::resize_rgb_fast(
            &rgb,
            tw,
            th,
            pic_scale::ResamplingFunction::Bilinear,
        )
    } else {
        rgb
    };
    let render_img = rgb_to_render_image(&final_rgb);
    let cached_jpeg = crate::engine::images::encode_opaque_jpeg_rgb(&final_rgb, 82).ok();
    Some((render_img, cached_jpeg))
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
// Dropdown SelectItem Models (Kindle Models, Starting Templates, Languages)
// ============================================================================

/// Dropdown item for choosing a global `KindleModel` in Settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsKindleModelItem {
    pub model: KindleModel,
}

impl SettingsKindleModelItem {
    pub fn all() -> Vec<Self> {
        KindleModel::all()
            .iter()
            .copied()
            .map(|model| Self { model })
            .collect()
    }
}

impl SelectItem for SettingsKindleModelItem {
    type Value = KindleModel;

    fn title(&self) -> SharedString {
        SharedString::from(self.model.label())
    }

    fn render(&self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let detail = if self.model == KindleModel::Auto {
            "Detected".to_owned()
        } else {
            let (w, h) = self.model.dimensions();
            format!("{w}×{h}")
        };
        div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(self.model.label()),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(muted)
                    .child(detail),
            )
    }

    fn value(&self) -> &Self::Value {
        &self.model
    }
}

/// Dropdown item for choosing an optional per-book `KindleModel` override (`None` = global default).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverrideKindleModelItem {
    pub model: Option<KindleModel>,
}

impl OverrideKindleModelItem {
    pub fn all() -> Vec<Self> {
        let mut items = Vec::with_capacity(KindleModel::all().len());
        items.push(Self { model: None });
        for &model in KindleModel::all() {
            if model != KindleModel::Auto {
                items.push(Self { model: Some(model) });
            }
        }
        items
    }
}

impl SelectItem for OverrideKindleModelItem {
    type Value = Option<KindleModel>;

    fn title(&self) -> SharedString {
        match self.model {
            None => SharedString::from("Global default"),
            Some(m) => SharedString::from(m.label()),
        }
    }

    fn render(&self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let (label, detail) = match self.model {
            None => ("Global default", "Inherit".to_owned()),
            Some(m) => {
                let (w, h) = m.dimensions();
                (m.label(), format!("{w}×{h}"))
            }
        };
        div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(div().flex_1().min_w_0().truncate().child(label))
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(muted)
                    .child(detail),
            )
    }

    fn value(&self) -> &Self::Value {
        &self.model
    }
}

/// Dropdown item for choosing a `ReadingPreset` starting template.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadingPresetItem {
    pub preset: ReadingPreset,
}

impl ReadingPresetItem {
    pub fn all() -> Vec<Self> {
        ReadingPreset::all()
            .iter()
            .copied()
            .map(|preset| Self { preset })
            .collect()
    }
}

impl SelectItem for ReadingPresetItem {
    type Value = ReadingPreset;

    fn title(&self) -> SharedString {
        SharedString::from(self.preset.label())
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
                    .child(self.preset.label()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .truncate()
                    .child(self.preset.description()),
            )
    }

    fn value(&self) -> &Self::Value {
        &self.preset
    }
}

/// Built-in catalog of book languages `(iso_code, flag_emoji, display_name)`.
const BUILTIN_LANGUAGES: &[(&str, &str, &str)] = &[
    ("en", "🇺🇸", "English"),
    ("en-GB", "🇬🇧", "English (UK)"),
    ("ja", "🇯🇵", "Japanese"),
    ("fr", "🇫🇷", "French"),
    ("de", "🇩🇪", "German"),
    ("es", "🇪🇸", "Spanish"),
    ("it", "🇮🇹", "Italian"),
    ("pt", "🇵🇹", "Portuguese"),
    ("pt-BR", "🇧🇷", "Portuguese (Brazil)"),
    ("zh", "🇨🇳", "Chinese (Simplified)"),
    ("zh-TW", "🇹🇼", "Chinese (Traditional)"),
    ("ko", "🇰🇷", "Korean"),
    ("ru", "🇷🇺", "Russian"),
    ("nl", "🇳🇱", "Dutch"),
    ("pl", "🇵🇱", "Polish"),
    ("sv", "🇸🇪", "Swedish"),
    ("no", "🇳🇴", "Norwegian"),
    ("da", "🇩🇰", "Danish"),
    ("fi", "🇫🇮", "Finnish"),
    ("tr", "🇹🇷", "Turkish"),
    ("ar", "🇸🇦", "Arabic"),
    ("he", "🇮🇱", "Hebrew"),
    ("hi", "🇮🇳", "Hindi"),
    ("el", "🇬🇷", "Greek"),
    ("cs", "🇨🇿", "Czech"),
    ("uk", "🇺🇦", "Ukrainian"),
    ("vi", "🇻🇳", "Vietnamese"),
    ("th", "🇹🇭", "Thai"),
    ("id", "🇮🇩", "Indonesian"),
    ("ro", "🇷🇴", "Romanian"),
    ("hu", "🇭🇺", "Hungarian"),
    ("ca", "🇪🇸", "Catalan"),
    ("la", "🏛️", "Latin"),
];

/// Normalize common EPUB/ISO-639-2/BCP-47 language tags to match the dropdown catalog when possible.
pub fn canonical_language_code(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let normalized = trimmed.replace('_', "-");
    let lower = normalized.to_ascii_lowercase();
    match lower.as_str() {
        "en" | "en-us" | "eng" => "en".to_owned(),
        "en-gb" | "en-uk" => "en-GB".to_owned(),
        "ja" | "jp" | "jpn" | "ja-jp" => "ja".to_owned(),
        "fr" | "fra" | "fre" | "fr-fr" => "fr".to_owned(),
        "de" | "deu" | "ger" | "de-de" => "de".to_owned(),
        "es" | "spa" | "es-es" => "es".to_owned(),
        "it" | "ita" | "it-it" => "it".to_owned(),
        "pt" | "por" | "pt-pt" => "pt".to_owned(),
        "pt-br" => "pt-BR".to_owned(),
        "zh" | "zho" | "chi" | "zh-cn" | "zh-hans" => "zh".to_owned(),
        "zh-tw" | "zh-hk" | "zh-hant" => "zh-TW".to_owned(),
        "ko" | "kor" | "ko-kr" => "ko".to_owned(),
        "ru" | "rus" | "ru-ru" => "ru".to_owned(),
        "nl" | "nld" | "dut" | "nl-nl" => "nl".to_owned(),
        "pl" | "pol" | "pl-pl" => "pl".to_owned(),
        "sv" | "swe" | "sv-se" => "sv".to_owned(),
        "no" | "nor" | "nb" | "nn" | "nb-no" => "no".to_owned(),
        "da" | "dan" | "da-dk" => "da".to_owned(),
        "fi" | "fin" | "fi-fi" => "fi".to_owned(),
        "tr" | "tur" | "tr-tr" => "tr".to_owned(),
        "ar" | "ara" => "ar".to_owned(),
        "he" | "heb" | "iw" => "he".to_owned(),
        "hi" | "hin" => "hi".to_owned(),
        "el" | "ell" | "gre" => "el".to_owned(),
        "cs" | "ces" | "cze" => "cs".to_owned(),
        "uk" | "ukr" => "uk".to_owned(),
        "vi" | "vie" => "vi".to_owned(),
        "th" | "tha" => "th".to_owned(),
        "id" | "ind" => "id".to_owned(),
        "ro" | "ron" | "rum" => "ro".to_owned(),
        "hu" | "hun" => "hu".to_owned(),
        "ca" | "cat" => "ca".to_owned(),
        "la" | "lat" => "la".to_owned(),
        _ => {
            if let Some((code, _, _)) = BUILTIN_LANGUAGES.iter().find(|(c, _, name)| {
                c.eq_ignore_ascii_case(&normalized) || name.eq_ignore_ascii_case(&normalized)
            }) {
                (*code).to_owned()
            } else {
                normalized
            }
        }
    }
}

/// Format a book language code cleanly with its flag and human name for read-only display.
pub fn format_language_display(raw: &str) -> String {
    let canonical = canonical_language_code(raw);
    if canonical.is_empty() {
        return String::new();
    }
    if let Some((code, flag, name)) = BUILTIN_LANGUAGES
        .iter()
        .find(|(c, _, _)| c.eq_ignore_ascii_case(&canonical))
    {
        format!("{flag} {name} ({code})")
    } else {
        format!("🌐 {canonical}")
    }
}

/// Dropdown item for choosing a book's language with flag emoji, display name, and ISO code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BookLanguageItem {
    pub code: String,
    pub flag: String,
    pub name: String,
}

impl BookLanguageItem {
    pub fn catalog_for(current_raw: &str) -> Vec<Self> {
        let canonical = canonical_language_code(current_raw);
        let mut items: Vec<Self> = BUILTIN_LANGUAGES
            .iter()
            .map(|(code, flag, name)| Self {
                code: (*code).to_owned(),
                flag: (*flag).to_owned(),
                name: (*name).to_owned(),
            })
            .collect();
        if !canonical.is_empty()
            && !items
                .iter()
                .any(|item| item.code.eq_ignore_ascii_case(&canonical))
        {
            items.insert(
                0,
                Self {
                    code: canonical.clone(),
                    flag: "🌐".to_owned(),
                    name: canonical,
                },
            );
        }
        items
    }
}

impl SelectItem for BookLanguageItem {
    type Value = String;

    fn title(&self) -> SharedString {
        SharedString::from(format!("{} {}", self.flag, self.name))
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
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_shrink_0().child(self.flag.clone()))
                    .child(div().flex_1().min_w_0().truncate().child(self.name.clone())),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(muted)
                    .child(self.code.clone()),
            )
    }

    fn value(&self) -> &Self::Value {
        &self.code
    }

    fn matches(&self, query: &str) -> bool {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return true;
        }
        self.name.to_lowercase().contains(&q)
            || self.code.to_lowercase().contains(&q)
            || self.flag.contains(&q)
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

pub(super) fn rgb_to_hsla(c: image::Rgb<u8>) -> Hsla {
    rgba(
        ((u32::from(c.0[0])) << 24)
            | ((u32::from(c.0[1])) << 16)
            | ((u32::from(c.0[2])) << 8)
            | 0xFF,
    )
    .into()
}

pub(super) fn preview_serif_family() -> SharedString {
    #[cfg(target_os = "macos")]
    {
        SharedString::from("Charter")
    }
    #[cfg(target_os = "windows")]
    {
        SharedString::from("Georgia")
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        SharedString::from("serif")
    }
}

struct PreviewWrappedLine {
    words: Vec<String>,
    is_last: bool,
}

pub(super) fn measure_text_px(text: &str, font: &Font, font_size: Pixels, window: &Window) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let run = TextRun {
        len: text.len(),
        font: font.clone(),
        color: black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    f32::from(
        window
            .text_system()
            .layout_line(text, font_size, &[run], None)
            .width,
    )
}

pub(super) fn measure_tracked_word_px(
    word: &str,
    font: &Font,
    font_size: Pixels,
    tracking_px: f32,
    window: &Window,
) -> f32 {
    let base = measure_text_px(word, font, font_size, window);
    if tracking_px > 0.05 {
        let chars = word.chars().count();
        base + tracking_px * chars.saturating_sub(1) as f32
    } else {
        base
    }
}

fn render_tracked_word(
    word: &str,
    tracking_px: f32,
    font_family: &SharedString,
    font_size: Pixels,
    line_height: Pixels,
    bold: bool,
    color: Hsla,
) -> AnyElement {
    if tracking_px <= 0.08 {
        return div()
            .flex_shrink_0()
            .font_family(font_family.clone())
            .text_size(font_size)
            .line_height(line_height)
            .when(bold, |el| el.font_weight(FontWeight::BOLD))
            .text_color(color)
            .whitespace_nowrap()
            .child(word.to_owned())
            .into_any_element();
    }
    div()
        .flex_shrink_0()
        .flex()
        .items_baseline()
        .gap(px(tracking_px))
        .children(word.chars().map(|ch| {
            div()
                .font_family(font_family.clone())
                .text_size(font_size)
                .line_height(line_height)
                .when(bold, |el| el.font_weight(FontWeight::BOLD))
                .text_color(color)
                .child(ch.to_string())
        }))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn wrap_preview_paragraph(
    text: &str,
    first_w: f32,
    body_w: f32,
    narrow_rows: usize,
    font: &Font,
    font_size: Pixels,
    tracking_px: f32,
    window: &Window,
) -> Vec<PreviewWrappedLine> {
    let space_w = (measure_text_px(" ", font, font_size, window) + tracking_px.max(0.0)).max(2.0);
    let mut lines: Vec<Vec<String>> = Vec::new();
    let mut cur: Vec<String> = Vec::new();
    let mut cur_w = 0.0f32;

    let limit_for = |row: usize| if row < narrow_rows { first_w } else { body_w };

    for word in text.split_whitespace() {
        let word_w = measure_tracked_word_px(word, font, font_size, tracking_px, window);
        let limit = limit_for(lines.len());
        if cur.is_empty() {
            cur.push(word.to_owned());
            cur_w = word_w;
        } else if cur_w + space_w + word_w <= limit + 0.5 {
            cur.push(word.to_owned());
            cur_w += space_w + word_w;
        } else {
            lines.push(std::mem::take(&mut cur));
            cur.push(word.to_owned());
            cur_w = word_w;
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }

    let total = lines.len();
    lines
        .into_iter()
        .enumerate()
        .map(|(idx, words)| PreviewWrappedLine {
            words,
            is_last: idx + 1 == total,
        })
        .collect()
}

/// Live native-vector Kindle e-ink typography preview entity with authentic per-model
/// hardware frames (Paperwhite, Scribe, Basic). Uses real system serif/sans/monospace
/// vector fonts via GPUI's text engine rather than a pixelated bitmap renderer.
pub struct CachedTypographyPreviewView {
    config: TypographyConfig,
    options: PreviewRenderOptions,
}

impl CachedTypographyPreviewView {
    pub fn new() -> Self {
        Self {
            config: TypographyConfig::default(),
            options: PreviewRenderOptions::default(),
        }
    }

    pub fn set_preview(
        &mut self,
        config: TypographyConfig,
        options: PreviewRenderOptions,
        cx: &mut Context<Self>,
    ) {
        if self.config != config || self.options != options {
            self.config = config;
            self.options = options;
            cx.notify();
        }
    }

    pub fn cache_style() -> StyleRefinement {
        let mut s = StyleRefinement::default();
        s.size.width = Some(px(268.).into());
        s.size.height = Some(px(344.).into());
        s.flex_shrink = Some(0.0);
        s
    }
}

impl Render for CachedTypographyPreviewView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let config = &self.config;
        let opts = &self.options;
        let css = parse_custom_css_overrides(&config.custom_css);

        let mut palette = LivePalette::from_theme(opts.theme);
        if let Some(bg) = css.body_bg {
            palette.paper = bg;
        }
        if let Some(c) = css.body_color {
            palette.ink = c;
            palette.heading_ink = c;
            palette.code_ink = c;
        }
        if let Some(c) = css.para_color {
            palette.ink = c;
        }
        if css.body_bg.is_some() || css.body_color.is_some() {
            palette.muted = mix_rgb(palette.ink, palette.paper, 0.56);
            palette.border = mix_rgb(palette.ink, palette.paper, 0.18);
            if css.body_bg.is_some() {
                palette.code_bg = mix_rgb(palette.ink, palette.paper, 0.06);
            }
        }
        if let Some(c) = css.heading_color {
            palette.heading_ink = c;
        }
        if let Some(c) = css.para_bg {
            palette.para_bg = Some(c);
        }
        if let Some(c) = css.code_bg {
            palette.code_bg = c;
        }
        if let Some(c) = css.code_color {
            palette.code_ink = c;
        }

        let paper_color = rgb_to_hsla(palette.paper);
        let ink_color = rgb_to_hsla(palette.ink);
        let muted_color = rgb_to_hsla(palette.muted);
        let code_bg_color = rgb_to_hsla(palette.code_bg);
        let border_color = rgb_to_hsla(palette.border);
        let heading_color = rgb_to_hsla(palette.heading_ink);
        let code_ink_color = rgb_to_hsla(palette.code_ink);
        let chrome_rule_color = rgb_to_hsla(mix_rgb(palette.border, palette.paper, 0.65));

        // Authentic per-model screen & bezel geometry
        let (screen_w, screen_h, base_pad_x, base_font_px) = match opts.viewport {
            PreviewViewport::Paperwhite => (224.0f32, 299.0f32, 16.0f32, 8.6f32),
            PreviewViewport::Scribe => (228.0f32, 304.0f32, 18.0f32, 8.2f32),
            PreviewViewport::Basic => (190.0f32, 256.0f32, 13.0f32, 8.2f32),
        };

        let body_family: SharedString = match config.preset {
            ReadingPreset::Modern | ReadingPreset::Accessible => cx.theme().font_family.clone(),
            ReadingPreset::Publisher
            | ReadingPreset::Novel
            | ReadingPreset::Compact
            | ReadingPreset::Technical => preview_serif_family(),
        };
        let mono_family = cx.theme().mono_font_family.clone();

        let body_font = Font {
            family: body_family.clone(),
            weight: FontWeight::NORMAL,
            ..Default::default()
        };
        let heading_font = Font {
            family: body_family.clone(),
            weight: FontWeight::BOLD,
            ..Default::default()
        };

        let font_scale_pct = opts.font_scale_pct.clamp(75, 150) as f32 / 100.0;
        let compact_mult = if config.preset == ReadingPreset::Compact {
            0.92f32
        } else {
            1.0f32
        };
        let css_font_mult = css.font_size_mult.unwrap_or(1.0);
        let body_px =
            (base_font_px * font_scale_pct * compact_mult * css_font_mult).clamp(6.2, 15.0);
        let em_px = body_px;

        let ml_extra = css
            .margin_left
            .map_or(0.0, |l| l.to_px(em_px, screen_w))
            .clamp(-base_pad_x * 0.5, screen_w * 0.22);
        let mr_extra = css
            .margin_right
            .map_or(0.0, |l| l.to_px(em_px, screen_w))
            .clamp(-base_pad_x * 0.5, screen_w * 0.22);
        let pad_left = (base_pad_x + ml_extra).clamp(7.0, screen_w * 0.34);
        let pad_right = (base_pad_x + mr_extra).clamp(7.0, screen_w * 0.34);
        let content_w = (screen_w - pad_left - pad_right).max(80.0);

        let line_height_ratio = css.line_height.unwrap_or_else(|| {
            config
                .effective_line_height_pct()
                .map_or(1.45, |pct| pct as f32 / 100.0)
        });
        let line_step_px = (body_px * line_height_ratio).max(body_px * 1.15);

        let para_gap_px = if let Some(len) = css.margin_bottom {
            len.to_px(em_px, content_w).clamp(0.0, em_px * 2.5)
        } else {
            let eff_ps = if config.is_noop()
                || (config.preset == ReadingPreset::Publisher && config.paragraph_spacing_pct == 0)
            {
                30u16
            } else {
                config.effective_paragraph_spacing_pct()
            };
            (eff_ps as f32 / 100.0) * em_px
        };

        let indent_px = if let Some(len) = css.text_indent {
            len.to_px(em_px, content_w).clamp(0.0, content_w * 0.32)
        } else {
            let eff_pi = if config.is_noop()
                || (config.preset == ReadingPreset::Publisher && config.paragraph_indent_pct == 0)
            {
                100u16
            } else {
                config.effective_paragraph_indent_pct()
            };
            ((eff_pi as f32 / 100.0) * em_px).clamp(0.0, content_w * 0.32)
        };

        let text_align = css.text_align.unwrap_or(match config.justify_text {
            Some(true) | None => LiveTextAlign::Justify,
            Some(false) => LiveTextAlign::Left,
        });

        let tracking_em = css
            .letter_spacing_em
            .unwrap_or(config.effective_letter_spacing_milli_em() as f32 / 1000.0);
        let tracking_px = (tracking_em * em_px).clamp(0.0, 2.5);

        let fallback_excerpt;
        let excerpt = match opts.custom_excerpt.as_ref() {
            Some(ex) if !ex.paragraphs.is_empty() || !ex.chapter_title.trim().is_empty() => ex,
            _ => {
                fallback_excerpt = default_live_excerpt();
                &fallback_excerpt
            }
        };

        let book_title = if excerpt.book_title.trim().is_empty() {
            "Kindle Preview"
        } else {
            excerpt.book_title.trim()
        };

        let header_h = 18.0f32;
        let footer_h = 18.0f32;
        let body_avail_h = (screen_h - header_h - footer_h - 10.0).max(60.0);

        let code_lines: Vec<String> = excerpt
            .code_sample
            .as_deref()
            .map(|raw| {
                raw.lines()
                    .map(|l| l.replace('\t', "  "))
                    .filter(|l| !l.trim().is_empty())
                    .take(3)
                    .collect()
            })
            .unwrap_or_default();
        let code_scale_mult = config.effective_code_scale_pct() as f32 / 100.0;
        let css_code_mult = css.code_font_size_mult.unwrap_or(1.0);
        let code_px = (body_px * code_scale_mult * css_code_mult * 0.88).clamp(5.4, 12.0);
        let code_lh_px = (code_px * 1.38).max(7.2);
        let code_pad_y = if config.preset == ReadingPreset::Technical {
            6.0f32
        } else {
            5.0f32
        };
        let code_box_h = if code_lines.is_empty() {
            0.0
        } else {
            code_pad_y * 2.0 + code_lines.len() as f32 * code_lh_px + 4.0
        };

        let mut body_children: Vec<AnyElement> = Vec::new();
        let mut used_h = 0.0f32;

        // Chapter heading
        let chapter_title = excerpt.chapter_title.trim();
        if !chapter_title.is_empty() {
            let heading_px = (body_px * 1.28).clamp(8.0, 16.0);
            let heading_lh = heading_px * 1.25;
            let title_align = css.heading_align.unwrap_or(
                if matches!(
                    config.preset,
                    ReadingPreset::Publisher | ReadingPreset::Novel | ReadingPreset::Compact
                ) {
                    LiveTextAlign::Center
                } else {
                    LiveTextAlign::Left
                },
            );
            let heading_lines = wrap_preview_paragraph(
                chapter_title,
                content_w,
                content_w,
                0,
                &heading_font,
                px(heading_px),
                tracking_px * 0.4,
                window,
            );
            let visible_heading: Vec<_> = heading_lines.into_iter().take(2).collect();
            let heading_block_h = visible_heading.len() as f32 * heading_lh;
            let justify_align = match title_align {
                LiveTextAlign::Center => Some("center"),
                LiveTextAlign::Right => Some("right"),
                LiveTextAlign::Left | LiveTextAlign::Justify => None,
            };

            let mut heading_col = div().w_full().flex().flex_col();
            for line in visible_heading {
                let text = line.words.join(" ");
                heading_col = heading_col.child(
                    div()
                        .w_full()
                        .font_family(body_family.clone())
                        .text_size(px(heading_px))
                        .line_height(px(heading_lh))
                        .font_weight(FontWeight::BOLD)
                        .text_color(heading_color)
                        .when(justify_align == Some("center"), |el| el.text_center())
                        .when(justify_align == Some("right"), |el| el.text_right())
                        .child(text),
                );
            }

            let rule_row = div()
                .w_full()
                .mt(px(3.))
                .mb(px((em_px * 0.75).clamp(4.0, 10.0)))
                .flex()
                .when(justify_align == Some("center"), |el| el.justify_center())
                .when(justify_align == Some("right"), |el| el.justify_end())
                .child(div().w(px(28.)).h(px(1.)).bg(border_color));

            body_children.push(heading_col.into_any_element());
            body_children.push(rule_row.into_any_element());
            used_h += heading_block_h + 4.0 + (em_px * 0.75).clamp(4.0, 10.0);
        }

        let max_para_y = if code_lines.is_empty() {
            body_avail_h
        } else {
            (body_avail_h - code_box_h - 6.0).max(used_h + line_step_px * 3.0)
        };

        let render_word_line = |line: &PreviewWrappedLine,
                                avail_w: f32,
                                pad_l: f32,
                                align: LiveTextAlign|
         -> AnyElement {
            let justified =
                align == LiveTextAlign::Justify && !line.is_last && line.words.len() > 1;
            let mut row = div()
                .w(px(avail_w))
                .when(pad_l > 0.1, |el| el.ml(px(pad_l)))
                .h(px(line_step_px))
                .flex()
                .items_center()
                .overflow_hidden();

            if justified {
                row = row.justify_between().children(line.words.iter().map(|w| {
                    render_tracked_word(
                        w,
                        tracking_px,
                        &body_family,
                        px(body_px),
                        px(line_step_px),
                        false,
                        ink_color,
                    )
                }));
            } else {
                let space_gap = (body_px * 0.27 + tracking_px).max(2.0);
                row = row
                    .gap(px(space_gap))
                    .when(align == LiveTextAlign::Center, |el| el.justify_center())
                    .when(align == LiveTextAlign::Right, |el| el.justify_end())
                    .children(line.words.iter().map(|w| {
                        render_tracked_word(
                            w,
                            tracking_px,
                            &body_family,
                            px(body_px),
                            px(line_step_px),
                            false,
                            ink_color,
                        )
                    }));
            }
            row.into_any_element()
        };

        // Body paragraphs
        for (p_idx, raw_para) in excerpt.paragraphs.iter().enumerate() {
            let para = raw_para.trim();
            if para.is_empty() || used_h + line_step_px > max_para_y {
                continue;
            }
            let use_drop_cap = p_idx == 0 && config.drop_caps;
            let (drop_cap_char, body_text) = if use_drop_cap {
                split_drop_cap_char(para)
            } else {
                (None, para)
            };

            if let Some(dc) = drop_cap_char {
                let drop_lines = if line_step_px >= 14.0 { 2usize } else { 3usize };
                let drop_h = (drop_lines as f32 * line_step_px - 2.0).clamp(18.0, 44.0);
                let drop_w = (drop_h * 0.86).clamp(16.0, content_w * 0.28);
                let inset = drop_w + 5.0;
                let narrow_w = (content_w - inset).max(40.0);
                let lines = wrap_preview_paragraph(
                    body_text,
                    narrow_w,
                    content_w,
                    drop_lines,
                    &body_font,
                    px(body_px),
                    tracking_px,
                    window,
                );
                let max_vis = ((max_para_y - used_h) / line_step_px).floor().max(0.0) as usize;
                let visible = lines.len().min(max_vis);
                if visible == 0 {
                    break;
                }
                let dc_bg = rgb_to_hsla(mix_rgb(palette.code_bg, palette.paper, 0.55));
                let dc_font_px = (drop_h * 0.78).clamp(14.0, 34.0);
                let top_count = visible.min(drop_lines);

                let top_block = div()
                    .w_full()
                    .flex()
                    .items_start()
                    .gap(px(5.))
                    .child(
                        div()
                            .w(px(drop_w))
                            .h(px(drop_h))
                            .flex_shrink_0()
                            .rounded(px(2.))
                            .border_1()
                            .border_color(border_color)
                            .bg(dc_bg)
                            .flex()
                            .items_center()
                            .justify_center()
                            .font_family(body_family.clone())
                            .font_weight(FontWeight::BOLD)
                            .text_size(px(dc_font_px))
                            .line_height(px(drop_h))
                            .text_color(ink_color)
                            .child(dc.to_ascii_uppercase().to_string()),
                    )
                    .child(
                        div().flex_1().min_w_0().flex().flex_col().children(
                            lines
                                .iter()
                                .take(top_count)
                                .map(|line| render_word_line(line, narrow_w, 0.0, text_align)),
                        ),
                    );

                let mut para_box = div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .when_some(palette.para_bg, |el, pbg| {
                        el.rounded(px(2.)).bg(rgb_to_hsla(pbg))
                    })
                    .child(top_block)
                    .children(
                        lines
                            .iter()
                            .skip(top_count)
                            .take(visible - top_count)
                            .map(|line| render_word_line(line, content_w, 0.0, text_align)),
                    );
                if para_gap_px > 0.2 {
                    para_box = para_box.mb(px(para_gap_px));
                }
                body_children.push(para_box.into_any_element());
                used_h += (visible as f32 * line_step_px).max(drop_h) + para_gap_px;
            } else {
                let use_indent = matches!(text_align, LiveTextAlign::Left | LiveTextAlign::Justify)
                    && indent_px > 0.5;
                let first_w = if use_indent {
                    (content_w - indent_px).max(40.0)
                } else {
                    content_w
                };
                let lines = wrap_preview_paragraph(
                    body_text,
                    first_w,
                    content_w,
                    usize::from(use_indent),
                    &body_font,
                    px(body_px),
                    tracking_px,
                    window,
                );
                let max_vis = ((max_para_y - used_h) / line_step_px).floor().max(0.0) as usize;
                let visible = lines.len().min(max_vis);
                if visible == 0 {
                    break;
                }
                let mut para_box = div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .when_some(palette.para_bg, |el, pbg| {
                        el.rounded(px(2.)).bg(rgb_to_hsla(pbg))
                    })
                    .children(lines.iter().take(visible).enumerate().map(|(idx, line)| {
                        let (w, ml) = if idx == 0 && use_indent {
                            (first_w, indent_px)
                        } else {
                            (content_w, 0.0)
                        };
                        render_word_line(line, w, ml, text_align)
                    }));
                if para_gap_px > 0.2 {
                    para_box = para_box.mb(px(para_gap_px));
                }
                body_children.push(para_box.into_any_element());
                used_h += visible as f32 * line_step_px + para_gap_px;
            }
        }

        // Optional bordered monospace code block
        if !code_lines.is_empty() && used_h + code_box_h <= body_avail_h + 4.0 {
            let is_tech = config.preset == ReadingPreset::Technical;
            let code_card = div()
                .w_full()
                .mt(px(2.))
                .rounded(px(3.))
                .border_1()
                .border_color(if is_tech { muted_color } else { border_color })
                .bg(code_bg_color)
                .px(px(6.))
                .py(px(code_pad_y))
                .overflow_hidden()
                .flex()
                .flex_col()
                .children(code_lines.iter().map(|line| {
                    div()
                        .w_full()
                        .font_family(mono_family.clone())
                        .text_size(px(code_px))
                        .line_height(px(code_lh_px))
                        .text_color(code_ink_color)
                        .truncate()
                        .child(line.clone())
                }));
            body_children.push(code_card.into_any_element());
        }

        // Inner E-Ink screen surface
        let screen = div()
            .w(px(screen_w))
            .h(px(screen_h))
            .flex_shrink_0()
            .bg(paper_color)
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                // Running header
                div()
                    .w_full()
                    .h(px(header_h))
                    .flex_shrink_0()
                    .pl(px(pad_left))
                    .pr(px(pad_right))
                    .flex()
                    .flex_col()
                    .justify_end()
                    .child(
                        div()
                            .w_full()
                            .text_center()
                            .truncate()
                            .font_family(body_family.clone())
                            .text_size(px(6.5))
                            .line_height(px(9.0))
                            .text_color(muted_color)
                            .mb(px(2.5))
                            .child(book_title.to_owned()),
                    )
                    .child(div().w_full().h(px(1.)).bg(chrome_rule_color)),
            )
            .child(
                // Reading body
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .pt(px(6.))
                    .pb(px(4.))
                    .pl(px(pad_left))
                    .pr(px(pad_right))
                    .flex()
                    .flex_col()
                    .children(body_children),
            )
            .child(
                // Bottom Kindle location / progress bar
                div()
                    .w_full()
                    .h(px(footer_h))
                    .flex_shrink_0()
                    .pl(px(pad_left))
                    .pr(px(pad_right))
                    .flex()
                    .flex_col()
                    .justify_start()
                    .child(div().w_full().h(px(1.)).bg(chrome_rule_color))
                    .child(
                        div()
                            .flex_1()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .font_family(cx.theme().font_family.clone())
                                    .text_size(px(6.5))
                                    .text_color(muted_color)
                                    .child("Loc 142 of 3840 · 4%"),
                            )
                            .child(
                                div()
                                    .w(px(28.))
                                    .h(px(2.))
                                    .rounded_full()
                                    .bg(border_color)
                                    .overflow_hidden()
                                    .child(div().w(px(6.)).h_full().bg(muted_color)),
                            ),
                    ),
            );

        // Model-accurate physical Kindle hardware frame
        let chassis_bg = rgb(0x18191C);
        let chassis_border = rgb(0x32343A);
        let wordmark_color = hsla(0., 0., 1., 0.30);

        let device_frame: AnyElement = match opts.viewport {
            PreviewViewport::Paperwhite => {
                // Kindle Paperwhite: flush matte black front glass, slim symmetric top/sides,
                // signature bottom chin with centered `kindle` wordmark.
                div()
                    .rounded(px(15.))
                    .border_1()
                    .border_color(chassis_border)
                    .bg(chassis_bg)
                    .shadow_md()
                    .pt(px(10.))
                    .px(px(10.))
                    .pb(px(0.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(
                        div()
                            .rounded(px(2.))
                            .overflow_hidden()
                            .border_1()
                            .border_color(hsla(0., 0., 1., 0.06))
                            .child(screen),
                    )
                    .child(
                        div()
                            .h(px(24.))
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .text_size(px(8.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(wordmark_color)
                                    .child("kindle"),
                            ),
                    )
                    .into_any_element()
            }
            PreviewViewport::Scribe => {
                // Kindle Scribe: signature wide asymmetric left grip bezel for pen/hand hold,
                // slim top/right/bottom flush bezels, sleek metallic graphite outer rim.
                div()
                    .rounded(px(12.))
                    .border_1()
                    .border_color(rgb(0x454850))
                    .bg(chassis_bg)
                    .shadow_md()
                    .py(px(9.))
                    .pr(px(9.))
                    .pl(px(24.))
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .rounded(px(2.))
                            .overflow_hidden()
                            .border_1()
                            .border_color(hsla(0., 0., 1., 0.07))
                            .child(screen),
                    )
                    .into_any_element()
            }
            PreviewViewport::Basic => {
                // Kindle Basic (6"): compact footprint, thicker bezel, recessed non-flush screen well,
                // bottom chin with `kindle` wordmark.
                div()
                    .rounded(px(13.))
                    .border_1()
                    .border_color(chassis_border)
                    .bg(rgb(0x1D1F22))
                    .shadow_md()
                    .pt(px(12.))
                    .px(px(12.))
                    .pb(px(0.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(
                        // Recessed screen bevel
                        div()
                            .p(px(2.))
                            .rounded(px(3.))
                            .bg(rgb(0x0D0E10))
                            .border_1()
                            .border_color(rgb(0x2B2D32))
                            .child(div().rounded(px(1.)).overflow_hidden().child(screen)),
                    )
                    .child(
                        div()
                            .h(px(24.))
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .text_size(px(8.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(wordmark_color)
                                    .child("kindle"),
                            ),
                    )
                    .into_any_element()
            }
        };

        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(device_frame)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn language_catalog_canonicalizes_common_tags_and_preserves_custom_codes() {
        assert_eq!(canonical_language_code("en-US"), "en");
        assert_eq!(canonical_language_code("eng"), "en");
        assert_eq!(canonical_language_code("jpn"), "ja");
        assert_eq!(canonical_language_code("zh_CN"), "zh");
        assert_eq!(canonical_language_code("zh-Hant"), "zh-TW");
        assert_eq!(canonical_language_code("pt_BR"), "pt-BR");
        assert_eq!(canonical_language_code("eo"), "eo");
        assert_eq!(canonical_language_code("   "), "");

        assert_eq!(format_language_display("en-US"), "🇺🇸 English (en)");
        assert_eq!(format_language_display("ja"), "🇯🇵 Japanese (ja)");
        assert_eq!(format_language_display("eo"), "🌐 eo");
        assert_eq!(format_language_display(""), "");

        let standard = BookLanguageItem::catalog_for("en-US");
        assert!(standard.iter().any(|item| item.code == "en"));
        assert!(
            standard
                .iter()
                .find(|item| item.code == "ja")
                .is_some_and(|item| item.matches("japan") && item.matches("ja"))
        );

        let custom = BookLanguageItem::catalog_for("eo");
        assert_eq!(custom[0].code, "eo");
        assert_eq!(custom[0].flag, "🌐");
    }
}
