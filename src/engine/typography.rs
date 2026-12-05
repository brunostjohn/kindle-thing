#[cfg(test)]
use crate::engine::images::encode_opaque_jpeg_rgb;
#[cfg(test)]
use anyhow::Result;
use image::{Rgb, RgbImage};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;

pub const DEFAULT_CODE_SCALE_PCT: u16 = 92;
pub const MIN_LINE_HEIGHT_PCT: u16 = 110;
pub const MAX_LINE_HEIGHT_PCT: u16 = 220;
pub const MAX_PARAGRAPH_SPACING_PCT: u16 = 150;
pub const MAX_PARAGRAPH_INDENT_PCT: u16 = 250;
pub const MAX_LETTER_SPACING_MILLI_EM: u16 = 250;
pub const MIN_CODE_SCALE_PCT: u16 = 70;
pub const MAX_CODE_SCALE_PCT: u16 = 115;
pub const MAX_CUSTOM_CSS_BYTES: usize = 32 * 1024;

pub const PREVIEW_WIDTH: u32 = 340;
pub const PREVIEW_HEIGHT: u32 = 210;

/// Built-in reflowable typography presets for Kindle KFX compilation.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReadingPreset {
    #[default]
    Publisher,
    Novel,
    Modern,
    Compact,
    Accessible,
    Technical,
}

const ALL_PRESETS: [ReadingPreset; 6] = [
    ReadingPreset::Publisher,
    ReadingPreset::Novel,
    ReadingPreset::Modern,
    ReadingPreset::Compact,
    ReadingPreset::Accessible,
    ReadingPreset::Technical,
];

impl ReadingPreset {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Publisher => "publisher",
            Self::Novel => "novel",
            Self::Modern => "modern",
            Self::Compact => "compact",
            Self::Accessible => "accessible",
            Self::Technical => "technical",
        }
    }

    pub const fn label(&self) -> &'static str {
        match self {
            Self::Publisher => "Publisher",
            Self::Novel => "Novel",
            Self::Modern => "Modern",
            Self::Compact => "Compact",
            Self::Accessible => "Accessible",
            Self::Technical => "Technical",
        }
    }

    pub const fn description(&self) -> &'static str {
        match self {
            Self::Publisher => "Preserves the book's original stylesheet unchanged.",
            Self::Novel => "Classic fiction with indented justified paragraphs and drop caps.",
            Self::Modern => {
                "Left-aligned prose with open paragraph spacing for essays and non-fiction."
            }
            Self::Compact => "High-density print layout with tighter leading and compact scale.",
            Self::Accessible => {
                "Generous line height, open spacing, subtle tracking, and ragged-right lines."
            }
            Self::Technical => "Left-aligned prose paired with bordered monospace code blocks.",
        }
    }

    pub const fn all() -> &'static [Self] {
        &ALL_PRESETS
    }
}

fn default_code_scale() -> u16 {
    DEFAULT_CODE_SCALE_PCT
}

/// User-configurable typography overrides and custom CSS injected into reflowable KFX books.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct TypographyConfig {
    #[serde(default)]
    pub preset: ReadingPreset,
    /// Line height as a percentage of font size (`0` = publisher default, otherwise clamped `110..=220`).
    #[serde(default)]
    pub line_height_pct: u16,
    /// Paragraph bottom spacing in hundredths of an `em` (`0..=150`, e.g. `65` = `0.65em`).
    #[serde(default)]
    pub paragraph_spacing_pct: u16,
    /// First-line paragraph indent in hundredths of an `em` (`0..=250`, e.g. `120` = `1.20em`).
    #[serde(default)]
    pub paragraph_indent_pct: u16,
    /// Enable decorative drop caps on chapter opening paragraphs (`p.chapter-lead::first-letter`).
    #[serde(default)]
    pub drop_caps: bool,
    /// Override paragraph alignment: `None` = publisher default, `Some(true)` = justify, `Some(false)` = left.
    #[serde(default)]
    pub justify_text: Option<bool>,
    /// Extra letter spacing in thousandths of an `em` (`0` = none, e.g. `30` = `0.03em`).
    #[serde(default)]
    pub letter_spacing_milli_em: u16,
    /// Monospace code font size percentage relative to body text (default `92`, clamped `70..=115`).
    #[serde(default = "default_code_scale")]
    pub code_font_scale_pct: u16,
    /// Additional user CSS appended after preset rules (sanitized and capped at 32 KiB).
    #[serde(default)]
    pub custom_css: String,
}

impl Default for TypographyConfig {
    fn default() -> Self {
        Self {
            preset: ReadingPreset::Publisher,
            line_height_pct: 0,
            paragraph_spacing_pct: 0,
            paragraph_indent_pct: 0,
            drop_caps: false,
            justify_text: None,
            letter_spacing_milli_em: 0,
            code_font_scale_pct: DEFAULT_CODE_SCALE_PCT,
            custom_css: String::new(),
        }
    }
}

impl TypographyConfig {
    /// Construct a `TypographyConfig` pre-populated with a built-in [`ReadingPreset`].
    pub fn from_preset(preset: ReadingPreset) -> Self {
        match preset {
            ReadingPreset::Publisher => Self::default(),
            ReadingPreset::Novel => Self {
                preset,
                line_height_pct: 150,
                paragraph_spacing_pct: 15,
                paragraph_indent_pct: 120,
                drop_caps: true,
                justify_text: Some(true),
                letter_spacing_milli_em: 0,
                code_font_scale_pct: DEFAULT_CODE_SCALE_PCT,
                custom_css: String::new(),
            },
            ReadingPreset::Modern => Self {
                preset,
                line_height_pct: 155,
                paragraph_spacing_pct: 65,
                paragraph_indent_pct: 0,
                drop_caps: false,
                justify_text: Some(false),
                letter_spacing_milli_em: 0,
                code_font_scale_pct: DEFAULT_CODE_SCALE_PCT,
                custom_css: String::new(),
            },
            ReadingPreset::Compact => Self {
                preset,
                line_height_pct: 132,
                paragraph_spacing_pct: 20,
                paragraph_indent_pct: 100,
                drop_caps: false,
                justify_text: Some(true),
                letter_spacing_milli_em: 0,
                code_font_scale_pct: 85,
                custom_css: String::new(),
            },
            ReadingPreset::Accessible => Self {
                preset,
                line_height_pct: 175,
                paragraph_spacing_pct: 85,
                paragraph_indent_pct: 0,
                drop_caps: false,
                justify_text: Some(false),
                letter_spacing_milli_em: 30,
                code_font_scale_pct: DEFAULT_CODE_SCALE_PCT,
                custom_css: String::new(),
            },
            ReadingPreset::Technical => Self {
                preset,
                line_height_pct: 150,
                paragraph_spacing_pct: 55,
                paragraph_indent_pct: 0,
                drop_caps: false,
                justify_text: Some(false),
                letter_spacing_milli_em: 0,
                code_font_scale_pct: 88,
                custom_css: String::new(),
            },
        }
    }

    /// Returns `true` when all settings match the untouched publisher default.
    pub fn is_noop(&self) -> bool {
        self.preset == ReadingPreset::Publisher
            && self.line_height_pct == 0
            && self.paragraph_spacing_pct == 0
            && self.paragraph_indent_pct == 0
            && !self.drop_caps
            && self.justify_text.is_none()
            && self.letter_spacing_milli_em == 0
            && self.code_font_scale_pct == DEFAULT_CODE_SCALE_PCT
            && self.custom_css.trim().is_empty()
    }

    fn effective_line_height_pct(&self) -> Option<u16> {
        if self.line_height_pct == 0 {
            None
        } else {
            Some(
                self.line_height_pct
                    .clamp(MIN_LINE_HEIGHT_PCT, MAX_LINE_HEIGHT_PCT),
            )
        }
    }

    fn effective_paragraph_spacing_pct(&self) -> u16 {
        self.paragraph_spacing_pct.min(MAX_PARAGRAPH_SPACING_PCT)
    }

    fn effective_paragraph_indent_pct(&self) -> u16 {
        self.paragraph_indent_pct.min(MAX_PARAGRAPH_INDENT_PCT)
    }

    fn effective_letter_spacing_milli_em(&self) -> u16 {
        self.letter_spacing_milli_em
            .min(MAX_LETTER_SPACING_MILLI_EM)
    }

    fn effective_code_scale_pct(&self) -> u16 {
        self.code_font_scale_pct
            .clamp(MIN_CODE_SCALE_PCT, MAX_CODE_SCALE_PCT)
    }

    /// Stable, deterministic cache-busting fingerprint derived from effective typography settings.
    pub fn fingerprint(&self) -> String {
        if self.is_noop() {
            return "typography:v1:publisher:noop".to_owned();
        }
        let lh = self.effective_line_height_pct().unwrap_or(0);
        let ps = self.effective_paragraph_spacing_pct();
        let pi = self.effective_paragraph_indent_pct();
        let ls = self.effective_letter_spacing_milli_em();
        let cs = self.effective_code_scale_pct();
        let jt = match self.justify_text {
            None => "none",
            Some(true) => "justify",
            Some(false) => "left",
        };
        let sanitized = sanitize_custom_css(&self.custom_css);

        let mut hasher = Sha256::new();
        hasher.update(b"kindle-thing-typography-v1\n");
        hasher.update(self.preset.as_str().as_bytes());
        hasher.update(
            format!(
                "|lh={lh}|ps={ps}|pi={pi}|dc={}|jt={jt}|ls={ls}|cs={cs}|css_len={}|",
                u8::from(self.drop_caps),
                sanitized.len()
            )
            .as_bytes(),
        );
        hasher.update(sanitized.as_bytes());
        let digest = hex::encode(hasher.finalize());
        format!("typography:v1:{}:{}", self.preset.as_str(), &digest[..32])
    }

    /// Build override CSS compatible with `epub_kfx::CssSheet::parse_css` and
    /// `epub_rich::parse_rich_css_declarations`. Returns an empty string when [`Self::is_noop`].
    pub fn build_override_css(&self) -> String {
        if self.is_noop() {
            return String::new();
        }

        let lh = self.effective_line_height_pct();
        let ps = self.effective_paragraph_spacing_pct();
        let pi = self.effective_paragraph_indent_pct();
        let ls = self.effective_letter_spacing_milli_em();
        let cs = self.effective_code_scale_pct();
        let compact_body = self.preset == ReadingPreset::Compact;
        let is_preset = self.preset != ReadingPreset::Publisher;

        let mut css = String::with_capacity(512);

        // 1. Document-level body defaults
        let mut body_decls: Vec<String> = Vec::new();
        if let Some(lh_pct) = lh {
            body_decls.push(format!("line-height: {};", format_pct_ratio(lh_pct)));
        }
        if compact_body {
            body_decls.push("font-size: 0.92em;".to_owned());
        }
        if let Some(justify) = self.justify_text {
            body_decls.push(if justify {
                "text-align: justify;".to_owned()
            } else {
                "text-align: left;".to_owned()
            });
        }
        if ls > 0 {
            body_decls.push(format!("letter-spacing: {};", format_milli_em(ls)));
        }
        append_preset_flow_decls(self.preset, &mut body_decls);
        write_rule(&mut css, "body", &body_decls);

        // 2. Paragraph rules (emitted directly on `p` so CssSheet::resolve("p", ...) applies them)
        let mut p_decls: Vec<String> = Vec::new();
        if let Some(lh_pct) = lh {
            p_decls.push(format!("line-height: {};", format_pct_ratio(lh_pct)));
        }
        if compact_body {
            p_decls.push("font-size: 0.92em;".to_owned());
        }
        if is_preset || ps > 0 {
            p_decls.push("margin-top: 0;".to_owned());
            p_decls.push(format!("margin-bottom: {};", format_pct_em(ps)));
        }
        if is_preset || pi > 0 {
            p_decls.push(format!("text-indent: {};", format_pct_em(pi)));
        }
        if let Some(justify) = self.justify_text {
            p_decls.push(if justify {
                "text-align: justify;".to_owned()
            } else {
                "text-align: left;".to_owned()
            });
        }
        if ls > 0 {
            p_decls.push(format!("letter-spacing: {};", format_milli_em(ls)));
        }
        append_preset_flow_decls(self.preset, &mut p_decls);
        write_rule(&mut css, "p", &p_decls);

        // 3. Chapter-opening drop caps (parsed by CssSheet::parse_css via ::first-letter)
        if self.drop_caps {
            write_rule(&mut css, "p.chapter-lead", &["text-indent: 0;".to_owned()]);
            write_rule(
                &mut css,
                "p.chapter-lead::first-letter",
                &[
                    "float: left;".to_owned(),
                    "font-size: 3em;".to_owned(),
                    "line-height: 0.85;".to_owned(),
                ],
            );
        }

        // 4. Preformatted blocks & inline code
        if self.preset == ReadingPreset::Technical {
            write_rule(
                &mut css,
                "pre",
                &[
                    "font-family: monospace;".to_owned(),
                    format!("font-size: {};", format_pct_em(cs)),
                    "line-height: 1.35;".to_owned(),
                    "text-align: left;".to_owned(),
                    "text-indent: 0;".to_owned(),
                    "margin-top: 0.6em;".to_owned(),
                    "margin-bottom: 0.6em;".to_owned(),
                    "padding: 6pt 8pt;".to_owned(),
                    "border: 0.8pt solid #c8c8c8;".to_owned(),
                    "border-radius: 3pt;".to_owned(),
                    "background-color: #f4f4f4;".to_owned(),
                ],
            );
            write_rule(
                &mut css,
                "code",
                &[
                    "font-family: monospace;".to_owned(),
                    format!("font-size: {};", format_pct_em(cs)),
                ],
            );
        } else if is_preset || cs != DEFAULT_CODE_SCALE_PCT {
            write_rule(
                &mut css,
                "pre",
                &[
                    "font-family: monospace;".to_owned(),
                    format!("font-size: {};", format_pct_em(cs)),
                    "text-align: left;".to_owned(),
                    "text-indent: 0;".to_owned(),
                ],
            );
            write_rule(
                &mut css,
                "code",
                &[
                    "font-family: monospace;".to_owned(),
                    format!("font-size: {};", format_pct_em(cs)),
                ],
            );
        } else if self.justify_text == Some(true) {
            write_rule(&mut css, "pre", &["text-align: left;".to_owned()]);
        }

        // 5. User custom CSS appended last so user rules take cascade precedence
        let sanitized_custom = sanitize_custom_css(&self.custom_css);
        if !sanitized_custom.is_empty() {
            if !css.is_empty() && !css.ends_with('\n') {
                css.push('\n');
            }
            if !css.is_empty() {
                css.push('\n');
            }
            css.push_str(&sanitized_custom);
            if !css.ends_with('\n') {
                css.push('\n');
            }
        }

        css
    }

    /// Render a fast pure-Rust synthetic e-ink page preview (340×210 RGB)
    /// visualizing the active typography preset and overrides.
    pub fn render_live_preview_rgb(&self) -> RgbImage {
        render_preview_image(self)
    }

    /// Render a fast pure-Rust synthetic e-ink page preview (340×210 baseline JPEG)
    /// visualizing the active typography preset and overrides.
    #[cfg(test)]
    pub fn render_live_preview_jpeg(&self) -> Result<Vec<u8>> {
        let img = render_preview_image(self);
        encode_opaque_jpeg_rgb(&img, 88)
    }
}

fn append_preset_flow_decls(preset: ReadingPreset, decls: &mut Vec<String>) {
    match preset {
        ReadingPreset::Novel => {
            decls.push("hyphens: auto;".to_owned());
            decls.push("hanging-punctuation: first;".to_owned());
        }
        ReadingPreset::Compact => {
            decls.push("hyphens: auto;".to_owned());
        }
        ReadingPreset::Accessible => {
            decls.push("hyphens: none;".to_owned());
        }
        ReadingPreset::Publisher | ReadingPreset::Modern | ReadingPreset::Technical => {}
    }
}

fn write_rule(out: &mut String, selector: &str, decls: &[String]) {
    if decls.is_empty() {
        return;
    }
    let _ = writeln!(out, "{selector} {{");
    for d in decls {
        let _ = writeln!(out, "  {d}");
    }
    out.push_str("}\n");
}

fn format_pct_ratio(pct: u16) -> String {
    let whole = pct / 100;
    let frac = pct % 100;
    if frac == 0 {
        format!("{whole}")
    } else if frac.is_multiple_of(10) {
        format!("{whole}.{}", frac / 10)
    } else {
        format!("{whole}.{frac:02}")
    }
}

fn format_pct_em(pct: u16) -> String {
    if pct == 0 {
        return "0".to_owned();
    }
    format!("{}em", format_pct_ratio(pct))
}

fn format_milli_em(milli: u16) -> String {
    if milli == 0 {
        return "0".to_owned();
    }
    let whole = milli / 1000;
    let frac = milli % 1000;
    if frac == 0 {
        format!("{whole}em")
    } else if frac.is_multiple_of(100) {
        format!("{whole}.{}em", frac / 100)
    } else if frac.is_multiple_of(10) {
        format!("{whole}.{:02}em", frac / 10)
    } else {
        format!("{whole}.{frac:03}em")
    }
}

/// Sanitize user-supplied custom CSS by removing control characters, HTML breakout tags,
/// `@import` rules, unsafe script/network URIs, and legacy script expressions, then safely
/// capping the UTF-8 byte length at [`MAX_CUSTOM_CSS_BYTES`] (32 KiB).
pub fn sanitize_custom_css(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }

    // Pass 1: normalize CRLF/CR to LF and strip NUL / disallowed control characters / bidi overrides.
    let mut normalized = String::with_capacity(raw.len().min(MAX_CUSTOM_CSS_BYTES + 256));
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            normalized.push('\n');
            continue;
        }
        if ch == '\n' || ch == '\t' {
            normalized.push(ch);
            continue;
        }
        if ch.is_control()
            || matches!(
                ch,
                '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'
            )
        {
            continue;
        }
        normalized.push(ch);
    }

    // Pass 2: strip unsafe directives and HTML tags while preserving valid CSS (including `>`).
    // `to_ascii_lowercase` is strictly 1:1 on UTF-8 byte lengths, so byte indices match `normalized`.
    let lower = normalized.to_ascii_lowercase();
    let bytes = normalized.as_bytes();
    let lower_bytes = lower.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len.min(MAX_CUSTOM_CSS_BYTES));
    let mut i = 0usize;

    while i < len {
        let rest_lower = &lower[i..];

        // Strip `<script ...>...</script>` blocks completely
        if rest_lower.starts_with("<script") {
            if let Some(close_rel) = rest_lower.find("</script") {
                i += close_rel + "</script".len();
                if let Some(gt) = lower[i..].find('>') {
                    i += gt + 1;
                }
            } else {
                break;
            }
            continue;
        }

        // Strip `</style...>`, `<style...>`, `</script...>`, and HTML comment markers
        if rest_lower.starts_with("</style")
            || rest_lower.starts_with("<style")
            || rest_lower.starts_with("</script")
        {
            if let Some(gt) = rest_lower.find('>') {
                i += gt + 1;
            } else {
                break;
            }
            continue;
        }
        if rest_lower.starts_with("<!--") {
            i += 4;
            continue;
        }
        if rest_lower.starts_with("-->") {
            i += 3;
            continue;
        }

        // Strip `@import ...;` rules (may reference remote or local paths)
        if rest_lower.starts_with("@import")
            && lower_bytes
                .get(i + "@import".len())
                .is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'-' && *b != b'_')
        {
            i += "@import".len();
            let mut quote: Option<u8> = None;
            while i < len {
                let b = bytes[i];
                if let Some(q) = quote {
                    if b == b'\\' && i + 1 < len {
                        i += 2;
                        continue;
                    }
                    if b == q {
                        quote = None;
                    }
                } else if b == b'"' || b == b'\'' {
                    quote = Some(b);
                } else if b == b';' {
                    i += 1;
                    break;
                } else if b == b'\n' {
                    break;
                }
                i += 1;
            }
            continue;
        }

        // Strip legacy IE `expression(...)`
        if rest_lower.starts_with("expression(") {
            i += "expression(".len();
            let mut depth = 1i32;
            while i < len && depth > 0 {
                match bytes[i] {
                    b'(' => depth += 1,
                    b')' => depth -= 1,
                    b'}' => break,
                    _ => {}
                }
                i += 1;
            }
            continue;
        }

        // Strip `behavior:` and `-moz-binding:` declarations
        if rest_lower.starts_with("behavior:") || rest_lower.starts_with("-moz-binding:") {
            while i < len && bytes[i] != b';' && bytes[i] != b'}' && bytes[i] != b'\n' {
                i += 1;
            }
            if i < len && bytes[i] == b';' {
                i += 1;
            }
            continue;
        }

        // Strip unsafe schemes inside `url(...)`
        if rest_lower.starts_with("url(")
            && let Some(close_rel) = rest_lower.find(')')
        {
            let inner = rest_lower["url(".len()..close_rel]
                .trim()
                .trim_matches(|c: char| c == '"' || c == '\'' || c.is_ascii_whitespace());
            let is_unsafe = inner.starts_with("http:")
                || inner.starts_with("https:")
                || inner.starts_with("file:")
                || inner.starts_with("ftp:")
                || inner.starts_with("javascript:")
                || inner.starts_with("vbscript:")
                || inner.starts_with("data:");
            if is_unsafe {
                i += close_rel + 1;
                continue;
            }
        }

        // Strip bare `javascript:` / `vbscript:` tokens
        if rest_lower.starts_with("javascript:") {
            i += "javascript:".len();
            continue;
        }
        if rest_lower.starts_with("vbscript:") {
            i += "vbscript:".len();
            continue;
        }

        // Copy one full UTF-8 char
        let ch = normalized[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    let trimmed = out.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let mut result = trimmed.to_owned();
    if result.len() > MAX_CUSTOM_CSS_BYTES {
        let mut end = MAX_CUSTOM_CSS_BYTES;
        while end > 0 && !result.is_char_boundary(end) {
            end -= 1;
        }
        result.truncate(end);
        let trimmed_len = result.trim_end().len();
        result.truncate(trimmed_len);
    }
    result
}

// ============================================================================
// Synthetic E-Ink Page Preview Renderer (340 × 210 pure-Rust RGB -> JPEG)
// ============================================================================

struct PreviewPalette {
    paper: Rgb<u8>,
    outer_border: Rgb<u8>,
    margin_guide: Rgb<u8>,
    ink: Rgb<u8>,
    ink_soft: Rgb<u8>,
    muted: Rgb<u8>,
    accent: Rgb<u8>,
    dropcap_bg: Rgb<u8>,
    dropcap_border: Rgb<u8>,
    code_bg: Rgb<u8>,
    code_bg_subtle: Rgb<u8>,
    code_border: Rgb<u8>,
    code_ink: Rgb<u8>,
    code_kw: Rgb<u8>,
}

const EINK_PALETTE: PreviewPalette = PreviewPalette {
    paper: Rgb([245, 241, 232]),
    outer_border: Rgb([212, 205, 192]),
    margin_guide: Rgb([232, 226, 214]),
    ink: Rgb([42, 39, 35]),
    ink_soft: Rgb([82, 78, 72]),
    muted: Rgb([148, 140, 128]),
    accent: Rgb([118, 108, 94]),
    dropcap_bg: Rgb([235, 228, 214]),
    dropcap_border: Rgb([176, 166, 150]),
    code_bg: Rgb([236, 232, 223]),
    code_bg_subtle: Rgb([240, 236, 227]),
    code_border: Rgb([180, 173, 162]),
    code_ink: Rgb([58, 62, 68]),
    code_kw: Rgb([86, 104, 128]),
};

fn render_preview_image(cfg: &TypographyConfig) -> RgbImage {
    let w = PREVIEW_WIDTH;
    let h = PREVIEW_HEIGHT;
    let pal = &EINK_PALETTE;
    let mut img = RgbImage::from_pixel(w, h, pal.paper);

    // Subtle e-ink page border and inner margin guide frame
    draw_rect_outline(&mut img, 0, 0, w - 1, h - 1, pal.outer_border);
    draw_rect_outline(&mut img, 16, 14, w - 17, h - 15, pal.margin_guide);

    let left = 26u32;
    let right = w - 26;
    let content_w = right - left;

    // Running header indicator
    let header_title = match cfg.preset {
        ReadingPreset::Publisher => "PUBLISHER",
        ReadingPreset::Novel => "CHAPTER I",
        ReadingPreset::Modern => "MODERN ESSAY",
        ReadingPreset::Compact => "COMPACT EDITION",
        ReadingPreset::Accessible => "CLEAR READING",
        ReadingPreset::Technical => "SECTION 1.2",
    };
    let centered_header = matches!(
        cfg.preset,
        ReadingPreset::Publisher | ReadingPreset::Novel | ReadingPreset::Compact
    );
    if centered_header {
        draw_text_5x7_centered(&mut img, header_title, w / 2, 22, pal.ink);
        draw_hline(&mut img, w / 2 - 36, w / 2 + 36, 33, pal.accent);
    } else {
        draw_text_5x7_left(&mut img, header_title, left, 22, pal.ink);
        draw_hline(&mut img, left, left + 74, 33, pal.accent);
    }

    // Optional small CSS badge in top-right margin when custom CSS is active
    if !sanitize_custom_css(&cfg.custom_css).is_empty() {
        fill_rect(&mut img, right - 24, 21, right, 31, pal.dropcap_bg);
        draw_rect_outline(&mut img, right - 24, 21, right, 31, pal.dropcap_border);
        draw_text_5x7_left(&mut img, "CSS", right - 21, 23, pal.accent);
    }

    // Derive visual typography metrics from config
    let body_scale = if cfg.preset == ReadingPreset::Compact {
        0.92f32
    } else {
        1.0f32
    };
    let eff_lh_pct = cfg.effective_line_height_pct().unwrap_or(145);
    let bar_h: u32 = if cfg.preset == ReadingPreset::Compact {
        2
    } else {
        3
    };
    let line_step: u32 = ((eff_lh_pct as f32 / 100.0) * 6.2 * body_scale)
        .round()
        .clamp(6.0, 15.0) as u32;

    let eff_ps = if cfg.is_noop()
        || (cfg.preset == ReadingPreset::Publisher && cfg.paragraph_spacing_pct == 0)
    {
        25u16
    } else {
        cfg.effective_paragraph_spacing_pct()
    };
    let para_gap: u32 = ((eff_ps as f32 / 100.0) * 9.0).round() as u32;

    let eff_pi = if cfg.is_noop()
        || (cfg.preset == ReadingPreset::Publisher && cfg.paragraph_indent_pct == 0)
    {
        100u16
    } else {
        cfg.effective_paragraph_indent_pct()
    };
    let indent_px: u32 = ((eff_pi as f32 / 100.0) * 16.0).round() as u32;

    let justified = cfg.justify_text.unwrap_or(true);
    let tracking_px: u32 = if cfg.effective_letter_spacing_milli_em() == 0 {
        0
    } else {
        ((cfg.effective_letter_spacing_milli_em() as f32 / 25.0).ceil() as u32).clamp(1, 3)
    };
    let code_scale = cfg.effective_code_scale_pct();

    // Reserve clean room at bottom for the code snippet block + footer
    let code_bar_h: u32 = if code_scale <= 86 { 2 } else { 3 };
    let code_step: u32 = ((code_scale as f32 / 100.0) * 7.5).round().clamp(5.0, 9.0) as u32;
    let code_pad_y: u32 = if cfg.preset == ReadingPreset::Technical {
        7
    } else {
        5
    };
    let code_box_h = code_pad_y * 2 + code_step * 2 + code_bar_h;
    let footer_y = h - 10;
    let max_body_y = footer_y.saturating_sub(code_box_h + 14);

    let mut y = 43u32;

    // Paragraph 1 (with optional decorative 3-line drop cap)
    let para1_words: [&[u32]; 4] = [
        &[24, 34, 18, 42, 26, 32, 22, 30],
        &[30, 20, 38, 22, 34, 24, 26],
        &[22, 36, 26, 30, 20, 40, 24, 28],
        &[28, 24, 34, 18, 30],
    ];

    let drop_w: u32 = if cfg.drop_caps {
        (line_step * 2 + bar_h + 2).clamp(20, 28)
    } else {
        0
    };
    if cfg.drop_caps {
        draw_drop_cap_box(&mut img, left, y.saturating_sub(1), drop_w, drop_w, pal);
    }

    let p1_lines = if cfg.drop_caps { 4 } else { 3 };
    for (idx, &words) in para1_words.iter().take(p1_lines).enumerate() {
        if y + bar_h > max_body_y {
            break;
        }
        let line_x = if cfg.drop_caps && idx < 3 {
            left + drop_w + 6
        } else if !cfg.drop_caps && idx == 0 {
            (left + indent_px).min(right.saturating_sub(48))
        } else {
            left
        };
        let is_last = idx + 1 == p1_lines;
        draw_simulated_text_line(
            &mut img,
            TextLineSpec {
                x0: line_x,
                x1: right,
                y,
                bar_h,
                justified: justified && !is_last,
                tracking_px,
                words,
                ink: pal.ink,
                ink_soft: pal.ink_soft,
            },
        );
        y += line_step;
    }

    // Paragraph spacing gap
    y = y.saturating_add(para_gap);

    // Paragraph 2 (demonstrates indent, line height, spacing & alignment)
    let para2_words: [&[u32]; 4] = [
        &[26, 32, 20, 36, 28, 22, 34, 26],
        &[34, 22, 28, 38, 18, 30, 22],
        &[20, 36, 24, 30, 34, 22, 28, 24],
        &[30, 22, 38, 26, 20],
    ];
    let avail_p2 = max_body_y
        .saturating_sub(y)
        .checked_div(line_step)
        .unwrap_or(0)
        .clamp(1, 4) as usize;
    for (idx, &words) in para2_words.iter().take(avail_p2).enumerate() {
        if y + bar_h > max_body_y {
            break;
        }
        let line_x = if idx == 0 {
            (left + indent_px).min(right.saturating_sub(48))
        } else {
            left
        };
        let is_last = idx + 1 == avail_p2;
        draw_simulated_text_line(
            &mut img,
            TextLineSpec {
                x0: line_x,
                x1: right,
                y,
                bar_h,
                justified: justified && !is_last,
                tracking_px,
                words,
                ink: pal.ink,
                ink_soft: pal.ink_soft,
            },
        );
        y += line_step;
    }

    // Code block at bottom of printable page (scales with `code_font_scale_pct`)
    let code_top = (y + para_gap.max(4)).min(footer_y.saturating_sub(code_box_h + 7));
    let code_bottom = (code_top + code_box_h).min(footer_y.saturating_sub(5));
    let is_technical = cfg.preset == ReadingPreset::Technical;
    let code_bg = if is_technical {
        pal.code_bg
    } else {
        pal.code_bg_subtle
    };
    fill_rounded_rect(&mut img, left, code_top, right, code_bottom, code_bg);
    if is_technical {
        draw_rounded_outline(
            &mut img,
            left,
            code_top,
            right,
            code_bottom,
            pal.code_border,
        );
    }

    let code_pad_x: u32 = if is_technical { 9 } else { 7 };
    let code_max_w = ((content_w.saturating_sub(code_pad_x * 2) as f32)
        * (code_scale as f32 / 100.0))
        .round()
        .clamp(80.0, (content_w.saturating_sub(code_pad_x * 2)) as f32) as u32;
    let code_lines: [&[(u32, bool)]; 3] = [
        &[(22, true), (36, false), (14, true), (42, false)],
        &[(12, false), (26, true), (52, false), (24, false)],
        &[(16, true), (44, false), (28, false)],
    ];
    for (i, segments) in code_lines.iter().enumerate() {
        let cy = code_top + code_pad_y + i as u32 * code_step;
        if cy + code_bar_h >= code_bottom.saturating_sub(2) {
            break;
        }
        let mut cx = left + code_pad_x + if i == 1 { 10 } else { 0 };
        let limit_x = (left + code_pad_x + code_max_w).min(right - code_pad_x);
        for &(seg_w, is_kw) in *segments {
            let scaled_w = ((seg_w as f32) * (code_scale as f32 / 100.0))
                .round()
                .max(6.0) as u32;
            if cx + scaled_w > limit_x {
                break;
            }
            let color = if is_kw { pal.code_kw } else { pal.code_ink };
            fill_rect(&mut img, cx, cy, cx + scaled_w, cy + code_bar_h, color);
            cx += scaled_w + 5;
        }
    }

    // Minimal e-ink footer line
    draw_hline(&mut img, left, left + 28, footer_y, pal.muted);
    draw_hline(&mut img, right - 18, right, footer_y, pal.muted);

    img
}

struct TextLineSpec<'a> {
    x0: u32,
    x1: u32,
    y: u32,
    bar_h: u32,
    justified: bool,
    tracking_px: u32,
    words: &'a [u32],
    ink: Rgb<u8>,
    ink_soft: Rgb<u8>,
}

fn draw_simulated_text_line(img: &mut RgbImage, spec: TextLineSpec<'_>) {
    if spec.x1 <= spec.x0 + 8 || spec.words.is_empty() {
        return;
    }
    let avail = spec.x1 - spec.x0;
    let base_gap = 4u32 + spec.tracking_px;

    // Fit as many words as possible into the available width
    let mut fitted: Vec<u32> = Vec::with_capacity(spec.words.len());
    let mut used = 0u32;
    for &w in spec.words {
        let w_tracked = w + (w / 10) * spec.tracking_px;
        let next_used = if fitted.is_empty() {
            w_tracked
        } else {
            used + base_gap + w_tracked
        };
        if next_used > avail && !fitted.is_empty() {
            break;
        }
        fitted.push(w_tracked.min(avail));
        used = next_used;
    }
    if fitted.is_empty() {
        return;
    }

    let extra_space = if spec.justified && fitted.len() > 1 && avail > used {
        avail - used
    } else {
        0
    };
    let gaps = (fitted.len() - 1) as u32;

    let mut x = spec.x0;
    for (i, &w) in fitted.iter().enumerate() {
        let end_x = (x + w).min(spec.x1);
        draw_word_bar(
            img,
            x,
            end_x,
            spec.y,
            spec.bar_h,
            spec.tracking_px,
            spec.ink,
            spec.ink_soft,
        );
        if i + 1 < fitted.len() {
            let bonus = match (extra_space.checked_div(gaps), extra_space.checked_rem(gaps)) {
                (Some(q), Some(r)) => q + u32::from((i as u32) < r),
                _ => 0,
            };
            x = end_x.saturating_add(base_gap + bonus);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_word_bar(
    img: &mut RgbImage,
    x0: u32,
    x1: u32,
    y: u32,
    bar_h: u32,
    tracking_px: u32,
    ink: Rgb<u8>,
    ink_soft: Rgb<u8>,
) {
    let w = img.width();
    let h = img.height();
    let x_end = x1.min(w);
    let stride = if tracking_px > 0 {
        (5u32 + tracking_px).max(5)
    } else {
        0
    };
    for dy in 0..bar_h {
        let py = y + dy;
        if py >= h {
            break;
        }
        let color = if bar_h >= 3 && dy == bar_h - 1 {
            ink_soft
        } else {
            ink
        };
        for px in x0..x_end {
            // Subtle letter-spacing tick modulation when tracking is enabled
            if stride > 0 && ((px - x0) % stride) >= stride - tracking_px.min(2) {
                continue;
            }
            img.put_pixel(px, py, color);
        }
    }
}

fn draw_drop_cap_box(img: &mut RgbImage, x0: u32, y0: u32, w: u32, h: u32, pal: &PreviewPalette) {
    let x1 = x0 + w;
    let y1 = y0 + h;
    fill_rounded_rect(img, x0, y0, x1, y1, pal.dropcap_bg);
    draw_rounded_outline(img, x0, y0, x1, y1, pal.dropcap_border);

    // Draw a crisp editorial serif "T" inside the drop-cap square
    let pad = (w / 5).max(3);
    let top_y = y0 + pad;
    let bot_y = y1.saturating_sub(pad);
    let left_x = x0 + pad;
    let right_x = x1.saturating_sub(pad);
    let mid_x = (x0 + x1) / 2;

    // Top bar + hanging serifs
    fill_rect(img, left_x, top_y, right_x, top_y + 3, pal.ink);
    fill_rect(img, left_x, top_y + 3, left_x + 2, top_y + 5, pal.ink);
    fill_rect(
        img,
        right_x.saturating_sub(2),
        top_y + 3,
        right_x,
        top_y + 5,
        pal.ink,
    );
    // Vertical stem
    fill_rect(
        img,
        mid_x.saturating_sub(1),
        top_y + 2,
        mid_x + 2,
        bot_y,
        pal.ink,
    );
    // Bottom serif foot
    fill_rect(
        img,
        mid_x.saturating_sub(4),
        bot_y.saturating_sub(2),
        mid_x + 5,
        bot_y,
        pal.ink,
    );
}

fn fill_rect(img: &mut RgbImage, x0: u32, y0: u32, x1: u32, y1: u32, color: Rgb<u8>) {
    let max_x = x1.min(img.width());
    let max_y = y1.min(img.height());
    for py in y0..max_y {
        for px in x0..max_x {
            img.put_pixel(px, py, color);
        }
    }
}

fn fill_rounded_rect(img: &mut RgbImage, x0: u32, y0: u32, x1: u32, y1: u32, color: Rgb<u8>) {
    if x1 <= x0 + 2 || y1 <= y0 + 2 {
        fill_rect(img, x0, y0, x1, y1, color);
        return;
    }
    let max_x = x1.min(img.width());
    let max_y = y1.min(img.height());
    for py in y0..max_y {
        let inset = if py == y0 || py + 1 == max_y { 1 } else { 0 };
        for px in (x0 + inset)..max_x.saturating_sub(inset) {
            img.put_pixel(px, py, color);
        }
    }
}

fn draw_rect_outline(img: &mut RgbImage, x0: u32, y0: u32, x1: u32, y1: u32, color: Rgb<u8>) {
    draw_hline(img, x0, x1, y0, color);
    draw_hline(img, x0, x1, y1, color);
    let max_y = y1.min(img.height().saturating_sub(1));
    for py in y0..=max_y {
        if x0 < img.width() {
            img.put_pixel(x0, py, color);
        }
        if x1 < img.width() {
            img.put_pixel(x1, py, color);
        }
    }
}

fn draw_rounded_outline(img: &mut RgbImage, x0: u32, y0: u32, x1: u32, y1: u32, color: Rgb<u8>) {
    if x1 <= x0 + 2 || y1 <= y0 + 2 {
        draw_rect_outline(img, x0, y0, x1, y1, color);
        return;
    }
    let rx1 = x1.min(img.width().saturating_sub(1));
    let ry1 = y1.min(img.height().saturating_sub(1));
    draw_hline(img, x0 + 1, rx1.saturating_sub(1), y0, color);
    draw_hline(img, x0 + 1, rx1.saturating_sub(1), ry1, color);
    for py in (y0 + 1)..ry1 {
        if x0 < img.width() {
            img.put_pixel(x0, py, color);
        }
        if rx1 < img.width() {
            img.put_pixel(rx1, py, color);
        }
    }
}

fn draw_hline(img: &mut RgbImage, x0: u32, x1: u32, y: u32, color: Rgb<u8>) {
    if y >= img.height() {
        return;
    }
    let max_x = x1.min(img.width().saturating_sub(1));
    for px in x0..=max_x {
        img.put_pixel(px, y, color);
    }
}

fn draw_text_5x7_left(img: &mut RgbImage, text: &str, mut x: u32, y: u32, color: Rgb<u8>) {
    for ch in text.chars() {
        let glyph = glyph_5x7(ch);
        for (row, &bits) in glyph.iter().enumerate() {
            let py = y + row as u32;
            if py >= img.height() {
                break;
            }
            for col in 0..5u32 {
                if (bits >> (4 - col)) & 1 != 0 {
                    let px = x + col;
                    if px < img.width() {
                        img.put_pixel(px, py, color);
                    }
                }
            }
        }
        x = x.saturating_add(6);
    }
}

fn draw_text_5x7_centered(img: &mut RgbImage, text: &str, cx: u32, y: u32, color: Rgb<u8>) {
    let count = text.chars().count() as u32;
    let total_w = count.saturating_mul(6).saturating_sub(1);
    let x = cx.saturating_sub(total_w / 2);
    draw_text_5x7_left(img, text, x, y, color);
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        _ => [0x00; 7],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn default_config_is_noop_and_emits_empty_css() {
        let cfg = TypographyConfig::default();
        assert_eq!(cfg.preset, ReadingPreset::Publisher);
        assert_eq!(cfg.line_height_pct, 0);
        assert_eq!(cfg.paragraph_spacing_pct, 0);
        assert_eq!(cfg.paragraph_indent_pct, 0);
        assert!(!cfg.drop_caps);
        assert_eq!(cfg.justify_text, None);
        assert_eq!(cfg.letter_spacing_milli_em, 0);
        assert_eq!(cfg.code_font_scale_pct, DEFAULT_CODE_SCALE_PCT);
        assert!(cfg.custom_css.is_empty());
        assert!(cfg.is_noop());
        assert!(cfg.build_override_css().is_empty());

        // Whitespace-only custom CSS is still a no-op
        let ws = TypographyConfig {
            custom_css: "   \n\t  ".to_owned(),
            ..Default::default()
        };
        assert!(ws.is_noop());
        assert!(ws.build_override_css().is_empty());

        // Matches from_preset(Publisher)
        assert_eq!(TypographyConfig::from_preset(ReadingPreset::Publisher), cfg);
    }

    #[test]
    fn every_preset_emits_expected_css_distinct_fingerprints_and_valid_jpeg_preview() {
        let mut fingerprints = HashSet::new();
        let mut previews = Vec::new();

        for &preset in ReadingPreset::all() {
            assert!(!preset.as_str().is_empty());
            assert!(!preset.label().is_empty());
            assert!(!preset.description().is_empty());

            let cfg = TypographyConfig::from_preset(preset);
            let css = cfg.build_override_css();
            let fp = cfg.fingerprint();
            assert!(
                fingerprints.insert(fp.clone()),
                "duplicate fingerprint {fp} for preset {preset:?}"
            );

            if preset == ReadingPreset::Publisher {
                assert!(cfg.is_noop());
                assert!(css.is_empty());
            } else {
                assert!(!cfg.is_noop());
                assert!(!css.is_empty(), "preset {preset:?} must emit non-empty CSS");
            }

            let jpg = cfg.render_live_preview_jpeg().unwrap();
            assert!(
                jpg.starts_with(&[0xFF, 0xD8, 0xFF]),
                "preset {preset:?} preview must be valid JPEG"
            );
            let decoded = image::load_from_memory(&jpg).unwrap();
            assert_eq!(
                (decoded.width(), decoded.height()),
                (PREVIEW_WIDTH, PREVIEW_HEIGHT)
            );
            previews.push((preset, jpg));
        }

        assert_eq!(fingerprints.len(), ReadingPreset::all().len());
        // Distinct presets should yield distinct rendered preview pixels
        let novel_jpg = &previews
            .iter()
            .find(|(p, _)| *p == ReadingPreset::Novel)
            .unwrap()
            .1;
        let tech_jpg = &previews
            .iter()
            .find(|(p, _)| *p == ReadingPreset::Technical)
            .unwrap()
            .1;
        assert_ne!(novel_jpg, tech_jpg);
    }

    #[test]
    fn preset_css_rules_match_specifications_and_are_kfx_compatible() {
        let novel = TypographyConfig::from_preset(ReadingPreset::Novel).build_override_css();
        assert!(novel.contains("line-height: 1.5;"));
        assert!(novel.contains("text-indent: 1.2em;"));
        assert!(novel.contains("margin-bottom: 0.15em;"));
        assert!(novel.contains("text-align: justify;"));
        assert!(novel.contains("p.chapter-lead::first-letter"));
        assert!(novel.contains("float: left;"));
        assert!(novel.contains("font-size: 3em;"));

        let modern = TypographyConfig::from_preset(ReadingPreset::Modern).build_override_css();
        assert!(modern.contains("line-height: 1.55;"));
        assert!(modern.contains("text-indent: 0;"));
        assert!(modern.contains("margin-bottom: 0.65em;"));
        assert!(modern.contains("text-align: left;"));
        assert!(!modern.contains("first-letter"));

        let compact = TypographyConfig::from_preset(ReadingPreset::Compact).build_override_css();
        assert!(compact.contains("line-height: 1.32;"));
        assert!(compact.contains("text-indent: 1em;"));
        assert!(compact.contains("margin-bottom: 0.2em;"));
        assert!(compact.contains("font-size: 0.92em;"));
        assert!(compact.contains("font-size: 0.85em;"));

        let accessible =
            TypographyConfig::from_preset(ReadingPreset::Accessible).build_override_css();
        assert!(accessible.contains("line-height: 1.75;"));
        assert!(accessible.contains("margin-bottom: 0.85em;"));
        assert!(accessible.contains("letter-spacing: 0.03em;"));
        assert!(accessible.contains("text-align: left;"));
        assert!(accessible.contains("hyphens: none;"));
        assert!(!accessible.contains("first-letter"));

        let technical =
            TypographyConfig::from_preset(ReadingPreset::Technical).build_override_css();
        assert!(technical.contains("line-height: 1.5;"));
        assert!(technical.contains("margin-bottom: 0.55em;"));
        assert!(technical.contains("font-size: 0.88em;"));
        assert!(technical.contains("font-family: monospace;"));
        assert!(technical.contains("border: 0.8pt solid #c8c8c8;"));
        assert!(technical.contains("padding: 6pt 8pt;"));
        assert!(technical.contains("text-align: left;"));
    }

    #[test]
    fn numeric_overrides_clamp_cleanly() {
        let extreme = TypographyConfig {
            preset: ReadingPreset::Publisher,
            line_height_pct: 400,
            paragraph_spacing_pct: 999,
            paragraph_indent_pct: 999,
            drop_caps: false,
            justify_text: Some(true),
            letter_spacing_milli_em: 999,
            code_font_scale_pct: 20,
            custom_css: String::new(),
        };
        let css = extreme.build_override_css();
        assert!(css.contains("line-height: 2.2;"));
        assert!(css.contains("margin-bottom: 1.5em;"));
        assert!(css.contains("text-indent: 2.5em;"));
        assert!(css.contains("letter-spacing: 0.25em;"));
        assert!(css.contains("font-size: 0.7em;"));

        let low_lh = TypographyConfig {
            line_height_pct: 50,
            code_font_scale_pct: 200,
            ..Default::default()
        };
        let css_low = low_lh.build_override_css();
        assert!(css_low.contains("line-height: 1.1;"));
        assert!(css_low.contains("font-size: 1.15em;"));
    }

    #[test]
    fn custom_css_is_sanitized_and_capped_at_32_kib_safely() {
        let dirty = concat!(
            "\0\x07</STYLE><script>alert(1)</script>\r\n",
            "@IMPORT url(\"https://evil.example/track.css\");\r\n",
            "p { color: #222; width: expression(alert(1)); background: url(javascript:alert(1)); }\n",
            "div > p { margin-bottom: 0.5em; behavior: url(x.htc); }\n",
            "/* safe comment */\n"
        );
        let clean = sanitize_custom_css(dirty);
        assert!(!clean.contains('\0'));
        assert!(!clean.contains('\x07'));
        assert!(!clean.contains('\r'));
        assert!(!clean.to_ascii_lowercase().contains("</style"));
        assert!(!clean.to_ascii_lowercase().contains("<script"));
        assert!(!clean.to_ascii_lowercase().contains("alert(1)"));
        assert!(!clean.to_ascii_lowercase().contains("@import"));
        assert!(!clean.to_ascii_lowercase().contains("expression("));
        assert!(!clean.to_ascii_lowercase().contains("javascript:"));
        assert!(!clean.to_ascii_lowercase().contains("behavior:"));
        assert!(clean.contains("p { color: #222;"));
        assert!(clean.contains("div > p { margin-bottom: 0.5em;"));
        assert!(clean.contains("/* safe comment */"));

        // Truncation cap at 32 KiB including multi-byte UTF-8 right on the boundary
        let prefix = "p { color: #111; } /* ";
        let mut oversized = String::from(prefix);
        while oversized.len() < MAX_CUSTOM_CSS_BYTES - 1 {
            oversized.push('a');
        }
        // Push multi-byte characters spanning byte 32,768
        oversized.push_str("日本語テスト—extra trailing bytes that must be truncated");
        assert!(oversized.len() > MAX_CUSTOM_CSS_BYTES);

        let capped = sanitize_custom_css(&oversized);
        assert!(capped.len() <= MAX_CUSTOM_CSS_BYTES);
        assert!(capped.len() >= MAX_CUSTOM_CSS_BYTES - 4);
        assert!(capped.starts_with(prefix));

        // Verify custom_css is appended after preset rules
        let mut cfg = TypographyConfig::from_preset(ReadingPreset::Modern);
        cfg.custom_css = "h1 { text-align: center; }".to_owned();
        let combined = cfg.build_override_css();
        let p_pos = combined.find("p {").unwrap();
        let custom_pos = combined.find("h1 { text-align: center; }").unwrap();
        assert!(custom_pos > p_pos);
    }

    #[test]
    fn serde_round_trip_and_missing_field_defaults() {
        // Empty JSON object deserializes to default no-op config with code_font_scale_pct = 92
        let from_empty: TypographyConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(from_empty, TypographyConfig::default());
        assert!(from_empty.is_noop());

        // Partial JSON preserves defaults for omitted fields
        let partial: TypographyConfig =
            serde_json::from_str(r#"{"preset":"technical","drop_caps":true}"#).unwrap();
        assert_eq!(partial.preset, ReadingPreset::Technical);
        assert!(partial.drop_caps);
        assert_eq!(partial.code_font_scale_pct, DEFAULT_CODE_SCALE_PCT);
        assert_eq!(partial.justify_text, None);
        assert!(partial.custom_css.is_empty());

        // Full round-trip for every preset plus custom overrides
        for &preset in ReadingPreset::all() {
            let mut cfg = TypographyConfig::from_preset(preset);
            if preset != ReadingPreset::Publisher {
                cfg.custom_css = "blockquote { font-style: italic; }".to_owned();
            }
            let json = serde_json::to_string(&cfg).unwrap();
            assert!(json.contains(&format!("\"{}\"", preset.as_str())));
            let decoded: TypographyConfig = serde_json::from_str(&json).unwrap();
            assert_eq!(decoded, cfg);
        }
    }
}
