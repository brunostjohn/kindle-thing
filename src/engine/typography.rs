#[cfg(test)]
use crate::engine::images::encode_opaque_jpeg_rgb;
use crate::engine::{
    books::{percent_decode, resolve_zip_relative},
    epub_rich::parse_css_color_argb,
};
use anyhow::{Context as _, Result, bail};
use html5ever::{ParseOpts, parse_document, tendril::TendrilSink as _};
use image::{Rgb, RgbImage};
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fmt::Write as _,
    fs::File,
    io::{Cursor, Read as _},
    path::Path,
};

pub const DEFAULT_CODE_SCALE_PCT: u16 = 92;
pub const MIN_LINE_HEIGHT_PCT: u16 = 110;
pub const MAX_LINE_HEIGHT_PCT: u16 = 220;
pub const MAX_PARAGRAPH_SPACING_PCT: u16 = 150;
pub const MAX_PARAGRAPH_INDENT_PCT: u16 = 250;
pub const MAX_LETTER_SPACING_MILLI_EM: u16 = 250;
pub const MIN_CODE_SCALE_PCT: u16 = 70;
pub const MAX_CODE_SCALE_PCT: u16 = 115;
pub const MAX_CUSTOM_CSS_BYTES: usize = 32 * 1024;

#[cfg(test)]
pub const PREVIEW_WIDTH: u32 = 340;
#[cfg(test)]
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

    pub(crate) fn effective_line_height_pct(&self) -> Option<u16> {
        if self.line_height_pct == 0 {
            None
        } else {
            Some(
                self.line_height_pct
                    .clamp(MIN_LINE_HEIGHT_PCT, MAX_LINE_HEIGHT_PCT),
            )
        }
    }

    pub(crate) fn effective_paragraph_spacing_pct(&self) -> u16 {
        self.paragraph_spacing_pct.min(MAX_PARAGRAPH_SPACING_PCT)
    }

    pub(crate) fn effective_paragraph_indent_pct(&self) -> u16 {
        self.paragraph_indent_pct.min(MAX_PARAGRAPH_INDENT_PCT)
    }

    pub(crate) fn effective_letter_spacing_milli_em(&self) -> u16 {
        self.letter_spacing_milli_em
            .min(MAX_LETTER_SPACING_MILLI_EM)
    }

    pub(crate) fn effective_code_scale_pct(&self) -> u16 {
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

/// Conservative O(N) scan returning `true` only when `raw` is already normalized ASCII CSS under
/// `MAX_CUSTOM_CSS_BYTES` containing none of the tokens `sanitize_custom_css_pass` could ever
/// strip (`<`, `>`, `@`, `(`, `behavior`, `-moz-binding`, `javascript:`, `vbscript:`).
fn is_trivially_clean_custom_css(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.len() > MAX_CUSTOM_CSS_BYTES {
        return false;
    }
    let mut has_colon = false;
    for &b in bytes {
        if !matches!(b, 0x20..=0x7E | b'\n' | b'\t') {
            return false;
        }
        if matches!(b, b'<' | b'>' | b'@' | b'(') {
            return false;
        }
        if b == b':' {
            has_colon = true;
        }
    }
    if has_colon {
        if bytes.len() >= 8
            && bytes
                .windows(8)
                .any(|w| w.eq_ignore_ascii_case(b"behavior") || w.eq_ignore_ascii_case(b"vbscript"))
        {
            return false;
        }
        if bytes.len() >= 10
            && bytes
                .windows(10)
                .any(|w| w.eq_ignore_ascii_case(b"javascript"))
        {
            return false;
        }
        if bytes.len() >= 12
            && bytes
                .windows(12)
                .any(|w| w.eq_ignore_ascii_case(b"-moz-binding"))
        {
            return false;
        }
    }
    true
}

/// Sanitize user-supplied custom CSS by removing control characters, HTML breakout tags,
/// `@import` rules, unsafe script/network URIs, and legacy script expressions, then safely
/// capping the UTF-8 byte length at [`MAX_CUSTOM_CSS_BYTES`] (32 KiB).
pub fn sanitize_custom_css(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    if is_trivially_clean_custom_css(raw) {
        return raw.trim().to_owned();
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

    // Pass 2: strip unsafe directives and HTML tags to a fixed point (blocks nested reconstruction
    // like `</st</style>yle>`), while preserving valid CSS (including `>` and safe comments).
    let mut current = normalized;
    for _ in 0..4 {
        let next = sanitize_custom_css_pass(&current);
        if next == current {
            break;
        }
        current = next;
    }

    let trimmed = current.trim();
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

fn skip_css_ws_and_comments(s: &str) -> usize {
    let bytes = s.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        if bytes[idx].is_ascii_whitespace() {
            idx += 1;
            continue;
        }
        if idx + 1 < bytes.len() && bytes[idx] == b'/' && bytes[idx + 1] == b'*' {
            if let Some(end_rel) = s[idx + 2..].find("*/") {
                idx += 2 + end_rel + 2;
                continue;
            } else {
                return bytes.len();
            }
        }
        break;
    }
    idx
}

fn strip_css_comments_for_inspection(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut idx = 0usize;
    while idx < bytes.len() {
        if idx + 1 < bytes.len() && bytes[idx] == b'/' && bytes[idx + 1] == b'*' {
            if let Some(end_rel) = s[idx + 2..].find("*/") {
                idx += 2 + end_rel + 2;
                continue;
            } else {
                break;
            }
        }
        let ch = s[idx..].chars().next().unwrap();
        out.push(ch);
        idx += ch.len_utf8();
    }
    out
}

fn sanitize_custom_css_pass(normalized: &str) -> String {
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

        // Strip legacy IE `expression(...)` (tolerating whitespace/comments before `(`)
        if let Some(after_kw) = rest_lower.strip_prefix("expression")
            && (i == 0
                || !lower_bytes[i - 1].is_ascii_alphanumeric()
                    && lower_bytes[i - 1] != b'-'
                    && lower_bytes[i - 1] != b'_')
        {
            let ws_len = skip_css_ws_and_comments(after_kw);
            if after_kw[ws_len..].starts_with('(') {
                i += "expression".len() + ws_len + 1;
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
        }

        // Strip `behavior:` and `-moz-binding:` declarations (without matching e.g. `scroll-behavior:`)
        let prev_is_ident = i > 0
            && (lower_bytes[i - 1].is_ascii_alphanumeric()
                || lower_bytes[i - 1] == b'-'
                || lower_bytes[i - 1] == b'_');
        if !prev_is_ident
            && let Some(after_kw) = rest_lower
                .strip_prefix("behavior")
                .or_else(|| rest_lower.strip_prefix("-moz-binding"))
        {
            let ws_len = skip_css_ws_and_comments(after_kw);
            if after_kw[ws_len..].starts_with(':') {
                while i < len && bytes[i] != b';' && bytes[i] != b'}' && bytes[i] != b'\n' {
                    i += 1;
                }
                if i < len && bytes[i] == b';' {
                    i += 1;
                }
                continue;
            }
        }

        // Strip unsafe schemes (including protocol-relative `//`) inside `url(...)`
        if !prev_is_ident && let Some(after_kw) = rest_lower.strip_prefix("url") {
            let ws_len = skip_css_ws_and_comments(after_kw);
            if after_kw[ws_len..].starts_with('(')
                && let Some(close_rel) = rest_lower["url".len() + ws_len + 1..].find(')')
            {
                let inner_start = "url".len() + ws_len + 1;
                let inner_clean = strip_css_comments_for_inspection(
                    &rest_lower[inner_start..inner_start + close_rel],
                );
                let inner = inner_clean
                    .trim()
                    .trim_matches(|c: char| c == '"' || c == '\'' || c.is_ascii_whitespace());
                let is_unsafe = inner.starts_with("http:")
                    || inner.starts_with("https:")
                    || inner.starts_with("//")
                    || inner.starts_with("file:")
                    || inner.starts_with("ftp:")
                    || inner.starts_with("javascript:")
                    || inner.starts_with("vbscript:")
                    || inner.starts_with("data:");
                if is_unsafe {
                    i += inner_start + close_rel + 1;
                    continue;
                }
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
    out
}

// ============================================================================
// Synthetic E-Ink Page Preview Renderer (340 × 210 pure-Rust RGB -> JPEG)
// ============================================================================

#[cfg(test)]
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

#[cfg(test)]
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

#[cfg(test)]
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

#[cfg(test)]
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

#[cfg(test)]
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
#[cfg(test)]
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

#[cfg(test)]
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

#[cfg(test)]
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

#[cfg(test)]
fn draw_text_5x7_centered(img: &mut RgbImage, text: &str, cx: u32, y: u32, color: Rgb<u8>) {
    let count = text.chars().count() as u32;
    let total_w = count.saturating_mul(6).saturating_sub(1);
    let x = cx.saturating_sub(total_w / 2);
    draw_text_5x7_left(img, text, x, y, color);
}

#[cfg(test)]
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

// ============================================================================
// Live Kindle-Viewport Typography Preview & EPUB TOC / Excerpt Inspector
// ============================================================================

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
pub(crate) struct LivePalette {
    pub(crate) paper: Rgb<u8>,
    pub(crate) ink: Rgb<u8>,
    pub(crate) muted: Rgb<u8>,
    pub(crate) code_bg: Rgb<u8>,
    pub(crate) border: Rgb<u8>,
    pub(crate) para_bg: Option<Rgb<u8>>,
    pub(crate) heading_ink: Rgb<u8>,
    pub(crate) code_ink: Rgb<u8>,
}

impl LivePalette {
    pub(crate) const fn from_theme(theme: PreviewTheme) -> Self {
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
    pub(crate) fn to_px(self, base_em_px: f32, container_w: f32) -> f32 {
        match self {
            Self::Em(v) => v * base_em_px,
            Self::Px(px) => px,
            Self::Pct(pct) => (pct / 100.0) * container_w,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CustomCssOverrides {
    pub(crate) line_height: Option<f32>,
    pub(crate) text_indent: Option<CssLength>,
    pub(crate) margin_bottom: Option<CssLength>,
    pub(crate) text_align: Option<LiveTextAlign>,
    pub(crate) letter_spacing_em: Option<f32>,
    pub(crate) font_size_mult: Option<f32>,
    pub(crate) body_color: Option<Rgb<u8>>,
    pub(crate) para_color: Option<Rgb<u8>>,
    pub(crate) body_bg: Option<Rgb<u8>>,
    pub(crate) para_bg: Option<Rgb<u8>>,
    pub(crate) margin_left: Option<CssLength>,
    pub(crate) margin_right: Option<CssLength>,
    pub(crate) heading_align: Option<LiveTextAlign>,
    pub(crate) heading_color: Option<Rgb<u8>>,
    pub(crate) code_font_size_mult: Option<f32>,
    pub(crate) code_bg: Option<Rgb<u8>>,
    pub(crate) code_color: Option<Rgb<u8>>,
}

impl CustomCssOverrides {
    pub(crate) fn merged_with(&self, overlay: &Self) -> Self {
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

#[derive(Clone, Copy, Default)]
struct SelectorScope {
    body: bool,
    para: bool,
    heading: bool,
    code: bool,
}

fn strip_css_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find("*/") {
            rest = &after[end + 2..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn classify_css_selector_list(selectors: &str) -> SelectorScope {
    let mut scope = SelectorScope::default();
    for raw_sel in selectors.split(',') {
        let sel = raw_sel.trim().to_ascii_lowercase();
        if sel.is_empty()
            || sel.contains("::first-letter")
            || sel.contains(":first-letter")
            || sel.contains("::before")
            || sel.contains(":before")
            || sel.contains("::after")
            || sel.contains(":after")
            || sel.contains(".chapter-lead")
        {
            continue;
        }
        if matches!(sel.as_str(), "body" | "html" | "*" | "@page")
            || sel.starts_with("body.")
            || sel.starts_with("body#")
            || sel.starts_with("@page ")
        {
            scope.body = true;
            continue;
        }
        if matches!(sel.as_str(), "p" | "div" | "section" | "article" | "main")
            || sel.starts_with("p.")
            || sel.starts_with("p#")
            || sel.ends_with(" p")
            || sel.ends_with(">p")
            || sel.ends_with("+p")
            || sel.ends_with("~p")
        {
            scope.para = true;
            continue;
        }
        if matches!(sel.as_str(), "h1" | "h2" | "h3")
            || sel.starts_with("h1.")
            || sel.starts_with("h2.")
            || sel.starts_with("h1#")
            || sel.starts_with("h2#")
            || sel.ends_with(" h1")
            || sel.ends_with(" h2")
            || sel.ends_with(">h1")
            || sel.ends_with(">h2")
        {
            scope.heading = true;
            continue;
        }
        if matches!(sel.as_str(), "pre" | "code")
            || sel.starts_with("pre.")
            || sel.starts_with("code.")
            || sel.ends_with(" pre")
            || sel.ends_with(" code")
            || sel.ends_with(">pre")
            || sel.ends_with(">code")
        {
            scope.code = true;
        }
    }
    scope
}

fn parse_css_color_rgb(raw: &str) -> Option<Rgb<u8>> {
    let argb = parse_css_color_argb(raw)?;
    let r = ((argb >> 16) & 0xFF) as u8;
    let g = ((argb >> 8) & 0xFF) as u8;
    let b = (argb & 0xFF) as u8;
    Some(Rgb([r, g, b]))
}

fn parse_css_length(raw: &str) -> Option<CssLength> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || matches!(s.as_str(), "auto" | "none" | "inherit" | "initial") {
        return None;
    }
    if s == "0" {
        return Some(CssLength::Px(0.0));
    }
    if let Some(n) = s.strip_suffix("rem").or_else(|| s.strip_suffix("em")) {
        let v = n.trim().parse::<f32>().ok()?;
        return v.is_finite().then_some(CssLength::Em(v));
    }
    if let Some(n) = s.strip_suffix("px") {
        let v = n.trim().parse::<f32>().ok()?;
        return v.is_finite().then_some(CssLength::Px(v));
    }
    if let Some(n) = s.strip_suffix("pt") {
        let v = n.trim().parse::<f32>().ok()?;
        return v.is_finite().then_some(CssLength::Px(v * (4.0 / 3.0)));
    }
    if let Some(n) = s.strip_suffix('%') {
        let v = n.trim().parse::<f32>().ok()?;
        return v.is_finite().then_some(CssLength::Pct(v));
    }
    if let Some(n) = s.strip_suffix("ch") {
        let v = n.trim().parse::<f32>().ok()?;
        return v.is_finite().then_some(CssLength::Em(v * 0.55));
    }
    None
}

fn parse_css_line_height(raw: &str) -> Option<f32> {
    let s = raw.trim().to_ascii_lowercase();
    if s == "normal" {
        return Some(1.45);
    }
    let ratio = if let Some(n) = s.strip_suffix('%') {
        n.trim().parse::<f32>().ok()? / 100.0
    } else if let Some(n) = s.strip_suffix("rem").or_else(|| s.strip_suffix("em")) {
        n.trim().parse::<f32>().ok()?
    } else if let Some(n) = s.strip_suffix("px") {
        n.trim().parse::<f32>().ok()? / 16.0
    } else if let Some(n) = s.strip_suffix("pt") {
        n.trim().parse::<f32>().ok()? / 12.0
    } else {
        s.parse::<f32>().ok()?
    };
    ratio.is_finite().then_some(ratio.clamp(1.0, 2.6))
}

fn parse_css_font_size_mult(raw: &str) -> Option<f32> {
    let s = raw.trim().to_ascii_lowercase();
    let mult = match s.as_str() {
        "xx-small" => 0.72,
        "x-small" => 0.80,
        "small" | "smaller" => 0.88,
        "medium" => 1.0,
        "large" | "larger" => 1.15,
        "x-large" => 1.32,
        "xx-large" => 1.50,
        _ => {
            if let Some(n) = s.strip_suffix('%') {
                n.trim().parse::<f32>().ok()? / 100.0
            } else if let Some(n) = s.strip_suffix("rem").or_else(|| s.strip_suffix("em")) {
                n.trim().parse::<f32>().ok()?
            } else if let Some(n) = s.strip_suffix("px") {
                n.trim().parse::<f32>().ok()? / 16.0
            } else if let Some(n) = s.strip_suffix("pt") {
                n.trim().parse::<f32>().ok()? / 12.0
            } else {
                return None;
            }
        }
    };
    mult.is_finite().then_some(mult.clamp(0.65, 1.85))
}

fn parse_css_letter_spacing_em(raw: &str) -> Option<f32> {
    let s = raw.trim().to_ascii_lowercase();
    if s == "normal" || s == "0" {
        return Some(0.0);
    }
    let em = if let Some(n) = s.strip_suffix("rem").or_else(|| s.strip_suffix("em")) {
        n.trim().parse::<f32>().ok()?
    } else if let Some(n) = s.strip_suffix("px") {
        n.trim().parse::<f32>().ok()? / 16.0
    } else if let Some(n) = s.strip_suffix("pt") {
        n.trim().parse::<f32>().ok()? / 12.0
    } else {
        return None;
    };
    em.is_finite().then_some(em.clamp(-0.04, 0.35))
}

fn parse_css_text_align(raw: &str) -> Option<LiveTextAlign> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "left" | "start" => Some(LiveTextAlign::Left),
        "right" | "end" => Some(LiveTextAlign::Right),
        "center" => Some(LiveTextAlign::Center),
        "justify" => Some(LiveTextAlign::Justify),
        _ => None,
    }
}

fn apply_css_declarations(decls: &str, scope: SelectorScope, out: &mut CustomCssOverrides) {
    let text_scope = scope.body || scope.para;
    for raw_decl in decls.split(';') {
        let Some((k, v)) = raw_decl.split_once(':') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.split("!important").next().unwrap_or(v).trim();
        if val.is_empty() {
            continue;
        }
        match key.as_str() {
            "line-height" if text_scope => {
                if let Some(lh) = parse_css_line_height(val) {
                    out.line_height = Some(lh);
                }
            }
            "text-indent" if text_scope => {
                if let Some(len) = parse_css_length(val) {
                    out.text_indent = Some(len);
                }
            }
            "margin-bottom" if scope.para => {
                if let Some(len) = parse_css_length(val) {
                    out.margin_bottom = Some(len);
                }
            }
            "margin-left" if text_scope => {
                if let Some(len) = parse_css_length(val) {
                    out.margin_left = Some(len);
                }
            }
            "margin-right" if text_scope => {
                if let Some(len) = parse_css_length(val) {
                    out.margin_right = Some(len);
                }
            }
            "margin" if text_scope => {
                let toks: Vec<&str> = val.split_whitespace().collect();
                let (mb, mr, ml) = match toks.len() {
                    1 => (
                        parse_css_length(toks[0]),
                        parse_css_length(toks[0]),
                        parse_css_length(toks[0]),
                    ),
                    2 => (
                        parse_css_length(toks[0]),
                        parse_css_length(toks[1]),
                        parse_css_length(toks[1]),
                    ),
                    3 => (
                        parse_css_length(toks[2]),
                        parse_css_length(toks[1]),
                        parse_css_length(toks[1]),
                    ),
                    4.. => (
                        parse_css_length(toks[2]),
                        parse_css_length(toks[1]),
                        parse_css_length(toks[3]),
                    ),
                    _ => (None, None, None),
                };
                if scope.para
                    && let Some(b) = mb
                {
                    out.margin_bottom = Some(b);
                }
                if let Some(l) = ml {
                    out.margin_left = Some(l);
                }
                if let Some(r) = mr {
                    out.margin_right = Some(r);
                }
            }
            "text-align" => {
                if let Some(align) = parse_css_text_align(val) {
                    if text_scope {
                        out.text_align = Some(align);
                    }
                    if scope.heading {
                        out.heading_align = Some(align);
                    }
                }
            }
            "letter-spacing" if text_scope => {
                if let Some(em) = parse_css_letter_spacing_em(val) {
                    out.letter_spacing_em = Some(em);
                }
            }
            "font-size" => {
                if let Some(mult) = parse_css_font_size_mult(val) {
                    if text_scope {
                        out.font_size_mult = Some(mult);
                    }
                    if scope.code {
                        out.code_font_size_mult = Some(mult);
                    }
                }
            }
            "color" => {
                if let Some(rgb) = parse_css_color_rgb(val) {
                    if scope.body {
                        out.body_color = Some(rgb);
                    }
                    if scope.para {
                        out.para_color = Some(rgb);
                    }
                    if scope.heading {
                        out.heading_color = Some(rgb);
                    }
                    if scope.code {
                        out.code_color = Some(rgb);
                    }
                }
            }
            "background-color" | "background" => {
                if let Some(rgb) = parse_css_color_rgb(val) {
                    if scope.body {
                        out.body_bg = Some(rgb);
                    } else if scope.para {
                        out.para_bg = Some(rgb);
                    }
                    if scope.code {
                        out.code_bg = Some(rgb);
                    }
                }
            }
            _ => {}
        }
    }
}

fn find_matching_brace(s: &str) -> Option<usize> {
    let mut depth = 1usize;
    for (idx, b) in s.bytes().enumerate() {
        match b {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

const MAX_CSS_BLOCK_DEPTH: usize = 32;

fn parse_css_blocks(css: &str, out: &mut CustomCssOverrides) {
    parse_css_blocks_inner(css, out, 0);
}

fn parse_css_blocks_inner(css: &str, out: &mut CustomCssOverrides, depth: usize) {
    if depth >= MAX_CSS_BLOCK_DEPTH {
        return;
    }
    let mut rest = css.trim();
    if rest.is_empty() {
        return;
    }
    if !rest.contains('{') {
        apply_css_declarations(
            rest,
            SelectorScope {
                body: true,
                para: true,
                heading: false,
                code: false,
            },
            out,
        );
        return;
    }

    while let Some(open) = rest.find('{') {
        let sel = rest[..open].trim();
        let after_open = &rest[open + 1..];
        let sel_lower = sel.to_ascii_lowercase();
        if sel_lower.starts_with("@media") || sel_lower.starts_with("@supports") {
            if let Some(close) = find_matching_brace(after_open) {
                parse_css_blocks_inner(&after_open[..close], out, depth + 1);
                rest = after_open[close + 1..].trim_start();
            } else {
                parse_css_blocks_inner(after_open, out, depth + 1);
                break;
            }
            continue;
        }
        if sel_lower.starts_with("@font-face") || sel_lower.starts_with("@keyframes") {
            if let Some(close) = find_matching_brace(after_open) {
                rest = after_open[close + 1..].trim_start();
            } else {
                break;
            }
            continue;
        }

        // Support live unclosed blocks while the user is actively typing in the CSS editor
        let (body, next_rest) = if let Some(close) = after_open.find('}') {
            (&after_open[..close], after_open[close + 1..].trim_start())
        } else {
            (after_open, "")
        };
        let scope = classify_css_selector_list(sel);
        if scope.body || scope.para || scope.heading || scope.code {
            apply_css_declarations(body, scope, out);
        }
        rest = next_rest;
    }
}

pub(crate) fn parse_custom_css_overrides(raw: &str) -> CustomCssOverrides {
    let sanitized = sanitize_custom_css(raw);
    if sanitized.is_empty() {
        return CustomCssOverrides::default();
    }
    let stripped = strip_css_comments(&sanitized);
    let mut overrides = CustomCssOverrides::default();
    parse_css_blocks(&stripped, &mut overrides);
    overrides
}

pub(crate) fn default_live_excerpt() -> LiveBookExcerpt {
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

/// Render a fast pure-Rust live Kindle-viewport page preview visualizing the active
/// [`TypographyConfig`], viewport profile, E-Ink theme, font scale, custom CSS overrides,
/// and optional real book excerpt.
#[cfg_attr(not(test), allow(dead_code))]
pub fn render_live_typography_preview(
    config: &TypographyConfig,
    opts: &PreviewRenderOptions,
) -> RgbImage {
    let (w, h) = opts.viewport.canvas_size();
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

    let mut img = RgbImage::from_pixel(w, h, palette.paper);

    // Subtle outer page frame
    draw_rect_outline(&mut img, 0, 0, w - 1, h - 1, palette.border);

    let (base_margin_x, base_scale) = match opts.viewport {
        PreviewViewport::Paperwhite => (30.0f32, 1.18f32),
        PreviewViewport::Scribe => (36.0f32, 1.20f32),
        PreviewViewport::Basic => (24.0f32, 1.12f32),
    };

    let font_scale_pct = opts.font_scale_pct.clamp(75, 150);
    let compact_mult = if config.preset == ReadingPreset::Compact {
        0.92f32
    } else {
        1.0f32
    };
    let css_font_mult = css.font_size_mult.unwrap_or(1.0);
    let body_scale = (base_scale * (font_scale_pct as f32 / 100.0) * compact_mult * css_font_mult)
        .clamp(0.72, 2.35);
    let em_px = body_scale * 10.0;

    let ml_extra = css
        .margin_left
        .map_or(0.0, |l| l.to_px(em_px, w as f32))
        .clamp(-base_margin_x * 0.5, w as f32 * 0.26);
    let mr_extra = css
        .margin_right
        .map_or(0.0, |l| l.to_px(em_px, w as f32))
        .clamp(-base_margin_x * 0.5, w as f32 * 0.26);

    let left = (base_margin_x + ml_extra).clamp(12.0, w as f32 * 0.36);
    let right = (w as f32 - base_margin_x - mr_extra).clamp(left + 120.0, w as f32 - 12.0);
    let content_w = (right - left).max(120.0);

    let fallback_excerpt;
    let excerpt = match opts.custom_excerpt.as_ref() {
        Some(ex) if !ex.paragraphs.is_empty() || !ex.chapter_title.trim().is_empty() => ex,
        _ => {
            fallback_excerpt = default_live_excerpt();
            &fallback_excerpt
        }
    };

    // Top running header (book title)
    let header_scale = (base_scale * 0.72).clamp(0.76, 0.94);
    let book_title = if excerpt.book_title.trim().is_empty() {
        "Kindle Preview"
    } else {
        excerpt.book_title.trim()
    };
    let header_text = truncate_text_to_width(book_title, content_w, header_scale, false, 0.25);
    let header_w = measure_text_width(&header_text, header_scale, false, false, 0.25);
    let header_x = left + ((content_w - header_w) * 0.5).max(0.0);
    draw_text_aa(
        &mut img,
        &TextDrawSpec {
            text: &header_text,
            x: header_x,
            y: 12.0,
            scale: header_scale,
            bold: false,
            mono: false,
            tracking_px: 0.25,
            color: palette.muted,
        },
    );
    let chrome_rule = mix_rgb(palette.border, palette.paper, 0.65);
    draw_hline(&mut img, left as u32, right as u32, 29, chrome_rule);

    // Bottom Kindle progress footer
    let footer_rule_y = h.saturating_sub(28);
    draw_hline(
        &mut img,
        left as u32,
        right as u32,
        footer_rule_y,
        chrome_rule,
    );
    let footer_scale = (base_scale * 0.72).clamp(0.76, 0.94);
    draw_text_aa(
        &mut img,
        &TextDrawSpec {
            text: "Loc 142 of 3840 · 4%",
            x: left,
            y: (footer_rule_y + 7) as f32,
            scale: footer_scale,
            bold: false,
            mono: false,
            tracking_px: 0.1,
            color: palette.muted,
        },
    );
    // Subtle mini progress track on the right of footer
    let bar_w = 48u32;
    let bar_x1 = (right as u32).min(w.saturating_sub(12));
    let bar_x0 = bar_x1.saturating_sub(bar_w);
    let bar_y = footer_rule_y + 12;
    if bar_x0 > (left as u32) + 140 {
        fill_rect(&mut img, bar_x0, bar_y, bar_x1, bar_y + 3, palette.border);
        fill_rect(
            &mut img,
            bar_x0,
            bar_y,
            bar_x0 + 8,
            bar_y + 3,
            palette.muted,
        );
    }

    // Derive live typography layout metrics
    let line_height_ratio = css.line_height.unwrap_or_else(|| {
        config
            .effective_line_height_pct()
            .map_or(1.45, |pct| pct as f32 / 100.0)
    });
    let line_step_px = (em_px * line_height_ratio).max(body_scale * 11.2);

    let para_gap_px = if let Some(len) = css.margin_bottom {
        len.to_px(em_px, content_w).clamp(0.0, em_px * 3.0)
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
        len.to_px(em_px, content_w).clamp(0.0, content_w * 0.35)
    } else {
        let eff_pi = if config.is_noop()
            || (config.preset == ReadingPreset::Publisher && config.paragraph_indent_pct == 0)
        {
            100u16
        } else {
            config.effective_paragraph_indent_pct()
        };
        ((eff_pi as f32 / 100.0) * em_px).clamp(0.0, content_w * 0.35)
    };

    let text_align = css.text_align.unwrap_or(match config.justify_text {
        Some(true) | None => LiveTextAlign::Justify,
        Some(false) => LiveTextAlign::Left,
    });

    let tracking_em = css
        .letter_spacing_em
        .unwrap_or(config.effective_letter_spacing_milli_em() as f32 / 1000.0);
    let tracking_px = tracking_em * em_px;

    let mut y = 42.0f32;

    // Chapter heading
    let chapter_title = excerpt.chapter_title.trim();
    if !chapter_title.is_empty() {
        let title_scale = (body_scale * 1.24).clamp(0.96, 2.35);
        let title_step = title_scale * 13.5;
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
        let title_lines = wrap_paragraph_lines(
            chapter_title,
            content_w,
            content_w,
            0,
            title_scale,
            true,
            tracking_px * 0.5,
        );
        for line in title_lines.iter().take(2) {
            if y + title_scale * 10.0 > footer_rule_y as f32 - 40.0 {
                break;
            }
            draw_wrapped_line(
                &mut img,
                &WrappedLineDraw {
                    words: &line.words,
                    x0: left,
                    avail_w: content_w,
                    y,
                    scale: title_scale,
                    bold: true,
                    tracking_px: tracking_px * 0.5,
                    align: if title_align == LiveTextAlign::Justify {
                        LiveTextAlign::Left
                    } else {
                        title_align
                    },
                    is_last_line: true,
                    color: palette.heading_ink,
                },
            );
            y += title_step;
        }
        // Subtle ornamental divider beneath chapter heading
        let rule_y = (y + 2.0) as u32;
        let rule_len = 52u32.min(content_w as u32);
        let rule_x0 = match title_align {
            LiveTextAlign::Center => (left + (content_w - rule_len as f32) * 0.5) as u32,
            LiveTextAlign::Right => (right - rule_len as f32) as u32,
            LiveTextAlign::Left | LiveTextAlign::Justify => left as u32,
        };
        if rule_y + 12 < footer_rule_y {
            draw_hline(
                &mut img,
                rule_x0,
                rule_x0 + rule_len,
                rule_y,
                palette.border,
            );
        }
        y += (em_px * 0.85).clamp(8.0, 18.0);
    }

    // Pre-calculate optional monospace code block reservation
    let code_lines: Vec<String> = excerpt
        .code_sample
        .as_deref()
        .map(|raw| {
            raw.lines()
                .map(|l| l.replace('\t', "  "))
                .filter(|l| !l.trim().is_empty())
                .take(4)
                .collect()
        })
        .unwrap_or_default();

    let code_scale_mult = config.effective_code_scale_pct() as f32 / 100.0;
    let css_code_mult = css.code_font_size_mult.unwrap_or(1.0);
    let code_scale = (body_scale * code_scale_mult * css_code_mult * 0.90).clamp(0.62, 1.85);
    let code_line_step = (code_scale * 13.5).max(8.5);
    let code_pad_y = if config.preset == ReadingPreset::Technical {
        10.0f32
    } else {
        8.0f32
    };
    let code_box_h = if code_lines.is_empty() {
        0.0
    } else {
        code_pad_y * 2.0 + code_lines.len() as f32 * code_line_step
    };

    let footer_limit = footer_rule_y as f32 - 8.0;
    let max_body_y = if code_lines.is_empty() {
        footer_limit
    } else {
        (footer_limit - code_box_h - 10.0).max(y + line_step_px * 3.0)
    };

    // Body paragraphs
    let glyph_h = body_scale * 10.5;
    for (p_idx, raw_para) in excerpt.paragraphs.iter().enumerate() {
        let para = raw_para.trim();
        if para.is_empty() || y + glyph_h > max_body_y {
            continue;
        }

        let use_drop_cap = p_idx == 0 && config.drop_caps;
        let (drop_cap_char, body_text): (Option<char>, &str) = if use_drop_cap {
            split_drop_cap_char(para)
        } else {
            (None, para)
        };

        let mut drop_box_bottom = y;
        let (first_w, first_x_offset, wrap_rows) = if let Some(dc) = drop_cap_char {
            let drop_lines = if line_step_px >= 24.0 { 2usize } else { 3usize };
            let drop_h = ((drop_lines as f32 - 1.0) * line_step_px + body_scale * 9.5)
                .clamp(24.0, (max_body_y - y).max(24.0));
            let drop_w = (drop_h * 0.88).clamp(24.0, (content_w * 0.28).max(24.0));
            let box_x0 = left as u32;
            let box_y0 = y as u32;
            let box_x1 = (left + drop_w) as u32;
            let box_y1 = (y + drop_h) as u32;

            let dc_bg = mix_rgb(palette.code_bg, palette.paper, 0.55);
            fill_rounded_rect(&mut img, box_x0, box_y0, box_x1, box_y1, dc_bg);
            draw_rounded_outline(&mut img, box_x0, box_y0, box_x1, box_y1, palette.border);

            let mut dc_buf = [0u8; 4];
            let dc_str = dc.to_ascii_uppercase().encode_utf8(&mut dc_buf);
            let dc_scale = ((drop_h - 6.0) / 9.2).clamp(1.5, 4.4);
            let dc_gw = measure_text_width(dc_str, dc_scale, true, false, 0.0);
            let dc_x = left + ((drop_w - dc_gw) * 0.5).max(1.0);
            let dc_y = y + ((drop_h - dc_scale * 9.0) * 0.5).max(0.0) - dc_scale * 0.5;
            draw_text_aa(
                &mut img,
                &TextDrawSpec {
                    text: dc_str,
                    x: dc_x,
                    y: dc_y,
                    scale: dc_scale,
                    bold: true,
                    mono: false,
                    tracking_px: 0.0,
                    color: palette.ink,
                },
            );

            drop_box_bottom = y + drop_h + 2.0;
            let inset = drop_w + 8.0;
            ((content_w - inset).max(48.0), inset, drop_lines)
        } else if matches!(text_align, LiveTextAlign::Left | LiveTextAlign::Justify)
            && indent_px > 0.5
        {
            ((content_w - indent_px).max(60.0), indent_px, 1usize)
        } else {
            (content_w, 0.0f32, 0usize)
        };

        let lines = wrap_paragraph_lines(
            body_text,
            first_w,
            content_w,
            wrap_rows,
            body_scale,
            false,
            tracking_px,
        );

        let mut visible_count = 0usize;
        let mut test_y = y;
        for _ in &lines {
            if test_y + glyph_h > max_body_y {
                break;
            }
            visible_count += 1;
            test_y += line_step_px;
        }
        if visible_count == 0 {
            break;
        }

        // Optional custom CSS paragraph background highlight
        if let Some(pbg) = palette.para_bg {
            let bg_x0 = if drop_cap_char.is_some() {
                (left + first_x_offset).saturating_sub_f32(2.0) as u32
            } else {
                left.saturating_sub_f32(3.0) as u32
            };
            let bg_x1 = (right + 3.0).min(w as f32 - 2.0) as u32;
            let bg_y0 = y.saturating_sub_f32(2.0) as u32;
            let bg_y1 = (y + visible_count as f32 * line_step_px).min(footer_limit) as u32;
            fill_rounded_rect(&mut img, bg_x0, bg_y0, bg_x1, bg_y1, pbg);
        }

        let total_lines = lines.len();
        for (idx, line) in lines.iter().take(visible_count).enumerate() {
            let (line_x, avail_w) = if idx < wrap_rows {
                (left + first_x_offset, first_w)
            } else {
                (left, content_w)
            };
            let is_last = idx + 1 == total_lines;
            draw_wrapped_line(
                &mut img,
                &WrappedLineDraw {
                    words: &line.words,
                    x0: line_x,
                    avail_w,
                    y,
                    scale: body_scale,
                    bold: false,
                    tracking_px,
                    align: text_align,
                    is_last_line: is_last,
                    color: palette.ink,
                },
            );
            y += line_step_px;
        }

        if y < drop_box_bottom {
            y = drop_box_bottom;
        }
        y += para_gap_px;
    }

    // Optional bordered monospace code block
    if !code_lines.is_empty() {
        let min_top = y.min(footer_limit - 28.0);
        let max_top = (footer_limit - code_box_h - 2.0).max(min_top);
        let code_top = (y + 4.0).clamp(min_top, max_top);
        let code_bottom = (code_top + code_box_h).min(footer_limit);
        if code_bottom > code_top + 18.0 {
            let cx0 = left as u32;
            let cy0 = code_top as u32;
            let cx1 = right as u32;
            let cy1 = code_bottom as u32;
            fill_rounded_rect(&mut img, cx0, cy0, cx1, cy1, palette.code_bg);
            draw_rounded_outline(&mut img, cx0, cy0, cx1, cy1, palette.border);

            let is_tech = config.preset == ReadingPreset::Technical;
            if is_tech && cy1 > cy0 + 4 {
                fill_rect(&mut img, cx0 + 1, cy0 + 2, cx0 + 3, cy1 - 1, palette.muted);
            }

            let pad_x = if is_tech { 11.0f32 } else { 9.0f32 };
            let inner_w = (content_w - pad_x * 2.0).max(40.0);
            let mut cy = code_top + code_pad_y;
            for line in &code_lines {
                if cy + code_scale * 10.0 > code_bottom - 3.0 {
                    break;
                }
                let clipped = truncate_mono_to_width(line, inner_w, code_scale);
                draw_text_aa(
                    &mut img,
                    &TextDrawSpec {
                        text: &clipped,
                        x: left + pad_x,
                        y: cy,
                        scale: code_scale,
                        bold: false,
                        mono: true,
                        tracking_px: 0.0,
                        color: palette.code_ink,
                    },
                );
                cy += code_line_step;
            }
        }
    }

    img
}

trait FloatSub {
    fn saturating_sub_f32(self, rhs: f32) -> f32;
}

impl FloatSub for f32 {
    fn saturating_sub_f32(self, rhs: f32) -> f32 {
        (self - rhs).max(0.0)
    }
}

pub(crate) fn mix_rgb(a: Rgb<u8>, b: Rgb<u8>, weight_a: f32) -> Rgb<u8> {
    let wa = weight_a.clamp(0.0, 1.0);
    let wb = 1.0 - wa;
    Rgb([
        (a.0[0] as f32 * wa + b.0[0] as f32 * wb).round() as u8,
        (a.0[1] as f32 * wa + b.0[1] as f32 * wb).round() as u8,
        (a.0[2] as f32 * wa + b.0[2] as f32 * wb).round() as u8,
    ])
}

pub(crate) fn split_drop_cap_char(para: &str) -> (Option<char>, &str) {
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

struct WrappedLine {
    words: Vec<String>,
}

fn wrap_paragraph_lines(
    text: &str,
    first_line_w: f32,
    body_line_w: f32,
    narrow_rows: usize,
    scale: f32,
    bold: bool,
    tracking_px: f32,
) -> Vec<WrappedLine> {
    let space_w = (3.4 * scale + tracking_px).max(1.5);
    let mut lines: Vec<WrappedLine> = Vec::new();
    let mut cur_words: Vec<String> = Vec::new();
    let mut cur_w = 0.0f32;

    let line_limit = |row_idx: usize| -> f32 {
        if row_idx < narrow_rows {
            first_line_w
        } else {
            body_line_w
        }
    };

    for raw_word in text.split_whitespace() {
        let word = normalize_preview_text(raw_word);
        if word.is_empty() {
            continue;
        }
        let max_w = line_limit(lines.len());
        let word_w = measure_text_width(&word, scale, bold, false, tracking_px);

        if cur_words.is_empty() {
            if word_w <= max_w {
                cur_words.push(word);
                cur_w = word_w;
            } else {
                // Hard-break an overly long token so it never overflows the page margin
                let chunks = break_long_word(&word, max_w, scale, bold, tracking_px);
                for (i, chunk) in chunks.into_iter().enumerate() {
                    let cw = measure_text_width(&chunk, scale, bold, false, tracking_px);
                    if i == 0 {
                        cur_words.push(chunk);
                        cur_w = cw;
                    } else {
                        lines.push(WrappedLine {
                            words: std::mem::take(&mut cur_words),
                        });
                        cur_words.push(chunk);
                        cur_w = cw;
                    }
                }
            }
        } else if cur_w + space_w + word_w <= max_w {
            cur_words.push(word);
            cur_w += space_w + word_w;
        } else {
            lines.push(WrappedLine {
                words: std::mem::take(&mut cur_words),
            });
            let next_max_w = line_limit(lines.len());
            if word_w <= next_max_w {
                cur_words.push(word);
                cur_w = word_w;
            } else {
                let chunks = break_long_word(&word, next_max_w, scale, bold, tracking_px);
                for (i, chunk) in chunks.into_iter().enumerate() {
                    let cw = measure_text_width(&chunk, scale, bold, false, tracking_px);
                    if i == 0 {
                        cur_words.push(chunk);
                        cur_w = cw;
                    } else {
                        lines.push(WrappedLine {
                            words: std::mem::take(&mut cur_words),
                        });
                        cur_words.push(chunk);
                        cur_w = cw;
                    }
                }
            }
        }
    }

    if !cur_words.is_empty() {
        lines.push(WrappedLine { words: cur_words });
    }
    lines
}

fn break_long_word(
    word: &str,
    max_w: f32,
    scale: f32,
    bold: bool,
    tracking_px: f32,
) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut cur_w = 0.0f32;
    for ch in word.chars() {
        let adv = glyph_advance_px(ch, scale, bold, false, tracking_px);
        if !current.is_empty() && cur_w + adv > max_w {
            parts.push(std::mem::take(&mut current));
            cur_w = 0.0;
        }
        current.push(ch);
        cur_w += adv;
    }
    if !current.is_empty() {
        parts.push(current);
    }
    parts
}

struct WrappedLineDraw<'a> {
    words: &'a [String],
    x0: f32,
    avail_w: f32,
    y: f32,
    scale: f32,
    bold: bool,
    tracking_px: f32,
    align: LiveTextAlign,
    is_last_line: bool,
    color: Rgb<u8>,
}

fn draw_wrapped_line(img: &mut RgbImage, spec: &WrappedLineDraw<'_>) {
    if spec.words.is_empty() {
        return;
    }
    let space_w = (3.4 * spec.scale + spec.tracking_px).max(1.5);
    let mut word_widths: Vec<f32> = Vec::with_capacity(spec.words.len());
    let mut words_total = 0.0f32;
    for w in spec.words {
        let ww = measure_text_width(w, spec.scale, spec.bold, false, spec.tracking_px);
        word_widths.push(ww);
        words_total += ww;
    }
    let gaps = spec.words.len().saturating_sub(1);
    let natural_w = words_total + gaps as f32 * space_w;

    let (mut x, gap_w) = match spec.align {
        LiveTextAlign::Left => (spec.x0, space_w),
        LiveTextAlign::Right => (spec.x0 + (spec.avail_w - natural_w).max(0.0), space_w),
        LiveTextAlign::Center => (
            spec.x0 + ((spec.avail_w - natural_w) * 0.5).max(0.0),
            space_w,
        ),
        LiveTextAlign::Justify => {
            if !spec.is_last_line && gaps > 0 && spec.avail_w > natural_w {
                let extra = (spec.avail_w - natural_w) / gaps as f32;
                let justified_gap = (space_w + extra).min(space_w * 3.6);
                (spec.x0, justified_gap)
            } else {
                (spec.x0, space_w)
            }
        }
    };

    for (word, &ww) in spec.words.iter().zip(&word_widths) {
        draw_text_aa(
            img,
            &TextDrawSpec {
                text: word,
                x,
                y: spec.y,
                scale: spec.scale,
                bold: spec.bold,
                mono: false,
                tracking_px: spec.tracking_px,
                color: spec.color,
            },
        );
        x += ww + gap_w;
    }
}

fn truncate_text_to_width(
    text: &str,
    max_w: f32,
    scale: f32,
    bold: bool,
    tracking_px: f32,
) -> String {
    let normalized = normalize_preview_text(text);
    if measure_text_width(&normalized, scale, bold, false, tracking_px) <= max_w {
        return normalized;
    }
    let ellipsis = "...";
    let ellipsis_w = measure_text_width(ellipsis, scale, bold, false, tracking_px);
    let target = (max_w - ellipsis_w).max(0.0);
    let mut out = String::new();
    let mut cur_w = 0.0f32;
    for ch in normalized.chars() {
        let adv = glyph_advance_px(ch, scale, bold, false, tracking_px);
        if cur_w + adv > target {
            break;
        }
        out.push(ch);
        cur_w += adv;
    }
    let trimmed = out.trim_end();
    format!("{trimmed}{ellipsis}")
}

fn truncate_mono_to_width(line: &str, max_w: f32, scale: f32) -> String {
    let normalized = normalize_preview_text(line);
    let cell_w = 6.4 * scale;
    let max_chars = (max_w / cell_w).floor().max(1.0) as usize;
    normalized.chars().take(max_chars).collect()
}

fn normalize_preview_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\u{2026}' => out.push_str("..."),
            '\u{200B}' | '\u{00AD}' | '\u{FEFF}' => {}
            'À'..='Å' => out.push('A'),
            'à'..='å' => out.push('a'),
            'Ç' => out.push('C'),
            'ç' => out.push('c'),
            'È'..='Ë' => out.push('E'),
            'è'..='ë' => out.push('e'),
            'Ì'..='Ï' => out.push('I'),
            'ì'..='ï' => out.push('i'),
            'Ñ' => out.push('N'),
            'ñ' => out.push('n'),
            'Ò'..='Ö' | 'Ø' => out.push('O'),
            'ò'..='ö' | 'ø' => out.push('o'),
            'Ù'..='Ü' => out.push('U'),
            'ù'..='ü' => out.push('u'),
            'Ý' => out.push('Y'),
            'ý' | 'ÿ' => out.push('y'),
            'ß' => out.push('s'),
            '‘' | '’' => out.push('\''),
            '“' | '”' => out.push('"'),
            '–' | '−' => out.push('-'),
            '—' => out.push('—'),
            '·' | '•' => out.push('·'),
            '\u{00A0}' | '\u{2009}' | '\u{202F}' | '\t' => out.push(' '),
            c if (' '..='~').contains(&c) => out.push(c),
            _ => out.push(' '),
        }
    }
    out
}

// ============================================================================
// Crisp Analytically Anti-Aliased 8×12 Proportional & Monospace Font Engine
// ============================================================================

struct TextDrawSpec<'a> {
    text: &'a str,
    x: f32,
    y: f32,
    scale: f32,
    bold: bool,
    mono: bool,
    tracking_px: f32,
    color: Rgb<u8>,
}

fn glyph_advance_px(ch: char, scale: f32, bold: bool, mono: bool, tracking_px: f32) -> f32 {
    if mono {
        return 6.4 * scale + tracking_px;
    }
    if ch == ' ' {
        return 3.4 * scale + tracking_px;
    }
    let (w, _) = glyph_8x12(ch);
    let pad = if bold { 1.85 } else { 1.15 };
    (w as f32 + pad) * scale + tracking_px
}

fn measure_text_width(text: &str, scale: f32, bold: bool, mono: bool, tracking_px: f32) -> f32 {
    let mut total = 0.0f32;
    let mut count = 0usize;
    for ch in text.chars() {
        total += glyph_advance_px(ch, scale, bold, mono, tracking_px);
        count += 1;
    }
    if count > 0 {
        // Trim trailing inter-character tracking on the final glyph
        total = (total - tracking_px).max(0.0);
    }
    total
}

fn draw_text_aa(img: &mut RgbImage, spec: &TextDrawSpec<'_>) {
    let mut cursor_x = spec.x;
    for ch in spec.text.chars() {
        if ch != ' ' {
            let (gw, rows) = glyph_8x12(ch);
            let draw_x = if spec.mono {
                let offset = ((6.0 - gw as f32) * 0.5).max(0.0) * spec.scale;
                cursor_x + offset
            } else {
                cursor_x
            };
            draw_glyph_aa(
                img, draw_x, spec.y, spec.scale, spec.bold, &rows, spec.color,
            );
        }
        cursor_x += glyph_advance_px(ch, spec.scale, spec.bold, spec.mono, spec.tracking_px);
    }
}

fn draw_glyph_aa(
    img: &mut RgbImage,
    x: f32,
    y: f32,
    scale: f32,
    bold: bool,
    rows: &[u8; 12],
    color: Rgb<u8>,
) {
    if scale <= 0.1 {
        return;
    }
    let img_w = img.width() as i32;
    let img_h = img.height() as i32;
    let px0 = (x.floor() as i32).max(0);
    let py0 = (y.floor() as i32).max(0);
    let px1 = ((x + 8.0 * scale).ceil() as i32).min(img_w);
    let py1 = ((y + 12.0 * scale).ceil() as i32).min(img_h);
    if px0 >= px1 || py0 >= py1 {
        return;
    }

    let mut effective_rows = *rows;
    if bold {
        for r in &mut effective_rows {
            *r |= *r >> 1;
        }
    }

    let inv_scale = 1.0 / scale;
    let norm = scale * scale;
    let stride = (img_w as usize) * 3;
    let raw: &mut [u8] = img.as_mut();
    let [fg_r, fg_g, fg_b] = color.0;
    let fg_rf = fg_r as f32;
    let fg_gf = fg_g as f32;
    let fg_bf = fg_b as f32;

    for py in py0..py1 {
        let sy0 = (py as f32 - y) * inv_scale;
        let sy1 = sy0 + inv_scale;
        let iy0 = (sy0.floor() as i32).max(0);
        let iy1 = ((sy1.ceil() as i32) - 1).min(11);
        if iy0 > iy1 {
            continue;
        }

        // Precompute non-empty glyph rows and their vertical overlap weights once per scanline.
        let mut active_rows = [(0u8, 0.0f32); 12];
        let mut active_len = 0usize;
        for iy in iy0..=iy1 {
            let row_bits = effective_rows[iy as usize];
            if row_bits == 0 {
                continue;
            }
            let oy = (sy1.min((iy + 1) as f32) - sy0.max(iy as f32)).max(0.0);
            if oy > 0.0 {
                active_rows[active_len] = (row_bits, oy);
                active_len += 1;
            }
        }
        if active_len == 0 {
            continue;
        }

        let dst_row = &mut raw[(py as usize) * stride..((py as usize) + 1) * stride];
        for px in px0..px1 {
            let sx0 = (px as f32 - x) * inv_scale;
            let sx1 = sx0 + inv_scale;
            let ix0 = (sx0.floor() as i32).max(0);
            let ix1 = ((sx1.ceil() as i32) - 1).min(7);
            if ix0 > ix1 {
                continue;
            }

            let mut area = 0.0f32;
            for &(row_bits, oy) in &active_rows[..active_len] {
                for ix in ix0..=ix1 {
                    if (row_bits >> (7 - ix)) & 1 != 0 {
                        let ox = (sx1.min((ix + 1) as f32) - sx0.max(ix as f32)).max(0.0);
                        area += ox * oy;
                    }
                }
            }

            let alpha = (area * norm).clamp(0.0, 1.0);
            if alpha <= 0.004 {
                continue;
            }
            let off = (px as usize) * 3;
            if alpha >= 0.996 {
                dst_row[off] = fg_r;
                dst_row[off + 1] = fg_g;
                dst_row[off + 2] = fg_b;
            } else {
                let inv = 1.0 - alpha;
                dst_row[off] = (fg_rf * alpha + dst_row[off] as f32 * inv).round() as u8;
                dst_row[off + 1] = (fg_gf * alpha + dst_row[off + 1] as f32 * inv).round() as u8;
                dst_row[off + 2] = (fg_bf * alpha + dst_row[off + 2] as f32 * inv).round() as u8;
            }
        }
    }
}

/// Complete 8×12 printable ASCII + typographic punctuation glyph table.
/// Returns `(ink_width_cols, rows)` where bit 7 (`0x80`) is column 0, baseline is row 8,
/// cap height is rows `1..=8`, x-height is rows `3..=8`, and descenders sit on rows `9..=10`.
fn glyph_8x12(ch: char) -> (u8, [u8; 12]) {
    match ch {
        ' ' => (3, [0; 12]),
        '!' => (
            2,
            [
                0x00, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00, 0x80, 0x00, 0x00, 0x00,
            ],
        ),
        '"' => (
            4,
            [
                0x00, 0xA0, 0xA0, 0xA0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            ],
        ),
        '#' => (
            5,
            [
                0x00, 0x00, 0x50, 0xF8, 0x50, 0x50, 0xF8, 0x50, 0x00, 0x00, 0x00, 0x00,
            ],
        ),
        '$' => (
            5,
            [
                0x00, 0x20, 0x78, 0xA0, 0x70, 0x28, 0xF0, 0x20, 0x00, 0x00, 0x00, 0x00,
            ],
        ),
        '%' => (
            6,
            [
                0x00, 0xC4, 0xC8, 0x10, 0x20, 0x40, 0x8C, 0x0C, 0x00, 0x00, 0x00, 0x00,
            ],
        ),
        '&' => (
            6,
            [
                0x00, 0x60, 0x90, 0x90, 0x60, 0x94, 0x88, 0x90, 0x6C, 0x00, 0x00, 0x00,
            ],
        ),
        '\'' => (
            2,
            [
                0x00, 0x80, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            ],
        ),
        '(' => (
            3,
            [
                0x00, 0x20, 0x40, 0x80, 0x80, 0x80, 0x80, 0x40, 0x20, 0x00, 0x00, 0x00,
            ],
        ),
        ')' => (
            3,
            [
                0x00, 0x80, 0x40, 0x20, 0x20, 0x20, 0x20, 0x40, 0x80, 0x00, 0x00, 0x00,
            ],
        ),
        '*' => (
            5,
            [
                0x00, 0x00, 0x20, 0xA8, 0x70, 0xA8, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00,
            ],
        ),
        '+' => (
            5,
            [
                0x00, 0x00, 0x00, 0x20, 0x20, 0xF8, 0x20, 0x20, 0x00, 0x00, 0x00, 0x00,
            ],
        ),
        ',' => (
            2,
            [
                0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x40, 0x40, 0x80, 0x00, 0x00,
            ],
        ),
        '-' => (
            4,
            [
                0x00, 0x00, 0x00, 0x00, 0x00, 0xF0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            ],
        ),
        '.' => (
            2,
            [
                0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0xC0, 0x00, 0x00, 0x00,
            ],
        ),
        '/' => (
            4,
            [
                0x00, 0x10, 0x10, 0x20, 0x20, 0x40, 0x40, 0x80, 0x80, 0x00, 0x00, 0x00,
            ],
        ),
        '0' => (
            5,
            [
                0x00, 0x70, 0x88, 0x98, 0xA8, 0xA8, 0xC8, 0x88, 0x70, 0x00, 0x00, 0x00,
            ],
        ),
        '1' => (
            4,
            [
                0x00, 0x20, 0x60, 0xA0, 0x20, 0x20, 0x20, 0x20, 0xF0, 0x00, 0x00, 0x00,
            ],
        ),
        '2' => (
            5,
            [
                0x00, 0x70, 0x88, 0x08, 0x10, 0x20, 0x40, 0x80, 0xF8, 0x00, 0x00, 0x00,
            ],
        ),
        '3' => (
            5,
            [
                0x00, 0x70, 0x88, 0x08, 0x30, 0x08, 0x08, 0x88, 0x70, 0x00, 0x00, 0x00,
            ],
        ),
        '4' => (
            5,
            [
                0x00, 0x10, 0x30, 0x50, 0x90, 0x90, 0xF8, 0x10, 0x10, 0x00, 0x00, 0x00,
            ],
        ),
        '5' => (
            5,
            [
                0x00, 0xF8, 0x80, 0x80, 0xF0, 0x08, 0x08, 0x88, 0x70, 0x00, 0x00, 0x00,
            ],
        ),
        '6' => (
            5,
            [
                0x00, 0x30, 0x40, 0x80, 0xF0, 0x88, 0x88, 0x88, 0x70, 0x00, 0x00, 0x00,
            ],
        ),
        '7' => (
            5,
            [
                0x00, 0xF8, 0x08, 0x10, 0x20, 0x20, 0x40, 0x40, 0x40, 0x00, 0x00, 0x00,
            ],
        ),
        '8' => (
            5,
            [
                0x00, 0x70, 0x88, 0x88, 0x70, 0x88, 0x88, 0x88, 0x70, 0x00, 0x00, 0x00,
            ],
        ),
        '9' => (
            5,
            [
                0x00, 0x70, 0x88, 0x88, 0x88, 0x78, 0x08, 0x10, 0x60, 0x00, 0x00, 0x00,
            ],
        ),
        ':' => (
            2,
            [
                0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00,
            ],
        ),
        ';' => (
            2,
            [
                0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0xC0, 0x40, 0x80, 0x00, 0x00,
            ],
        ),
        '<' => (
            4,
            [
                0x00, 0x00, 0x10, 0x20, 0x40, 0x80, 0x40, 0x20, 0x10, 0x00, 0x00, 0x00,
            ],
        ),
        '=' => (
            5,
            [
                0x00, 0x00, 0x00, 0x00, 0xF8, 0x00, 0xF8, 0x00, 0x00, 0x00, 0x00, 0x00,
            ],
        ),
        '>' => (
            4,
            [
                0x00, 0x00, 0x80, 0x40, 0x20, 0x10, 0x20, 0x40, 0x80, 0x00, 0x00, 0x00,
            ],
        ),
        '?' => (
            5,
            [
                0x00, 0x70, 0x88, 0x08, 0x30, 0x20, 0x20, 0x00, 0x20, 0x00, 0x00, 0x00,
            ],
        ),
        '@' => (
            6,
            [
                0x00, 0x78, 0x84, 0xB4, 0xCC, 0xCC, 0xB4, 0x80, 0x78, 0x00, 0x00, 0x00,
            ],
        ),
        'A' => (
            6,
            [
                0x00, 0x30, 0x48, 0x48, 0x84, 0xFC, 0x84, 0x84, 0x84, 0x00, 0x00, 0x00,
            ],
        ),
        'B' => (
            6,
            [
                0x00, 0xF8, 0x84, 0x84, 0xF8, 0x84, 0x84, 0x84, 0xF8, 0x00, 0x00, 0x00,
            ],
        ),
        'C' => (
            6,
            [
                0x00, 0x78, 0x84, 0x80, 0x80, 0x80, 0x80, 0x84, 0x78, 0x00, 0x00, 0x00,
            ],
        ),
        'D' => (
            6,
            [
                0x00, 0xF0, 0x88, 0x84, 0x84, 0x84, 0x84, 0x88, 0xF0, 0x00, 0x00, 0x00,
            ],
        ),
        'E' => (
            5,
            [
                0x00, 0xF8, 0x80, 0x80, 0xF0, 0x80, 0x80, 0x80, 0xF8, 0x00, 0x00, 0x00,
            ],
        ),
        'F' => (
            5,
            [
                0x00, 0xF8, 0x80, 0x80, 0xF0, 0x80, 0x80, 0x80, 0x80, 0x00, 0x00, 0x00,
            ],
        ),
        'G' => (
            6,
            [
                0x00, 0x78, 0x84, 0x80, 0x80, 0x9C, 0x84, 0x84, 0x78, 0x00, 0x00, 0x00,
            ],
        ),
        'H' => (
            6,
            [
                0x00, 0x84, 0x84, 0x84, 0xFC, 0x84, 0x84, 0x84, 0x84, 0x00, 0x00, 0x00,
            ],
        ),
        'I' => (
            3,
            [
                0x00, 0xE0, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0xE0, 0x00, 0x00, 0x00,
            ],
        ),
        'J' => (
            5,
            [
                0x00, 0x38, 0x10, 0x10, 0x10, 0x10, 0x10, 0x90, 0x60, 0x00, 0x00, 0x00,
            ],
        ),
        'K' => (
            6,
            [
                0x00, 0x84, 0x88, 0x90, 0xE0, 0x90, 0x88, 0x88, 0x84, 0x00, 0x00, 0x00,
            ],
        ),
        'L' => (
            5,
            [
                0x00, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0xF8, 0x00, 0x00, 0x00,
            ],
        ),
        'M' => (
            7,
            [
                0x00, 0x82, 0xC6, 0xAA, 0x92, 0x82, 0x82, 0x82, 0x82, 0x00, 0x00, 0x00,
            ],
        ),
        'N' => (
            6,
            [
                0x00, 0x84, 0xC4, 0xA4, 0xA4, 0x94, 0x94, 0x8C, 0x84, 0x00, 0x00, 0x00,
            ],
        ),
        'O' => (
            6,
            [
                0x00, 0x78, 0x84, 0x84, 0x84, 0x84, 0x84, 0x84, 0x78, 0x00, 0x00, 0x00,
            ],
        ),
        'P' => (
            6,
            [
                0x00, 0xF8, 0x84, 0x84, 0x84, 0xF8, 0x80, 0x80, 0x80, 0x00, 0x00, 0x00,
            ],
        ),
        'Q' => (
            6,
            [
                0x00, 0x78, 0x84, 0x84, 0x84, 0x84, 0x94, 0x88, 0x74, 0x04, 0x00, 0x00,
            ],
        ),
        'R' => (
            6,
            [
                0x00, 0xF8, 0x84, 0x84, 0xF8, 0x90, 0x88, 0x88, 0x84, 0x00, 0x00, 0x00,
            ],
        ),
        'S' => (
            6,
            [
                0x00, 0x78, 0x84, 0x80, 0x78, 0x04, 0x04, 0x84, 0x78, 0x00, 0x00, 0x00,
            ],
        ),
        'T' => (
            5,
            [
                0x00, 0xF8, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x00, 0x00, 0x00,
            ],
        ),
        'U' => (
            6,
            [
                0x00, 0x84, 0x84, 0x84, 0x84, 0x84, 0x84, 0x84, 0x78, 0x00, 0x00, 0x00,
            ],
        ),
        'V' => (
            7,
            [
                0x00, 0x82, 0x82, 0x44, 0x44, 0x28, 0x28, 0x28, 0x10, 0x00, 0x00, 0x00,
            ],
        ),
        'W' => (
            7,
            [
                0x00, 0x82, 0x82, 0x82, 0x92, 0x92, 0x92, 0xAA, 0x44, 0x00, 0x00, 0x00,
            ],
        ),
        'X' => (
            6,
            [
                0x00, 0x84, 0x84, 0x48, 0x30, 0x30, 0x48, 0x84, 0x84, 0x00, 0x00, 0x00,
            ],
        ),
        'Y' => (
            5,
            [
                0x00, 0x88, 0x88, 0x50, 0x20, 0x20, 0x20, 0x20, 0x20, 0x00, 0x00, 0x00,
            ],
        ),
        'Z' => (
            6,
            [
                0x00, 0xFC, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0xFC, 0x00, 0x00, 0x00,
            ],
        ),
        '[' => (
            3,
            [
                0x00, 0xE0, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0xE0, 0x00, 0x00, 0x00,
            ],
        ),
        '\\' => (
            4,
            [
                0x00, 0x80, 0x80, 0x40, 0x40, 0x20, 0x20, 0x10, 0x10, 0x00, 0x00, 0x00,
            ],
        ),
        ']' => (
            3,
            [
                0x00, 0xE0, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0xE0, 0x00, 0x00, 0x00,
            ],
        ),
        '^' => (
            5,
            [
                0x00, 0x20, 0x50, 0x88, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            ],
        ),
        '_' => (
            5,
            [
                0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xF8, 0x00, 0x00,
            ],
        ),
        '`' => (
            2,
            [
                0x00, 0x80, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            ],
        ),
        'a' => (
            5,
            [
                0x00, 0x00, 0x00, 0x70, 0x08, 0x78, 0x88, 0x88, 0x78, 0x00, 0x00, 0x00,
            ],
        ),
        'b' => (
            5,
            [
                0x00, 0x80, 0x80, 0xF0, 0x88, 0x88, 0x88, 0x88, 0xF0, 0x00, 0x00, 0x00,
            ],
        ),
        'c' => (
            5,
            [
                0x00, 0x00, 0x00, 0x70, 0x88, 0x80, 0x80, 0x88, 0x70, 0x00, 0x00, 0x00,
            ],
        ),
        'd' => (
            5,
            [
                0x00, 0x08, 0x08, 0x78, 0x88, 0x88, 0x88, 0x88, 0x78, 0x00, 0x00, 0x00,
            ],
        ),
        'e' => (
            5,
            [
                0x00, 0x00, 0x00, 0x70, 0x88, 0xF8, 0x80, 0x88, 0x70, 0x00, 0x00, 0x00,
            ],
        ),
        'f' => (
            4,
            [
                0x00, 0x30, 0x40, 0xF0, 0x40, 0x40, 0x40, 0x40, 0x40, 0x00, 0x00, 0x00,
            ],
        ),
        'g' => (
            5,
            [
                0x00, 0x00, 0x00, 0x78, 0x88, 0x88, 0x88, 0x88, 0x78, 0x08, 0x70, 0x00,
            ],
        ),
        'h' => (
            5,
            [
                0x00, 0x80, 0x80, 0xF0, 0x88, 0x88, 0x88, 0x88, 0x88, 0x00, 0x00, 0x00,
            ],
        ),
        'i' => (
            3,
            [
                0x00, 0x40, 0x00, 0xC0, 0x40, 0x40, 0x40, 0x40, 0xE0, 0x00, 0x00, 0x00,
            ],
        ),
        'j' => (
            3,
            [
                0x00, 0x20, 0x00, 0x60, 0x20, 0x20, 0x20, 0x20, 0x20, 0xA0, 0x40, 0x00,
            ],
        ),
        'k' => (
            5,
            [
                0x00, 0x80, 0x80, 0x88, 0x90, 0xE0, 0x90, 0x88, 0x88, 0x00, 0x00, 0x00,
            ],
        ),
        'l' => (
            3,
            [
                0x00, 0xC0, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0xE0, 0x00, 0x00, 0x00,
            ],
        ),
        'm' => (
            7,
            [
                0x00, 0x00, 0x00, 0xEC, 0x92, 0x92, 0x92, 0x92, 0x92, 0x00, 0x00, 0x00,
            ],
        ),
        'n' => (
            5,
            [
                0x00, 0x00, 0x00, 0xF0, 0x88, 0x88, 0x88, 0x88, 0x88, 0x00, 0x00, 0x00,
            ],
        ),
        'o' => (
            5,
            [
                0x00, 0x00, 0x00, 0x70, 0x88, 0x88, 0x88, 0x88, 0x70, 0x00, 0x00, 0x00,
            ],
        ),
        'p' => (
            5,
            [
                0x00, 0x00, 0x00, 0xF0, 0x88, 0x88, 0x88, 0x88, 0xF0, 0x80, 0x80, 0x00,
            ],
        ),
        'q' => (
            5,
            [
                0x00, 0x00, 0x00, 0x78, 0x88, 0x88, 0x88, 0x88, 0x78, 0x08, 0x08, 0x00,
            ],
        ),
        'r' => (
            4,
            [
                0x00, 0x00, 0x00, 0xB0, 0xC0, 0x80, 0x80, 0x80, 0x80, 0x00, 0x00, 0x00,
            ],
        ),
        's' => (
            5,
            [
                0x00, 0x00, 0x00, 0x78, 0x80, 0x70, 0x08, 0x88, 0x70, 0x00, 0x00, 0x00,
            ],
        ),
        't' => (
            4,
            [
                0x00, 0x00, 0x40, 0xF0, 0x40, 0x40, 0x40, 0x40, 0x30, 0x00, 0x00, 0x00,
            ],
        ),
        'u' => (
            5,
            [
                0x00, 0x00, 0x00, 0x88, 0x88, 0x88, 0x88, 0x88, 0x78, 0x00, 0x00, 0x00,
            ],
        ),
        'v' => (
            5,
            [
                0x00, 0x00, 0x00, 0x88, 0x88, 0x88, 0x50, 0x50, 0x20, 0x00, 0x00, 0x00,
            ],
        ),
        'w' => (
            7,
            [
                0x00, 0x00, 0x00, 0x92, 0x92, 0x92, 0xAA, 0xAA, 0x44, 0x00, 0x00, 0x00,
            ],
        ),
        'x' => (
            5,
            [
                0x00, 0x00, 0x00, 0x88, 0x50, 0x20, 0x20, 0x50, 0x88, 0x00, 0x00, 0x00,
            ],
        ),
        'y' => (
            5,
            [
                0x00, 0x00, 0x00, 0x88, 0x88, 0x88, 0x50, 0x50, 0x20, 0x40, 0x80, 0x00,
            ],
        ),
        'z' => (
            5,
            [
                0x00, 0x00, 0x00, 0xF8, 0x10, 0x20, 0x20, 0x40, 0xF8, 0x00, 0x00, 0x00,
            ],
        ),
        '{' => (
            4,
            [
                0x00, 0x30, 0x40, 0x40, 0x80, 0x40, 0x40, 0x40, 0x30, 0x00, 0x00, 0x00,
            ],
        ),
        '|' => (
            2,
            [
                0x00, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00, 0x00, 0x00,
            ],
        ),
        '}' => (
            4,
            [
                0x00, 0xC0, 0x20, 0x20, 0x10, 0x20, 0x20, 0x20, 0xC0, 0x00, 0x00, 0x00,
            ],
        ),
        '~' => (
            5,
            [
                0x00, 0x00, 0x00, 0x00, 0x48, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            ],
        ),
        '·' => (
            2,
            [
                0x00, 0x00, 0x00, 0x00, 0xC0, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            ],
        ),
        '—' => (
            7,
            [
                0x00, 0x00, 0x00, 0x00, 0x00, 0xFE, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            ],
        ),
        _ => (
            4,
            [
                0x00, 0x00, 0x00, 0xF0, 0x90, 0x90, 0x90, 0x90, 0xF0, 0x00, 0x00, 0x00,
            ],
        ),
    }
}

// ============================================================================
// EPUB Table of Contents & Real Book Excerpt Inspector
// ============================================================================

const MAX_TOC_ENTRIES: usize = 250;
const MAX_CONTAINER_XML_BYTES: u64 = 64 * 1024;
const MAX_OPF_OR_NAV_BYTES: u64 = 2 * 1024 * 1024;
const MAX_EXCERPT_DOC_BYTES: u64 = 512 * 1024;
const MAX_INSPECTED_SPINE_DOCS: usize = 5;
const MIN_EXCERPT_PROSE_CHARS: usize = 80;
const MAX_EXCERPT_PARAGRAPHS: usize = 4;
const MAX_PARAGRAPH_CHARS: usize = 420;
const MAX_CODE_SAMPLE_LINES: usize = 6;
const MAX_CODE_SAMPLE_CHARS: usize = 360;

struct EpubManifestItem {
    resolved_path: String,
    media_type: String,
    properties: String,
}

/// Inspect an EPUB archive to extract its Table of Contents (EPUB 3 `nav`, falling back to
/// EPUB 2 `toc.ncx`, falling back to spine items, capped at 250 entries) and a real opening
/// chapter excerpt for live typography preview rendering.
pub fn inspect_epub_toc_and_excerpt(
    path: &Path,
) -> Result<(Vec<TocEntry>, Option<LiveBookExcerpt>)> {
    let file =
        File::open(path).with_context(|| format!("Couldn't open EPUB {}", path.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("Couldn't open EPUB ZIP archive.")?;

    let container_bytes = read_zip_entry_bounded(
        &mut archive,
        "META-INF/container.xml",
        MAX_CONTAINER_XML_BYTES,
    )
    .context("Invalid EPUB: missing META-INF/container.xml.")?;
    let container_xml = String::from_utf8_lossy(&container_bytes);
    let container_doc =
        roxmltree::Document::parse(&container_xml).context("Invalid EPUB container.xml.")?;
    let opf_path = container_doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "rootfile")
        .and_then(|n| n.attribute("full-path"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("Invalid EPUB: missing OPF rootfile path.")?
        .to_owned();

    let opf_bytes = read_zip_entry_bounded(&mut archive, &opf_path, MAX_OPF_OR_NAV_BYTES)
        .with_context(|| format!("Invalid EPUB: missing OPF file {opf_path}."))?;
    let opf_xml = String::from_utf8_lossy(&opf_bytes);
    let opf_doc = roxmltree::Document::parse(&opf_xml).context("Invalid EPUB OPF document.")?;

    let book_title = opf_doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "metadata")
        .and_then(|meta| {
            meta.children()
                .filter(|n| n.is_element() && n.tag_name().name() == "title")
                .find_map(|t| {
                    let clean = collapse_whitespace(t.text().unwrap_or(""));
                    (!clean.is_empty()).then_some(clean)
                })
        })
        .unwrap_or_else(|| {
            path.file_stem()
                .and_then(|s| s.to_str())
                .map(format_spine_stem_title)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Untitled Book".to_owned())
        });

    let mut manifest: HashMap<String, EpubManifestItem> = HashMap::new();
    let mut nav_path: Option<String> = None;
    let mut fallback_ncx_path: Option<String> = None;
    if let Some(manifest_node) = opf_doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "manifest")
    {
        for item in manifest_node
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "item")
        {
            let Some(id) = item
                .attribute("id")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(href) = item
                .attribute("href")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let resolved_path = resolve_zip_relative(&opf_path, href);
            let media_type = item.attribute("media-type").unwrap_or("").trim().to_owned();
            let properties = item.attribute("properties").unwrap_or("").trim().to_owned();

            if nav_path.is_none()
                && properties
                    .split_whitespace()
                    .any(|p| p.eq_ignore_ascii_case("nav"))
            {
                nav_path = Some(resolved_path.clone());
            }
            if fallback_ncx_path.is_none()
                && (media_type.eq_ignore_ascii_case("application/x-dtbncx+xml")
                    || resolved_path.to_ascii_lowercase().ends_with(".ncx"))
            {
                fallback_ncx_path = Some(resolved_path.clone());
            }

            manifest.insert(
                id.to_owned(),
                EpubManifestItem {
                    resolved_path,
                    media_type,
                    properties,
                },
            );
        }
    }

    let spine_node = opf_doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "spine");
    let ncx_path = spine_node
        .and_then(|s| s.attribute("toc"))
        .and_then(|toc_id| manifest.get(toc_id.trim()))
        .map(|item| item.resolved_path.clone())
        .or(fallback_ncx_path);

    let mut spine_paths: Vec<String> = Vec::new();
    if let Some(spine) = spine_node {
        for itemref in spine
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "itemref")
        {
            if let Some(idref) = itemref.attribute("idref").map(str::trim)
                && let Some(item) = manifest.get(idref)
                && is_html_manifest_item(item)
            {
                spine_paths.push(item.resolved_path.clone());
            }
        }
    }

    // 1. Extract Table of Contents: EPUB 3 nav -> EPUB 2 toc.ncx -> spine fallback
    let mut toc: Vec<TocEntry> = Vec::new();
    if let Some(ref np) = nav_path
        && let Some(bytes) = read_zip_entry_bounded(&mut archive, np, MAX_OPF_OR_NAV_BYTES)
    {
        toc = parse_epub3_nav_toc(&bytes, np);
    }
    if toc.is_empty()
        && let Some(ref ncx) = ncx_path
        && let Some(bytes) = read_zip_entry_bounded(&mut archive, ncx, MAX_OPF_OR_NAV_BYTES)
    {
        toc = parse_epub2_ncx_toc(&bytes, ncx);
    }
    if toc.is_empty() {
        for (idx, sp) in spine_paths.iter().take(MAX_TOC_ENTRIES).enumerate() {
            let title = format_spine_path_title(sp, idx + 1);
            toc.push(TocEntry {
                title,
                href: sp.clone(),
                depth: 0,
            });
        }
    }
    if toc.len() > MAX_TOC_ENTRIES {
        toc.truncate(MAX_TOC_ENTRIES);
    }

    // 2. Extract Real Book Excerpt from first substantive content spine item (up to first 5)
    let mut toc_title_by_doc: HashMap<String, String> = HashMap::new();
    for entry in &toc {
        let base_doc = entry.href.split('#').next().unwrap_or(&entry.href);
        if !base_doc.is_empty() {
            toc_title_by_doc
                .entry(base_doc.to_owned())
                .or_insert_with(|| entry.title.clone());
        }
    }

    let mut excerpt: Option<LiveBookExcerpt> = None;
    for sp in spine_paths
        .iter()
        .filter(|p| Some(p.as_str()) != nav_path.as_deref())
        .take(MAX_INSPECTED_SPINE_DOCS)
    {
        let Some(bytes) = read_zip_entry_bounded(&mut archive, sp, MAX_EXCERPT_DOC_BYTES) else {
            continue;
        };
        if let Some(mut extracted) = extract_excerpt_from_xhtml(&bytes, &book_title) {
            if extracted.chapter_title.is_empty() {
                extracted.chapter_title = toc_title_by_doc
                    .get(sp)
                    .cloned()
                    .unwrap_or_else(|| "Chapter 1".to_owned());
            }
            excerpt = Some(extracted);
            break;
        }
    }

    if toc.is_empty() && spine_paths.is_empty() {
        bail!("EPUB archive contains no spine documents.");
    }

    Ok((toc, excerpt))
}

fn is_html_manifest_item(item: &EpubManifestItem) -> bool {
    let mt = item.media_type.to_ascii_lowercase();
    if mt.contains("xhtml") || mt.contains("html") {
        return true;
    }
    if !item.properties.is_empty() && mt.is_empty() {
        return true;
    }
    let lower = item.resolved_path.to_ascii_lowercase();
    lower.ends_with(".xhtml")
        || lower.ends_with(".html")
        || lower.ends_with(".htm")
        || lower.ends_with(".xml")
}

fn read_zip_entry_bounded(
    archive: &mut zip::ZipArchive<File>,
    path: &str,
    max_bytes: u64,
) -> Option<Vec<u8>> {
    let trimmed = path.trim_start_matches('/');
    let mut candidates: Vec<String> = Vec::with_capacity(3);
    candidates.push(path.to_owned());
    if trimmed != path {
        candidates.push(trimmed.to_owned());
    }
    if trimmed.contains('%') {
        let decoded = percent_decode(trimmed);
        if decoded != trimmed {
            candidates.push(decoded);
        }
    }
    for candidate in &candidates {
        if let Ok(entry) = archive.by_name(candidate) {
            let cap = entry.size().min(max_bytes) as usize;
            let mut buf = Vec::with_capacity(cap);
            if entry.take(max_bytes).read_to_end(&mut buf).is_ok() {
                return Some(buf);
            }
        }
    }
    None
}

fn resolve_nav_href(base_doc: &str, href: &str) -> String {
    let trimmed = href.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(frag) = trimmed.strip_prefix('#') {
        return format!("{base_doc}#{frag}");
    }
    let (doc_part, frag_opt) = match trimmed.split_once('#') {
        Some((p, f)) if !f.is_empty() => (p, Some(f)),
        Some((p, _)) => (p, None),
        None => (trimmed, None),
    };
    let resolved = resolve_zip_relative(base_doc, doc_part);
    match frag_opt {
        Some(frag) => format!("{resolved}#{frag}"),
        None => resolved,
    }
}

fn collapse_whitespace(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn format_spine_stem_title(stem: &str) -> String {
    let cleaned = stem.replace(['_', '-'], " ");
    let collapsed = collapse_whitespace(&cleaned);
    if collapsed.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(collapsed.len());
    for (idx, word) in collapsed.split_whitespace().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            for up in first.to_uppercase() {
                out.push(up);
            }
            out.push_str(chars.as_str());
        }
    }
    out
}

fn format_spine_path_title(path: &str, index: usize) -> String {
    let file_name = path.rsplit('/').next().unwrap_or(path);
    let stem = file_name.rsplit_once('.').map_or(file_name, |(s, _)| s);
    let formatted = format_spine_stem_title(stem);
    if formatted.is_empty() {
        format!("Section {index}")
    } else {
        formatted
    }
}

fn dom_tag_name(node: &Handle) -> Option<String> {
    if let NodeData::Element { name, .. } = &node.data {
        Some(name.local.as_ref().to_ascii_lowercase())
    } else {
        None
    }
}

fn dom_attr_value(node: &Handle, attr_name: &str) -> Option<String> {
    if let NodeData::Element { attrs, .. } = &node.data {
        for attr in attrs.borrow().iter() {
            if attr.name.local.as_ref().eq_ignore_ascii_case(attr_name) {
                return Some(attr.value.to_string());
            }
        }
    }
    None
}

const MAX_DOM_WALK_DEPTH: usize = 128;

fn collect_dom_plain_text(node: &Handle, out: &mut String, preserve_newlines: bool) {
    collect_dom_plain_text_inner(node, out, preserve_newlines, 0);
}

fn collect_dom_plain_text_inner(
    node: &Handle,
    out: &mut String,
    preserve_newlines: bool,
    depth: usize,
) {
    if depth >= MAX_DOM_WALK_DEPTH {
        return;
    }
    match &node.data {
        NodeData::Text { contents } => out.push_str(&contents.borrow()),
        NodeData::Element { .. } => {
            let Some(tag) = dom_tag_name(node) else {
                return;
            };
            if matches!(tag.as_str(), "script" | "style" | "noscript" | "rt" | "rp") {
                return;
            }
            if tag == "br" {
                out.push(if preserve_newlines { '\n' } else { ' ' });
                return;
            }
            for child in node.children.borrow().iter() {
                collect_dom_plain_text_inner(child, out, preserve_newlines, depth + 1);
            }
        }
        NodeData::Document => {
            for child in node.children.borrow().iter() {
                collect_dom_plain_text_inner(child, out, preserve_newlines, depth + 1);
            }
        }
        _ => {}
    }
}

fn parse_epub3_nav_toc(bytes: &[u8], nav_path: &str) -> Vec<TocEntry> {
    let html = String::from_utf8_lossy(bytes);
    let Ok(dom) = parse_document(RcDom::default(), ParseOpts::default())
        .from_utf8()
        .read_from(&mut Cursor::new(html.as_bytes()))
    else {
        return Vec::new();
    };
    let Some(toc_nav) = find_toc_nav_node(&dom.document) else {
        return Vec::new();
    };
    let Some(list_node) = find_first_list_node(&toc_nav) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    parse_nav_list_recursive(&list_node, nav_path, 0, &mut entries);
    entries
}

fn find_toc_nav_node(root: &Handle) -> Option<Handle> {
    fn search_explicit(node: &Handle, depth: usize) -> Option<Handle> {
        if depth >= MAX_DOM_WALK_DEPTH {
            return None;
        }
        if dom_tag_name(node).as_deref() == Some("nav") {
            let epub_type = dom_attr_value(node, "epub:type")
                .or_else(|| dom_attr_value(node, "type"))
                .unwrap_or_default()
                .to_ascii_lowercase();
            let role = dom_attr_value(node, "role")
                .unwrap_or_default()
                .to_ascii_lowercase();
            if epub_type.split_whitespace().any(|t| t == "toc")
                || role.split_whitespace().any(|r| r == "doc-toc")
            {
                return Some(node.clone());
            }
        }
        for child in node.children.borrow().iter() {
            if let Some(found) = search_explicit(child, depth + 1) {
                return Some(found);
            }
        }
        None
    }

    fn search_fallback(node: &Handle, depth: usize) -> Option<Handle> {
        if depth >= MAX_DOM_WALK_DEPTH {
            return None;
        }
        if dom_tag_name(node).as_deref() == Some("nav") {
            let epub_type = dom_attr_value(node, "epub:type")
                .or_else(|| dom_attr_value(node, "type"))
                .unwrap_or_default()
                .to_ascii_lowercase();
            let excluded = epub_type
                .split_whitespace()
                .any(|t| matches!(t, "landmarks" | "page-list" | "loi" | "lot" | "loa" | "lov"));
            if !excluded && find_first_list_node(node).is_some() {
                return Some(node.clone());
            }
        }
        for child in node.children.borrow().iter() {
            if let Some(found) = search_fallback(child, depth + 1) {
                return Some(found);
            }
        }
        None
    }

    search_explicit(root, 0).or_else(|| search_fallback(root, 0))
}

fn find_first_list_node(node: &Handle) -> Option<Handle> {
    fn inner(node: &Handle, depth: usize) -> Option<Handle> {
        if depth >= MAX_DOM_WALK_DEPTH {
            return None;
        }
        for child in node.children.borrow().iter() {
            if matches!(dom_tag_name(child).as_deref(), Some("ol" | "ul")) {
                return Some(child.clone());
            }
            if let Some(found) = inner(child, depth + 1) {
                return Some(found);
            }
        }
        None
    }
    inner(node, 0)
}

fn collect_li_link_or_span(
    node: &Handle,
    nav_path: &str,
    out_title: &mut String,
    out_href: &mut String,
) {
    fn inner(
        node: &Handle,
        nav_path: &str,
        out_title: &mut String,
        out_href: &mut String,
        depth: usize,
    ) {
        if depth >= MAX_DOM_WALK_DEPTH {
            return;
        }
        for child in node.children.borrow().iter() {
            let Some(tag) = dom_tag_name(child) else {
                continue;
            };
            match tag.as_str() {
                "ol" | "ul" => continue,
                "a" if out_href.is_empty() => {
                    out_title.clear();
                    collect_dom_plain_text(child, out_title, false);
                    if let Some(href) = dom_attr_value(child, "href") {
                        let trimmed = href.trim();
                        if !trimmed.is_empty() {
                            *out_href = resolve_nav_href(nav_path, trimmed);
                        }
                    }
                }
                "span" if out_title.is_empty() => {
                    collect_dom_plain_text(child, out_title, false);
                }
                "div" | "p" | "em" | "strong" | "i" | "b" if out_href.is_empty() => {
                    inner(child, nav_path, out_title, out_href, depth + 1);
                }
                _ => {}
            }
        }
    }
    inner(node, nav_path, out_title, out_href, 0);
}

fn parse_nav_list_recursive(
    list_node: &Handle,
    nav_path: &str,
    depth: usize,
    out: &mut Vec<TocEntry>,
) {
    if depth > 16 || out.len() >= MAX_TOC_ENTRIES {
        return;
    }
    for child in list_node.children.borrow().iter() {
        if out.len() >= MAX_TOC_ENTRIES {
            return;
        }
        if dom_tag_name(child).as_deref() != Some("li") {
            continue;
        }
        let mut raw_title = String::new();
        let mut href = String::new();
        collect_li_link_or_span(child, nav_path, &mut raw_title, &mut href);
        let nested_lists: Vec<Handle> = child
            .children
            .borrow()
            .iter()
            .filter(|c| matches!(dom_tag_name(c).as_deref(), Some("ol" | "ul")))
            .cloned()
            .collect();

        let title = collapse_whitespace(&raw_title);
        let child_depth = if !title.is_empty() && (!href.is_empty() || !nested_lists.is_empty()) {
            out.push(TocEntry { title, href, depth });
            depth + 1
        } else {
            depth
        };

        for nested in &nested_lists {
            parse_nav_list_recursive(nested, nav_path, child_depth, out);
        }
    }
}

fn parse_epub2_ncx_toc(bytes: &[u8], ncx_path: &str) -> Vec<TocEntry> {
    let xml = String::from_utf8_lossy(bytes);
    let Ok(doc) = roxmltree::Document::parse(&xml) else {
        return Vec::new();
    };
    let Some(nav_map) = doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "navMap")
    else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    parse_ncx_nav_points(nav_map, ncx_path, 0, &mut entries);
    entries
}

fn parse_ncx_nav_points(
    parent: roxmltree::Node<'_, '_>,
    ncx_path: &str,
    depth: usize,
    out: &mut Vec<TocEntry>,
) {
    if depth > 16 || out.len() >= MAX_TOC_ENTRIES {
        return;
    }
    for node in parent
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "navPoint")
    {
        if out.len() >= MAX_TOC_ENTRIES {
            return;
        }
        let title = node
            .children()
            .find(|n| n.is_element() && n.tag_name().name() == "navLabel")
            .and_then(|nl| {
                nl.descendants()
                    .find(|n| n.is_element() && n.tag_name().name() == "text")
            })
            .and_then(|t| t.text())
            .map(collapse_whitespace)
            .unwrap_or_default();
        let href = node
            .children()
            .find(|n| n.is_element() && n.tag_name().name() == "content")
            .and_then(|c| c.attribute("src"))
            .map(|s| resolve_nav_href(ncx_path, s.trim()))
            .unwrap_or_default();
        let child_depth = if !title.is_empty() {
            out.push(TocEntry { title, href, depth });
            depth + 1
        } else {
            depth
        };
        parse_ncx_nav_points(node, ncx_path, child_depth, out);
    }
}

#[derive(Default)]
struct ExcerptCollector {
    heading: Option<String>,
    fallback_h3: Option<String>,
    doc_title: Option<String>,
    paragraphs: Vec<String>,
    div_paragraphs: Vec<String>,
    code_sample: Option<String>,
}

fn extract_excerpt_from_xhtml(bytes: &[u8], book_title: &str) -> Option<LiveBookExcerpt> {
    let html = String::from_utf8_lossy(bytes);
    let dom = parse_document(RcDom::default(), ParseOpts::default())
        .from_utf8()
        .read_from(&mut Cursor::new(html.as_bytes()))
        .ok()?;
    let mut collector = ExcerptCollector::default();
    walk_excerpt_dom(&dom.document, &mut collector, false);

    let p_chars: usize = collector.paragraphs.iter().map(|p| p.chars().count()).sum();
    let div_chars: usize = collector
        .div_paragraphs
        .iter()
        .map(|p| p.chars().count())
        .sum();

    let chosen_paragraphs = if p_chars >= MIN_EXCERPT_PROSE_CHARS {
        collector.paragraphs
    } else if div_chars >= MIN_EXCERPT_PROSE_CHARS {
        collector.div_paragraphs
    } else {
        return None;
    };

    let chapter_title = collector
        .heading
        .or(collector.fallback_h3)
        .or_else(|| {
            collector
                .doc_title
                .filter(|t| !t.eq_ignore_ascii_case(book_title))
        })
        .unwrap_or_default();

    Some(LiveBookExcerpt {
        book_title: book_title.to_owned(),
        chapter_title,
        paragraphs: chosen_paragraphs,
        code_sample: collector.code_sample,
    })
}

fn has_block_child(node: &Handle) -> bool {
    node.children.borrow().iter().any(|c| {
        matches!(
            dom_tag_name(c).as_deref(),
            Some(
                "p" | "div"
                    | "section"
                    | "article"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "pre"
                    | "ul"
                    | "ol"
                    | "table"
                    | "blockquote"
            )
        )
    })
}

fn walk_excerpt_dom(node: &Handle, out: &mut ExcerptCollector, in_head: bool) {
    walk_excerpt_dom_inner(node, out, in_head, 0);
}

fn walk_excerpt_dom_inner(node: &Handle, out: &mut ExcerptCollector, in_head: bool, depth: usize) {
    if depth >= MAX_DOM_WALK_DEPTH {
        return;
    }
    match &node.data {
        NodeData::Document => {
            for child in node.children.borrow().iter() {
                walk_excerpt_dom_inner(child, out, false, depth + 1);
            }
        }
        NodeData::Element { .. } => {
            let Some(tag) = dom_tag_name(node) else {
                return;
            };
            if tag == "head" {
                for child in node.children.borrow().iter() {
                    walk_excerpt_dom_inner(child, out, true, depth + 1);
                }
                return;
            }
            if in_head {
                if tag == "title" && out.doc_title.is_none() {
                    let mut buf = String::new();
                    collect_dom_plain_text(node, &mut buf, false);
                    let clean = collapse_whitespace(&buf);
                    if !clean.is_empty() {
                        out.doc_title = Some(truncate_on_word_boundary(&clean, 120));
                    }
                }
                return;
            }
            if matches!(
                tag.as_str(),
                "script" | "style" | "noscript" | "svg" | "nav" | "meta" | "link"
            ) {
                return;
            }

            match tag.as_str() {
                "h1" | "h2" => {
                    if out.heading.is_none() {
                        let mut buf = String::new();
                        collect_dom_plain_text(node, &mut buf, false);
                        let clean = collapse_whitespace(&buf);
                        if !clean.is_empty() {
                            out.heading = Some(truncate_on_word_boundary(&clean, 120));
                        }
                    }
                }
                "h3" => {
                    if out.fallback_h3.is_none() {
                        let mut buf = String::new();
                        collect_dom_plain_text(node, &mut buf, false);
                        let clean = collapse_whitespace(&buf);
                        if !clean.is_empty() {
                            out.fallback_h3 = Some(truncate_on_word_boundary(&clean, 120));
                        }
                    }
                }
                "p" => {
                    if out.paragraphs.len() < MAX_EXCERPT_PARAGRAPHS {
                        let mut buf = String::new();
                        collect_dom_plain_text(node, &mut buf, false);
                        let clean = collapse_whitespace(&buf);
                        if is_substantive_paragraph(&clean) {
                            out.paragraphs
                                .push(truncate_on_word_boundary(&clean, MAX_PARAGRAPH_CHARS));
                        }
                    }
                }
                "pre" => {
                    if out.code_sample.is_none() {
                        let mut buf = String::new();
                        collect_dom_plain_text(node, &mut buf, true);
                        if let Some(code) = clean_code_sample(&buf) {
                            out.code_sample = Some(code);
                        }
                    }
                }
                "div" => {
                    if has_block_child(node) {
                        for child in node.children.borrow().iter() {
                            walk_excerpt_dom_inner(child, out, false, depth + 1);
                        }
                    } else if out.div_paragraphs.len() < MAX_EXCERPT_PARAGRAPHS {
                        let mut buf = String::new();
                        collect_dom_plain_text(node, &mut buf, false);
                        let clean = collapse_whitespace(&buf);
                        if is_substantive_paragraph(&clean) {
                            out.div_paragraphs
                                .push(truncate_on_word_boundary(&clean, MAX_PARAGRAPH_CHARS));
                        }
                    }
                }
                _ => {
                    for child in node.children.borrow().iter() {
                        walk_excerpt_dom_inner(child, out, false, depth + 1);
                    }
                }
            }
        }
        _ => {}
    }
}

fn is_substantive_paragraph(text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    text.chars().any(char::is_alphanumeric)
}

fn truncate_on_word_boundary(text: &str, max_chars: usize) -> String {
    let mut last_space_byte = None;
    let mut cutoff_byte = None;
    for (char_count, (byte_idx, ch)) in text.char_indices().enumerate() {
        if char_count == max_chars {
            cutoff_byte = Some(byte_idx);
            break;
        }
        if ch.is_whitespace() {
            last_space_byte = Some(byte_idx);
        }
    }
    let Some(end_byte) = cutoff_byte else {
        return text.to_owned();
    };
    let split_at = last_space_byte
        .filter(|&sp| sp * 2 >= end_byte)
        .unwrap_or(end_byte);
    format!("{}...", text[..split_at].trim_end())
}

fn clean_code_sample(raw: &str) -> Option<String> {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized
        .lines()
        .skip_while(|l| l.trim().is_empty())
        .collect();
    let trimmed_len = lines
        .iter()
        .rposition(|l| !l.trim().is_empty())
        .map_or(0, |idx| idx + 1);
    if trimmed_len == 0 {
        return None;
    }
    let mut out = String::new();
    let mut total_chars = 0usize;
    for (idx, line) in lines[..trimmed_len]
        .iter()
        .take(MAX_CODE_SAMPLE_LINES)
        .enumerate()
    {
        if idx > 0 {
            if total_chars >= MAX_CODE_SAMPLE_CHARS {
                break;
            }
            out.push('\n');
            total_chars += 1;
        }
        let expanded = line.replace('\t', "  ");
        let clean_line = expanded.trim_end();
        for ch in clean_line.chars() {
            if total_chars >= MAX_CODE_SAMPLE_CHARS {
                break;
            }
            out.push(ch);
            total_chars += 1;
        }
        if total_chars >= MAX_CODE_SAMPLE_CHARS {
            break;
        }
    }
    (!out.trim().is_empty()).then_some(out)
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

        // Nested reassembly, comment/whitespace bypasses, protocol-relative URLs,
        // and preservation of `scroll-behavior: smooth;`
        let tricky = concat!(
            "</st</style>yle><scr<script>ipt>alert(2)</script>",
            "a { background: url( /*x*/ //evil.example/a.png ); ",
            "width: expression /*x*/ (alert(3)); ",
            "behavior /*x*/ : url(bad.htc); ",
            "scroll-behavior: smooth; }"
        );
        let clean_tricky = sanitize_custom_css(tricky);
        assert!(!clean_tricky.to_ascii_lowercase().contains("</style"));
        assert!(!clean_tricky.to_ascii_lowercase().contains("<script"));
        assert!(!clean_tricky.to_ascii_lowercase().contains("evil.example"));
        assert!(!clean_tricky.to_ascii_lowercase().contains("expression"));
        assert!(!clean_tricky.to_ascii_lowercase().contains("bad.htc"));
        assert!(clean_tricky.contains("scroll-behavior: smooth;"));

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

    struct TempFileGuard(std::path::PathBuf);
    impl Drop for TempFileGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn write_synthetic_epub(entries: &[(&str, &str)]) -> TempFileGuard {
        use std::io::Write as _;
        let path = std::env::temp_dir().join(format!("kt-typo-{}.epub", uuid::Uuid::new_v4()));
        let file = File::create(&path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        let deflated = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        zip.start_file("mimetype", stored).unwrap();
        zip.write_all(b"application/epub+zip").unwrap();
        for &(name, body) in entries {
            zip.start_file(name, deflated).unwrap();
            zip.write_all(body.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        TempFileGuard(path)
    }

    #[test]
    fn preview_viewport_and_theme_metadata_defaults_and_serde() {
        assert_eq!(PreviewViewport::default(), PreviewViewport::Paperwhite);
        assert_eq!(PreviewViewport::all().len(), 3);
        assert_eq!(PreviewViewport::Paperwhite.canvas_size(), (420, 560));
        assert_eq!(PreviewViewport::Scribe.canvas_size(), (465, 620));
        assert_eq!(PreviewViewport::Basic.canvas_size(), (390, 526));
        for &vp in PreviewViewport::all() {
            assert!(!vp.label().is_empty());
            let json = serde_json::to_string(&vp).unwrap();
            let decoded: PreviewViewport = serde_json::from_str(&json).unwrap();
            assert_eq!(decoded, vp);
        }

        assert_eq!(PreviewTheme::default(), PreviewTheme::EInkLight);
        assert_eq!(PreviewTheme::all().len(), 3);
        for &theme in PreviewTheme::all() {
            assert!(!theme.label().is_empty());
            let json = serde_json::to_string(&theme).unwrap();
            let decoded: PreviewTheme = serde_json::from_str(&json).unwrap();
            assert_eq!(decoded, theme);
        }

        let opts = PreviewRenderOptions::default();
        assert_eq!(opts.viewport, PreviewViewport::Paperwhite);
        assert_eq!(opts.theme, PreviewTheme::EInkLight);
        assert_eq!(opts.font_scale_pct, 100);
        assert!(opts.custom_excerpt.is_none());
    }

    #[test]
    fn live_preview_renders_all_viewports_themes_scales_and_presets() {
        let cfg = TypographyConfig::from_preset(ReadingPreset::Novel);

        for &viewport in PreviewViewport::all() {
            for &theme in PreviewTheme::all() {
                let opts = PreviewRenderOptions {
                    viewport,
                    theme,
                    font_scale_pct: 100,
                    custom_excerpt: None,
                };
                let img = render_live_typography_preview(&cfg, &opts);
                assert_eq!((img.width(), img.height()), viewport.canvas_size());

                let expected_paper = match theme {
                    PreviewTheme::EInkLight => Rgb([0xF4, 0xF3, 0xEE]),
                    PreviewTheme::EInkWarm => Rgb([0xF3, 0xE7, 0xD0]),
                    PreviewTheme::EInkDark => Rgb([0x14, 0x14, 0x14]),
                };
                assert_eq!(*img.get_pixel(4, 4), expected_paper);
                // Must actually render visible ink/chrome pixels distinct from paper
                assert!(
                    img.pixels().any(|&px| px != expected_paper),
                    "preview for {viewport:?}/{theme:?} must not be blank"
                );
            }
        }

        // Font scale clamping (75..=150) and live visual scaling
        let base_opts = PreviewRenderOptions::default();
        let img_50 = render_live_typography_preview(
            &cfg,
            &PreviewRenderOptions {
                font_scale_pct: 50,
                ..base_opts.clone()
            },
        );
        let img_75 = render_live_typography_preview(
            &cfg,
            &PreviewRenderOptions {
                font_scale_pct: 75,
                ..base_opts.clone()
            },
        );
        let img_100 = render_live_typography_preview(&cfg, &base_opts);
        let img_150 = render_live_typography_preview(
            &cfg,
            &PreviewRenderOptions {
                font_scale_pct: 150,
                ..base_opts.clone()
            },
        );
        let img_220 = render_live_typography_preview(
            &cfg,
            &PreviewRenderOptions {
                font_scale_pct: 220,
                ..base_opts.clone()
            },
        );
        assert_eq!(img_50.as_raw(), img_75.as_raw());
        assert_eq!(img_150.as_raw(), img_220.as_raw());
        assert_ne!(img_75.as_raw(), img_100.as_raw());
        assert_ne!(img_100.as_raw(), img_150.as_raw());

        // Distinct presets and code scaling produce distinct live previews
        let novel_img = render_live_typography_preview(
            &TypographyConfig::from_preset(ReadingPreset::Novel),
            &base_opts,
        );
        let tech_img = render_live_typography_preview(
            &TypographyConfig::from_preset(ReadingPreset::Technical),
            &base_opts,
        );
        let access_img = render_live_typography_preview(
            &TypographyConfig::from_preset(ReadingPreset::Accessible),
            &base_opts,
        );
        assert_ne!(novel_img.as_raw(), tech_img.as_raw());
        assert_ne!(tech_img.as_raw(), access_img.as_raw());

        let mut big_code = TypographyConfig::from_preset(ReadingPreset::Technical);
        big_code.code_font_scale_pct = 115;
        let big_code_img = render_live_typography_preview(&big_code, &base_opts);
        assert_ne!(tech_img.as_raw(), big_code_img.as_raw());
    }

    #[test]
    fn live_preview_applies_custom_css_overrides_in_real_time() {
        let opts = PreviewRenderOptions::default();
        let baseline = render_live_typography_preview(&TypographyConfig::default(), &opts);

        let css_cases = [
            "p { line-height: 2.0; }",
            "p { text-indent: 2.4em; }",
            "p { margin-bottom: 1.4em; }",
            "p { text-align: right; }",
            "p { letter-spacing: 0.12em; }",
            "p { font-size: 1.35em; }",
            "p { color: #882211; }",
            "body { background-color: #18222c; color: #eceff4; }",
            "body { margin-left: 12%; margin-right: 12%; }",
        ];

        for css in css_cases {
            let cfg = TypographyConfig {
                custom_css: css.to_owned(),
                ..Default::default()
            };
            let rendered = render_live_typography_preview(&cfg, &opts);
            assert_ne!(
                rendered.as_raw(),
                baseline.as_raw(),
                "custom CSS `{css}` must visibly update the live preview"
            );
        }

        // Verify exact custom background color + live unclosed rule typing
        let unclosed_cfg = TypographyConfig {
            custom_css: "body { background-color: #223344; color: #f5f5f0;".to_owned(),
            ..Default::default()
        };
        let unclosed_img = render_live_typography_preview(&unclosed_cfg, &opts);
        assert_eq!(*unclosed_img.get_pixel(4, 4), Rgb([0x22, 0x33, 0x44]));

        // Bare declarations without selector braces also apply cleanly
        let bare_cfg = TypographyConfig {
            custom_css: "background-color: #efe2cc; line-height: 1.9;".to_owned(),
            ..Default::default()
        };
        let bare_img = render_live_typography_preview(&bare_cfg, &opts);
        assert_eq!(*bare_img.get_pixel(4, 4), Rgb([0xEF, 0xE2, 0xCC]));

        // Pseudo-element drop cap rules must not hijack body font-size
        let parsed = parse_custom_css_overrides(
            "p.chapter-lead::first-letter { font-size: 3em; line-height: 0.85; }",
        );
        assert!(parsed.font_size_mult.is_none());
        assert!(parsed.line_height.is_none());
    }

    #[test]
    fn inspects_epub3_nested_toc_and_skips_cover_for_real_excerpt() {
        let container_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#;

        let opf_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
  <metadata>
    <dc:title>Signals in Glass</dc:title>
  </metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="cover" href="cover.xhtml" media-type="application/xhtml+xml"/>
    <item id="title" href="title.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch1" href="Text/ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch2" href="Text/ch2.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine>
    <itemref idref="cover"/>
    <itemref idref="title"/>
    <itemref idref="ch1"/>
    <itemref idref="ch2"/>
  </spine>
</package>"#;

        let nav_xhtml = r#"<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
  <body>
    <nav epub:type="landmarks">
      <ol><li><a epub:type="bodymatter" href="Text/ch1.xhtml">Start</a></li></ol>
    </nav>
    <nav epub:type="toc">
      <h1>Contents</h1>
      <ol>
        <li>
          <span>Part I: Light</span>
          <ol>
            <li>
              <a href="Text/ch1.xhtml">Chapter 1: The Observatory</a>
              <ol>
                <li><a href="Text/ch1.xhtml#instruments">Instruments</a></li>
              </ol>
            </li>
          </ol>
        </li>
        <li><a href="Text/ch2.xhtml">Chapter 2: Refraction</a></li>
      </ol>
    </nav>
  </body>
</html>"#;

        let cover_xhtml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><img src="cover.jpg" alt="Cover"/></body></html>"#;
        let title_xhtml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Signals in Glass</h1><p>By A. Lens</p></body></html>"#;
        let ch1_xhtml = r#"<html xmlns="http://www.w3.org/1999/xhtml">
  <head><title>Ch 1</title></head>
  <body>
    <h1>Chapter 1: The Observatory</h1>
    <p>High above the harbor mist, the <em>brass meridian circle</em> clicked softly as the dome shutters parted to reveal a band of cold winter stars.</p>
    <p>Every measurement recorded in the ledger depended on <strong>clean glass</strong>, steady hands, and patient calibration across three consecutive nights.</p>
    <p id="instruments">Beside the eyepiece sat a pocket notebook filled with optical tables and short formulas for correcting atmospheric drift.</p>
    <p>A fourth paragraph completes the opening page excerpt while demonstrating multi-paragraph pacing and indentation.</p>
    <p>A fifth paragraph should not be included beyond the four-paragraph cap.</p>
    <pre><code>fn refract(angle: f32) -&gt; f32 {
    angle * 1.00029
}</code></pre>
  </body>
</html>"#;
        let ch2_xhtml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Chapter 2</h1><p>Later that week the lenses arrived.</p></body></html>"#;

        let guard = write_synthetic_epub(&[
            ("META-INF/container.xml", container_xml),
            ("OEBPS/content.opf", opf_xml),
            ("OEBPS/nav.xhtml", nav_xhtml),
            ("OEBPS/cover.xhtml", cover_xhtml),
            ("OEBPS/title.xhtml", title_xhtml),
            ("OEBPS/Text/ch1.xhtml", ch1_xhtml),
            ("OEBPS/Text/ch2.xhtml", ch2_xhtml),
        ]);

        let (toc, excerpt_opt) = inspect_epub_toc_and_excerpt(&guard.0).unwrap();
        assert_eq!(
            toc,
            vec![
                TocEntry {
                    title: "Part I: Light".to_owned(),
                    href: String::new(),
                    depth: 0,
                },
                TocEntry {
                    title: "Chapter 1: The Observatory".to_owned(),
                    href: "OEBPS/Text/ch1.xhtml".to_owned(),
                    depth: 1,
                },
                TocEntry {
                    title: "Instruments".to_owned(),
                    href: "OEBPS/Text/ch1.xhtml#instruments".to_owned(),
                    depth: 2,
                },
                TocEntry {
                    title: "Chapter 2: Refraction".to_owned(),
                    href: "OEBPS/Text/ch2.xhtml".to_owned(),
                    depth: 0,
                },
            ]
        );

        let excerpt = excerpt_opt.expect("must extract real chapter excerpt");
        assert_eq!(excerpt.book_title, "Signals in Glass");
        assert_eq!(excerpt.chapter_title, "Chapter 1: The Observatory");
        assert_eq!(excerpt.paragraphs.len(), 4);
        assert!(excerpt.paragraphs[0].contains("brass meridian circle"));
        assert!(!excerpt.paragraphs[0].contains("<em>"));
        assert!(
            excerpt
                .code_sample
                .as_deref()
                .is_some_and(|c| c.contains("fn refract(angle: f32) -> f32"))
        );

        // Rendering the extracted real book excerpt succeeds and differs from default excerpt
        let default_img = render_live_typography_preview(
            &TypographyConfig::from_preset(ReadingPreset::Novel),
            &PreviewRenderOptions::default(),
        );
        let real_img = render_live_typography_preview(
            &TypographyConfig::from_preset(ReadingPreset::Novel),
            &PreviewRenderOptions {
                custom_excerpt: Some(excerpt),
                ..Default::default()
            },
        );
        assert_eq!((real_img.width(), real_img.height()), (420, 560));
        assert_ne!(real_img.as_raw(), default_img.as_raw());
    }

    #[test]
    fn inspects_epub2_ncx_and_spine_fallbacks() {
        let container_xml = r#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles><rootfile full-path="content.opf"/></rootfiles>
</container>"#;

        let opf_ncx = r#"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="2.0">
  <metadata><dc:title>Classic Monograph</dc:title></metadata>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="c1" href="ch01.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine toc="ncx"><itemref idref="c1"/></spine>
</package>"#;

        let ncx_xml = r#"<?xml version="1.0"?>
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/">
  <navMap>
    <navPoint id="np1" playOrder="1">
      <navLabel><text>Book One</text></navLabel>
      <content src="ch01.xhtml"/>
      <navPoint id="np2" playOrder="2">
        <navLabel><text>Section 1.1</text></navLabel>
        <content src="ch01.xhtml#s1"/>
      </navPoint>
    </navPoint>
  </navMap>
</ncx>"#;

        let ch01 = r#"<html><body><h2>Introduction</h2><p>In the early years of movable type, punchcutters shaped every counter and serif by hand so printed pages remained effortless to scan under candlelight.</p></body></html>"#;

        let guard_ncx = write_synthetic_epub(&[
            ("META-INF/container.xml", container_xml),
            ("content.opf", opf_ncx),
            ("toc.ncx", ncx_xml),
            ("ch01.xhtml", ch01),
        ]);

        let (toc, excerpt) = inspect_epub_toc_and_excerpt(&guard_ncx.0).unwrap();
        assert_eq!(toc.len(), 2);
        assert_eq!(toc[0].title, "Book One");
        assert_eq!(toc[0].depth, 0);
        assert_eq!(toc[1].title, "Section 1.1");
        assert_eq!(toc[1].href, "ch01.xhtml#s1");
        assert_eq!(toc[1].depth, 1);
        let ex = excerpt.expect("must extract excerpt from EPUB 2 chapter");
        assert_eq!(ex.chapter_title, "Introduction");
        assert!(ex.code_sample.is_none());

        // Spine fallback when neither nav nor toc.ncx exists
        let opf_plain = r#"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="2.0">
  <metadata><dc:title>Plain Spine Book</dc:title></metadata>
  <manifest>
    <item id="s1" href="text/chapter_01.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine><itemref idref="s1"/></spine>
</package>"#;

        let guard_plain = write_synthetic_epub(&[
            ("META-INF/container.xml", container_xml),
            ("content.opf", opf_plain),
            ("text/chapter_01.xhtml", ch01),
        ]);
        let (spine_toc, _) = inspect_epub_toc_and_excerpt(&guard_plain.0).unwrap();
        assert_eq!(
            spine_toc,
            vec![TocEntry {
                title: "Chapter 01".to_owned(),
                href: "text/chapter_01.xhtml".to_owned(),
                depth: 0,
            }]
        );
    }
}
