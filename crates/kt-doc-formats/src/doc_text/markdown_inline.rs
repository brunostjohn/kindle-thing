use super::latex_math::latex_math_to_mathml;
use crate::doc_formats::{
    MAX_EMBEDDED_IMAGE_BYTES, MAX_EMBEDDED_IMAGES, NormalizedImage, decode_data_image_uri,
    safe_read_local_asset, sniff_image_mime_and_ext, xml_escape,
};
use std::{collections::HashMap, path::Path};

pub(super) fn parse_atx_heading(line: &str) -> Option<(u8, &str)> {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) {
        let rest = &line[hashes..];
        if rest.starts_with(' ') || rest.starts_with('\t') {
            return Some((hashes as u8, rest.trim().trim_end_matches('#').trim()));
        }
    }
    None
}

pub(super) fn is_setext_underline(s: &str) -> bool {
    s.len() >= 3 && (s.bytes().all(|b| b == b'=') || s.bytes().all(|b| b == b'-'))
}

pub(super) fn is_md_hr(s: &str) -> bool {
    let compact: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    compact.len() >= 3
        && (compact.bytes().all(|b| b == b'-')
            || compact.bytes().all(|b| b == b'*')
            || compact.bytes().all(|b| b == b'_'))
}

pub(super) fn is_gfm_table_divider(s: &str) -> bool {
    let trimmed = s.trim().trim_matches('|');
    if !trimmed.contains('-') {
        return false;
    }
    trimmed.split('|').all(|cell| {
        let c = cell.trim();
        !c.is_empty() && c.bytes().all(|b| matches!(b, b'-' | b':'))
    })
}

pub(super) fn split_gfm_row(s: &str) -> Vec<&str> {
    s.trim()
        .trim_matches('|')
        .split('|')
        .map(str::trim)
        .collect()
}

pub(super) fn is_ul_item(s: &str) -> Option<&str> {
    s.strip_prefix("- ")
        .or_else(|| s.strip_prefix("* "))
        .or_else(|| s.strip_prefix("+ "))
}

pub(super) fn is_ol_item(s: &str) -> Option<&str> {
    let digits = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 && digits <= 5 {
        let rest = &s[digits..];
        if let Some(after) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
            return Some(after);
        }
    }
    None
}

pub(super) fn strip_md_markup(s: &str) -> String {
    s.replace("**", "")
        .replace("__", "")
        .replace("~~", "")
        .replace(['*', '`'], "")
        .trim()
        .to_owned()
}

pub fn register_local_or_data_image(
    src: &str,
    base_dir: &Path,
    images: &mut Vec<NormalizedImage>,
) -> Option<String> {
    if images.len() >= MAX_EMBEDDED_IMAGES {
        return None;
    }
    let trimmed = src.trim();
    let bytes = if trimmed.starts_with("data:") {
        decode_data_image_uri(trimmed)?
    } else {
        safe_read_local_asset(base_dir, trimmed, MAX_EMBEDDED_IMAGE_BYTES)?
    };
    let (mime, ext) = sniff_image_mime_and_ext(&bytes)?;
    let href = format!("images/img{}.{ext}", images.len());
    images.push(NormalizedImage {
        href: href.clone(),
        mime: mime.to_owned(),
        bytes,
    });
    Some(href)
}

pub(super) fn render_md_inline(
    input: &str,
    base_dir: &Path,
    images: &mut Vec<NormalizedImage>,
    fn_ids: &HashMap<String, String>,
) -> String {
    let mut out = String::with_capacity(input.len() + 32);
    let bytes = input.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            out.push_str("<br/>");
            i += 1;
            continue;
        }
        // Backslash escape
        if b == b'\\' && i + 1 < bytes.len() {
            let next_ch = input[i + 1..].chars().next().unwrap();
            out.push_str(&xml_escape(&next_ch.to_string()));
            i += 1 + next_ch.len_utf8();
            continue;
        }
        // Inline code `...`
        if b == b'`'
            && let Some(end) = input[i + 1..].find('`')
        {
            out.push_str(&format!(
                "<code>{}</code>",
                xml_escape(&input[i + 1..i + 1 + end])
            ));
            i += end + 2;
            continue;
        }
        // Inline math $...$
        if b == b'$'
            && bytes.get(i + 1) != Some(&b'$')
            && let Some(end) = input[i + 1..].find('$')
            && end > 0
            && !input[i + 1..i + 1 + end].starts_with(' ')
            && !input[i + 1..i + 1 + end].ends_with(' ')
        {
            let mml = latex_math_to_mathml(&input[i + 1..i + 1 + end], false);
            out.push_str(&mml);
            i += end + 2;
            continue;
        }
        // Image ![alt](src)
        if b == b'!'
            && bytes.get(i + 1) == Some(&b'[')
            && let Some(close_alt) = input[i + 2..].find(']')
        {
            let alt_end = i + 2 + close_alt;
            if bytes.get(alt_end + 1) == Some(&b'(')
                && let Some(close_url) = input[alt_end + 2..].find(')')
            {
                let alt = &input[i + 2..alt_end];
                let raw_src = input[alt_end + 2..alt_end + 2 + close_url]
                    .split_whitespace()
                    .next()
                    .unwrap_or("");
                if let Some(href) = register_local_or_data_image(raw_src, base_dir, images) {
                    out.push_str(&format!(
                        "<img src=\"{}\" alt=\"{}\"/>",
                        xml_escape(&href),
                        xml_escape(alt)
                    ));
                } else if !alt.is_empty() {
                    out.push_str(&xml_escape(alt));
                }
                i = alt_end + 2 + close_url + 1;
                continue;
            }
        }
        // Footnote reference [^label]
        if b == b'['
            && bytes.get(i + 1) == Some(&b'^')
            && let Some(close) = input[i + 2..].find(']')
        {
            let label = &input[i + 2..i + 2 + close];
            if let Some(clean_id) = fn_ids.get(label) {
                out.push_str(&format!(
                    "<a epub:type=\"noteref\" href=\"notes.xhtml#{}\"><sup>{}</sup></a>",
                    xml_escape(clean_id),
                    xml_escape(label)
                ));
                i += close + 3;
                continue;
            }
        }
        // Link [label](url)
        if b == b'['
            && let Some(close_lbl) = input[i + 1..].find(']')
        {
            let lbl_end = i + 1 + close_lbl;
            if bytes.get(lbl_end + 1) == Some(&b'(')
                && let Some(close_url) = input[lbl_end + 2..].find(')')
            {
                let lbl = &input[i + 1..lbl_end];
                let url = input[lbl_end + 2..lbl_end + 2 + close_url].trim();
                let inner = render_md_inline(lbl, base_dir, images, fn_ids);
                if url.starts_with("http://")
                    || url.starts_with("https://")
                    || url.starts_with("mailto:")
                {
                    out.push_str(&format!("<a href=\"{}\">{inner}</a>", xml_escape(url)));
                } else {
                    out.push_str(&inner);
                }
                i = lbl_end + 2 + close_url + 1;
                continue;
            }
        }
        // Bold **...** or __...__
        if (b == b'*' && bytes.get(i + 1) == Some(&b'*'))
            || (b == b'_' && bytes.get(i + 1) == Some(&b'_'))
        {
            let delim = &input[i..i + 2];
            if let Some(end) = input[i + 2..].find(delim)
                && end > 0
            {
                let inner = render_md_inline(&input[i + 2..i + 2 + end], base_dir, images, fn_ids);
                out.push_str(&format!("<strong>{inner}</strong>"));
                i += end + 4;
                continue;
            }
        }
        // Strikethrough ~~...~~
        if b == b'~'
            && bytes.get(i + 1) == Some(&b'~')
            && let Some(end) = input[i + 2..].find("~~")
            && end > 0
        {
            let inner = render_md_inline(&input[i + 2..i + 2 + end], base_dir, images, fn_ids);
            out.push_str(&format!("<s>{inner}</s>"));
            i += end + 4;
            continue;
        }
        // Italic *...* or _..._
        if b == b'*' || b == b'_' {
            let delim = b as char;
            if let Some(end) = input[i + 1..].find(delim)
                && end > 0
                && !input[i + 1..i + 1 + end].starts_with(' ')
                && !input[i + 1..i + 1 + end].ends_with(' ')
            {
                let inner = render_md_inline(&input[i + 1..i + 1 + end], base_dir, images, fn_ids);
                out.push_str(&format!("<em>{inner}</em>"));
                i += end + 2;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push_str(&xml_escape(&ch.to_string()));
        i += ch.len_utf8();
    }
    out
}
