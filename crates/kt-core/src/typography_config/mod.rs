//! Pure typography preset configuration, cache fingerprinting, and override CSS generation.

mod sanitize;

pub use sanitize::sanitize_custom_css;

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
    #[serde(default)]
    pub line_height_pct: u16,
    #[serde(default)]
    pub paragraph_spacing_pct: u16,
    #[serde(default)]
    pub paragraph_indent_pct: u16,
    #[serde(default)]
    pub drop_caps: bool,
    #[serde(default)]
    pub justify_text: Option<bool>,
    #[serde(default)]
    pub letter_spacing_milli_em: u16,
    #[serde(default = "default_code_scale")]
    pub code_font_scale_pct: u16,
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

    pub fn effective_line_height_pct(&self) -> Option<u16> {
        if self.line_height_pct == 0 {
            None
        } else {
            Some(
                self.line_height_pct
                    .clamp(MIN_LINE_HEIGHT_PCT, MAX_LINE_HEIGHT_PCT),
            )
        }
    }

    pub fn effective_paragraph_spacing_pct(&self) -> u16 {
        self.paragraph_spacing_pct.min(MAX_PARAGRAPH_SPACING_PCT)
    }

    pub fn effective_paragraph_indent_pct(&self) -> u16 {
        self.paragraph_indent_pct.min(MAX_PARAGRAPH_INDENT_PCT)
    }

    pub fn effective_letter_spacing_milli_em(&self) -> u16 {
        self.letter_spacing_milli_em
            .min(MAX_LETTER_SPACING_MILLI_EM)
    }

    pub fn effective_code_scale_pct(&self) -> u16 {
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

    /// Build override CSS compatible with `CssSheet::parse_css` and
    /// `parse_rich_css_declarations`. Returns an empty string when [`Self::is_noop`].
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
