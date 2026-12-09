use super::ascii::{
    contains_ascii_ignore_case, ends_with_ascii_ignore_case, find_ascii_ignore_case,
    starts_with_ascii_ignore_case,
};
use kt_core::{
    dom_util::dom_text,
    zip_util::{read_zip_entry, resolve_zip_relative},
};
use markup5ever_rcdom::{Handle, NodeData};
use std::fs::File;

const MAX_EMBEDDED_FONT_BYTES: usize = 16 * 1024 * 1024;

// ============================================================================
// 3. Embedded Publisher Fonts (@font-face -> $262 font + $418 bcRawFont)
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontFaceSpec {
    pub family: String,
    pub italic: bool,
    pub bold: bool,
    pub zip_path: String,
}

#[derive(Clone, Debug)]
pub struct EmbeddedFont {
    pub family: String,
    pub italic: bool,
    pub bold: bool,
    pub kfx_location: String,
    pub bytes: Vec<u8>,
}

pub fn extract_font_face_declarations(css: &str, css_path: &str) -> Vec<FontFaceSpec> {
    let mut specs = Vec::new();
    let css_bytes = css.as_bytes();
    let mut search_from = 0usize;
    while let Some(rel) = find_ascii_ignore_case(&css_bytes[search_from..], b"@font-face") {
        let at_pos = search_from + rel;
        let Some(open_rel) = css[at_pos..].find('{') else {
            break;
        };
        let body_start = at_pos + open_rel + 1;
        let Some(close_rel) = css[body_start..].find('}') else {
            break;
        };
        let body = &css[body_start..body_start + close_rel];
        search_from = body_start + close_rel + 1;

        let mut family = String::new();
        let mut italic = false;
        let mut bold = false;
        let mut url_href = String::new();
        for decl in body.split(';') {
            let Some((k, v)) = decl.split_once(':') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim();
            if key.eq_ignore_ascii_case("font-family") {
                family = val
                    .trim_matches(|c| c == '"' || c == '\'' || c == ' ')
                    .to_owned();
            } else if key.eq_ignore_ascii_case("font-style") {
                italic = contains_ascii_ignore_case(val, "italic")
                    || contains_ascii_ignore_case(val, "oblique");
            } else if key.eq_ignore_ascii_case("font-weight") {
                bold = contains_ascii_ignore_case(val, "bold")
                    || val.parse::<u32>().is_ok_and(|n| n >= 600);
            } else if key.eq_ignore_ascii_case("src") {
                // Pick the first url(...) pointing to .ttf or .otf
                let mut rest = val;
                while let Some(u) = find_ascii_ignore_case(rest.as_bytes(), b"url(") {
                    let after = &rest[u + 4..];
                    let Some(end) = after.find(')') else {
                        break;
                    };
                    let candidate = after[..end]
                        .trim()
                        .trim_matches(|c| c == '"' || c == '\'')
                        .split(['?', '#'])
                        .next()
                        .unwrap_or("");
                    if ends_with_ascii_ignore_case(candidate, ".ttf")
                        || ends_with_ascii_ignore_case(candidate, ".otf")
                    {
                        url_href = candidate.to_owned();
                        break;
                    }
                    if url_href.is_empty() && !candidate.is_empty() {
                        url_href = candidate.to_owned();
                    }
                    rest = &after[end + 1..];
                }
            }
        }
        if !family.is_empty() && !url_href.is_empty() {
            specs.push(FontFaceSpec {
                family,
                italic,
                bold,
                zip_path: resolve_zip_relative(css_path, &url_href),
            });
        }
    }
    specs
}

pub fn load_embedded_fonts(
    archive: &mut zip::ZipArchive<File>,
    specs: &[FontFaceSpec],
) -> Vec<EmbeddedFont> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for spec in specs {
        let key = (
            spec.family.to_ascii_lowercase(),
            spec.italic,
            spec.bold,
            spec.zip_path.clone(),
        );
        if !seen.insert(key) {
            continue;
        }
        let Some(bytes) = read_zip_entry(archive, &spec.zip_path) else {
            continue;
        };
        if bytes.len() < 12 || bytes.len() > MAX_EMBEDDED_FONT_BYTES {
            continue;
        }
        // Validate genuine unencrypted TrueType (00 01 00 00 / "true") or OpenType ("OTTO") magic
        let ext = if &bytes[0..4] == b"OTTO" {
            "otf"
        } else if bytes.starts_with(&[0x00, 0x01, 0x00, 0x00]) || &bytes[0..4] == b"true" {
            "ttf"
        } else {
            continue;
        };
        let kfx_location = format!("resource/font{}.{ext}", out.len());
        out.push(EmbeddedFont {
            family: spec.family.clone(),
            italic: spec.italic,
            bold: spec.bold,
            kfx_location,
            bytes,
        });
    }
    out
}

// ============================================================================
// 4. Popup Footnotes & Endnotes Detection
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FootnoteRole {
    Footnote,
    ChapterNote,
    Endnote,
    Sidenote,
}

impl FootnoteRole {
    pub const fn classification_sid(self) -> u32 {
        match self {
            Self::Footnote => 281,    // footnote
            Self::ChapterNote => 618, // yj.chapternote
            Self::Endnote => 619,     // yj.endnote
            Self::Sidenote => 620,    // yj.sidenote
        }
    }
}

pub fn is_footnote_ref_link(
    epub_type: Option<&str>,
    role: Option<&str>,
    classes: &[&str],
    link_text: &str,
    href: &str,
) -> bool {
    if epub_type.is_some_and(|t| {
        t.split_whitespace()
            .any(|tok| tok.eq_ignore_ascii_case("noteref"))
    }) {
        return true;
    }
    if role.is_some_and(|r| r.eq_ignore_ascii_case("doc-noteref")) {
        return true;
    }
    if classes.iter().any(|c| {
        contains_ascii_ignore_case(c, "noteref")
            || contains_ascii_ignore_case(c, "footnote")
            || contains_ascii_ignore_case(c, "fnref")
            || contains_ascii_ignore_case(c, "endnote")
    }) {
        return true;
    }
    // EPUB 2 heuristic: short numeric/symbolic link pointing to a #fn / #note / #ftn anchor
    if let Some((_, frag)) = href.split_once('#') {
        let looks_like_note_frag = starts_with_ascii_ignore_case(frag, "fn")
            || starts_with_ascii_ignore_case(frag, "ftn")
            || starts_with_ascii_ignore_case(frag, "note")
            || starts_with_ascii_ignore_case(frag, "endnote")
            || starts_with_ascii_ignore_case(frag, "en_")
            || contains_ascii_ignore_case(frag, "footnote");
        let t = link_text
            .trim()
            .trim_matches(|c| matches!(c, '[' | ']' | '(' | ')'));
        let short_marker = !t.is_empty()
            && t.chars().count() <= 4
            && t.chars()
                .all(|c| c.is_ascii_digit() || matches!(c, '*' | '†' | '‡' | '§'));
        if looks_like_note_frag && short_marker {
            return true;
        }
    }
    false
}

pub fn classify_footnote_target(
    tag: &str,
    epub_type: Option<&str>,
    role: Option<&str>,
    classes: &[&str],
    id: Option<&str>,
) -> Option<FootnoteRole> {
    if let Some(et) = epub_type {
        for tok in et.split_whitespace() {
            if tok.eq_ignore_ascii_case("footnote") || tok.eq_ignore_ascii_case("note") {
                return Some(FootnoteRole::Footnote);
            }
            if tok.eq_ignore_ascii_case("rearnote") || tok.eq_ignore_ascii_case("endnote") {
                return Some(FootnoteRole::Endnote);
            }
            if tok.eq_ignore_ascii_case("chapternote") {
                return Some(FootnoteRole::ChapterNote);
            }
            if tok.eq_ignore_ascii_case("sidenote") || tok.eq_ignore_ascii_case("marginalia") {
                return Some(FootnoteRole::Sidenote);
            }
        }
    }
    if let Some(r) = role {
        if r.eq_ignore_ascii_case("doc-footnote") {
            return Some(FootnoteRole::Footnote);
        }
        if r.eq_ignore_ascii_case("doc-endnote") || r.eq_ignore_ascii_case("doc-rearnote") {
            return Some(FootnoteRole::Endnote);
        }
    }
    if tag.eq_ignore_ascii_case("aside") {
        return Some(FootnoteRole::Footnote);
    }
    for c in classes {
        if contains_ascii_ignore_case(c, "endnote") || contains_ascii_ignore_case(c, "rearnote") {
            return Some(FootnoteRole::Endnote);
        }
        if contains_ascii_ignore_case(c, "sidenote") {
            return Some(FootnoteRole::Sidenote);
        }
        if contains_ascii_ignore_case(c, "footnote")
            || c.eq_ignore_ascii_case("fn")
            || c.eq_ignore_ascii_case("note")
        {
            return Some(FootnoteRole::Footnote);
        }
    }
    if let Some(id_str) = id {
        if starts_with_ascii_ignore_case(id_str, "endnote")
            || starts_with_ascii_ignore_case(id_str, "rearnote")
        {
            return Some(FootnoteRole::Endnote);
        }
        if starts_with_ascii_ignore_case(id_str, "fn")
            || starts_with_ascii_ignore_case(id_str, "ftn")
            || starts_with_ascii_ignore_case(id_str, "footnote")
        {
            return Some(FootnoteRole::Footnote);
        }
    }
    None
}

// ============================================================================
// 6. Ruby / Furigana DOM Parser & Language Reflow Feature Mapper
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RubySegment {
    pub base_text: String,
    pub ruby_text: String,
}

/// Parse `<ruby>` elements (including `<rb>`, `<rt>`, `<rtc>`, and ignoring `<rp>` fallbacks).
pub fn parse_ruby_dom(node: &Handle) -> Vec<RubySegment> {
    let mut segments = Vec::new();
    let mut pending_base = String::new();
    for child in node.children.borrow().iter() {
        match &child.data {
            NodeData::Text { contents } => {
                pending_base.push_str(&contents.borrow());
            }
            NodeData::Element { name, .. } => {
                let tag = name.local.as_ref();
                if tag.eq_ignore_ascii_case("rp") {
                    // Ignore fallback parentheses
                } else if tag.eq_ignore_ascii_case("rb") {
                    dom_text(child, &mut pending_base);
                } else if tag.eq_ignore_ascii_case("rt") || tag.eq_ignore_ascii_case("rtc") {
                    let mut rt = String::new();
                    dom_text(child, &mut rt);
                    let base_clean = pending_base.trim().to_owned();
                    let rt_clean = rt.trim().to_owned();
                    pending_base.clear();
                    if !base_clean.is_empty() {
                        segments.push(RubySegment {
                            base_text: base_clean,
                            ruby_text: rt_clean,
                        });
                    }
                } else {
                    dom_text(child, &mut pending_base);
                }
            }
            _ => {}
        }
    }
    let tail = pending_base.trim().to_owned();
    if !tail.is_empty() {
        segments.push(RubySegment {
            base_text: tail,
            ruby_text: String::new(),
        });
    }
    segments
}

/// Map BCP-47 book language + writing modes to official Amazon `$585 content_features` entries.
pub fn language_reflow_features(
    language: &str,
    has_vertical_writing: bool,
    has_mixed_writing: bool,
) -> Vec<(&'static str, i128)> {
    let lower = language.trim().to_ascii_lowercase();
    let base = lower.split(['-', '_']).next().unwrap_or("");
    let mut feats: Vec<(&'static str, i128)> = Vec::new();
    match base {
        "ja" | "jpn" => {
            feats.push(("jp-reflow-language", 1));
            if has_vertical_writing {
                feats.push(("jpvertical-reflow-language", 2));
            }
        }
        "ar" | "ara" => feats.push(("ar-reflow-language", 1)),
        "he" | "heb" | "iw" => feats.push(("he-reflow-language", 1)),
        "fa" | "fas" | "per" => feats.push(("fa-reflow-language", 1)),
        "zh" | "zho" => {
            if lower.contains("hant")
                || lower.contains("-tw")
                || lower.contains("-hk")
                || lower.contains("-mo")
            {
                feats.push(("tcn-reflow-language", 1));
            } else {
                feats.push(("cn-reflow-language", 1));
            }
        }
        "hi" | "ta" | "ml" | "mr" | "gu" | "bn" | "te" | "kn" | "pa" => {
            feats.push(("reflow-language", 3));
        }
        _ => {}
    }
    if has_mixed_writing {
        feats.push(("yj_mixed_writing_mode", 1));
    }
    feats
}
