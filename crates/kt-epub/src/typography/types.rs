use image::Rgb;
use serde::{Deserialize, Serialize};

/// Target Kindle screen viewport for the live typography preview canvas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PreviewViewport {
    #[default]
    Paperwhite,
    Scribe,
    Basic,
}

const ALL_PREVIEW_VIEWPORTS: [PreviewViewport; 3] = [
    PreviewViewport::Paperwhite,
    PreviewViewport::Scribe,
    PreviewViewport::Basic,
];

impl PreviewViewport {
    pub const fn all() -> &'static [Self] {
        &ALL_PREVIEW_VIEWPORTS
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Paperwhite => "Paperwhite",
            Self::Scribe => "Scribe",
            Self::Basic => "Basic",
        }
    }

    pub const fn canvas_size(self) -> (u32, u32) {
        match self {
            Self::Paperwhite => (420, 560),
            Self::Scribe => (465, 620),
            Self::Basic => (390, 526),
        }
    }
}

/// Authentic Kindle E-Ink display theme for the live typography preview.
#[allow(clippy::enum_variant_names)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PreviewTheme {
    #[default]
    EInkLight,
    EInkWarm,
    EInkDark,
}

const ALL_PREVIEW_THEMES: [PreviewTheme; 3] = [
    PreviewTheme::EInkLight,
    PreviewTheme::EInkWarm,
    PreviewTheme::EInkDark,
];

impl PreviewTheme {
    pub const fn all() -> &'static [Self] {
        &ALL_PREVIEW_THEMES
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::EInkLight => "E-Ink Light",
            Self::EInkWarm => "Warm Light",
            Self::EInkDark => "Dark Mode",
        }
    }
}

/// Book content excerpt rendered inside the live Kindle viewport preview.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveBookExcerpt {
    pub book_title: String,
    pub chapter_title: String,
    pub paragraphs: Vec<String>,
    pub code_sample: Option<String>,
}

/// Options controlling viewport size, E-Ink theme, font scale, and book excerpt for live preview rendering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewRenderOptions {
    pub viewport: PreviewViewport,
    pub theme: PreviewTheme,
    pub font_scale_pct: u16,
    pub custom_excerpt: Option<LiveBookExcerpt>,
}

impl Default for PreviewRenderOptions {
    fn default() -> Self {
        Self {
            viewport: PreviewViewport::Paperwhite,
            theme: PreviewTheme::EInkLight,
            font_scale_pct: 100,
            custom_excerpt: None,
        }
    }
}

/// Flattened Table of Contents entry extracted from an EPUB archive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TocEntry {
    pub title: String,
    pub href: String,
    pub depth: usize,
}

#[derive(Clone, Copy)]
pub struct LivePalette {
    pub paper: Rgb<u8>,
    pub ink: Rgb<u8>,
    pub muted: Rgb<u8>,
    pub code_bg: Rgb<u8>,
    pub border: Rgb<u8>,
    pub para_bg: Option<Rgb<u8>>,
    pub heading_ink: Rgb<u8>,
    pub code_ink: Rgb<u8>,
}

impl LivePalette {
    pub const fn from_theme(theme: PreviewTheme) -> Self {
        match theme {
            PreviewTheme::EInkLight => Self {
                paper: Rgb([0xF4, 0xF3, 0xEE]),
                ink: Rgb([0x1C, 0x1C, 0x1A]),
                muted: Rgb([0x6E, 0x6C, 0x65]),
                code_bg: Rgb([0xEA, 0xE8, 0xE0]),
                border: Rgb([0xD4, 0xD1, 0xC7]),
                para_bg: None,
                heading_ink: Rgb([0x1C, 0x1C, 0x1A]),
                code_ink: Rgb([0x1C, 0x1C, 0x1A]),
            },
            PreviewTheme::EInkWarm => Self {
                paper: Rgb([0xF3, 0xE7, 0xD0]),
                ink: Rgb([0x26, 0x1E, 0x14]),
                muted: Rgb([0x78, 0x68, 0x52]),
                code_bg: Rgb([0xE8, 0xD8, 0xBC]),
                border: Rgb([0xD3, 0xBF, 0x9E]),
                para_bg: None,
                heading_ink: Rgb([0x26, 0x1E, 0x14]),
                code_ink: Rgb([0x26, 0x1E, 0x14]),
            },
            PreviewTheme::EInkDark => Self {
                paper: Rgb([0x14, 0x14, 0x14]),
                ink: Rgb([0xE4, 0xE2, 0xDC]),
                muted: Rgb([0x8E, 0x8C, 0x85]),
                code_bg: Rgb([0x1F, 0x1F, 0x1D]),
                border: Rgb([0x35, 0x35, 0x32]),
                para_bg: None,
                heading_ink: Rgb([0xE4, 0xE2, 0xDC]),
                code_ink: Rgb([0xE4, 0xE2, 0xDC]),
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveTextAlign {
    Left,
    Right,
    Center,
    Justify,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CssLength {
    Em(f32),
    Px(f32),
    Pct(f32),
}

impl CssLength {
    pub fn to_px(self, base_em_px: f32, container_w: f32) -> f32 {
        match self {
            Self::Em(v) => v * base_em_px,
            Self::Px(px) => px,
            Self::Pct(pct) => (pct / 100.0) * container_w,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CustomCssOverrides {
    pub line_height: Option<f32>,
    pub text_indent: Option<CssLength>,
    pub margin_bottom: Option<CssLength>,
    pub text_align: Option<LiveTextAlign>,
    pub letter_spacing_em: Option<f32>,
    pub font_size_mult: Option<f32>,
    pub body_color: Option<Rgb<u8>>,
    pub para_color: Option<Rgb<u8>>,
    pub body_bg: Option<Rgb<u8>>,
    pub para_bg: Option<Rgb<u8>>,
    pub margin_left: Option<CssLength>,
    pub margin_right: Option<CssLength>,
    pub heading_align: Option<LiveTextAlign>,
    pub heading_color: Option<Rgb<u8>>,
    pub code_font_size_mult: Option<f32>,
    pub code_bg: Option<Rgb<u8>>,
    pub code_color: Option<Rgb<u8>>,
}

impl CustomCssOverrides {
    pub fn merged_with(&self, overlay: &Self) -> Self {
        Self {
            line_height: overlay.line_height.or(self.line_height),
            text_indent: overlay.text_indent.or(self.text_indent),
            margin_bottom: overlay.margin_bottom.or(self.margin_bottom),
            text_align: overlay.text_align.or(self.text_align),
            letter_spacing_em: overlay.letter_spacing_em.or(self.letter_spacing_em),
            font_size_mult: overlay.font_size_mult.or(self.font_size_mult),
            body_color: overlay.body_color.or(self.body_color),
            para_color: overlay.para_color.or(self.para_color),
            body_bg: overlay.body_bg.or(self.body_bg),
            para_bg: overlay.para_bg.or(self.para_bg),
            margin_left: overlay.margin_left.or(self.margin_left),
            margin_right: overlay.margin_right.or(self.margin_right),
            heading_align: overlay.heading_align.or(self.heading_align),
            heading_color: overlay.heading_color.or(self.heading_color),
            code_font_size_mult: overlay.code_font_size_mult.or(self.code_font_size_mult),
            code_bg: overlay.code_bg.or(self.code_bg),
            code_color: overlay.code_color.or(self.code_color),
        }
    }
}

pub fn default_live_excerpt() -> LiveBookExcerpt {
    LiveBookExcerpt {
        book_title: "The Art of Readable Type".to_owned(),
        chapter_title: "Chapter I — On Quiet Pages".to_owned(),
        paragraphs: vec![
            "Through the tall library windows the late afternoon light fell across open folios, revealing how measured leading and balanced margins turn dense prose into calm, effortless reading.".to_owned(),
            "Every adjustment to indentation, paragraph spacing, and tracking reshapes the rhythm of a page. On high-contrast e-ink glass, subtle restraint matters far more than ornament.".to_owned(),
            "When technical passages appear beside literary text, crisp monospace blocks preserve alignment without interrupting the steady cadence of the surrounding narrative.".to_owned(),
        ],
        code_sample: Some(
            "fn layout_line(em: f32, lh: f32) -> f32 {\n    (em * lh).clamp(12.0, 36.0)\n}"
                .to_owned(),
        ),
    }
}

pub fn mix_rgb(a: Rgb<u8>, b: Rgb<u8>, weight_a: f32) -> Rgb<u8> {
    let wa = weight_a.clamp(0.0, 1.0);
    let wb = 1.0 - wa;
    Rgb([
        (a.0[0] as f32 * wa + b.0[0] as f32 * wb).round() as u8,
        (a.0[1] as f32 * wa + b.0[1] as f32 * wb).round() as u8,
        (a.0[2] as f32 * wa + b.0[2] as f32 * wb).round() as u8,
    ])
}

pub fn split_drop_cap_char(para: &str) -> (Option<char>, &str) {
    let trimmed = para.trim_start();
    for (idx, ch) in trimmed.char_indices() {
        if ch.is_alphanumeric() {
            let after = &trimmed[idx + ch.len_utf8()..];
            return (Some(ch), after);
        }
        if idx > 4 {
            break;
        }
    }
    (None, trimmed)
}
