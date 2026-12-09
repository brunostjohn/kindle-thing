//! HTML tag stripping and named/numeric entity decoding for Calibre OPF descriptions.

use kt_core::text::collapse_whitespace;

pub(super) fn is_block_html_tag(tag: &str) -> bool {
    matches!(
        tag,
        "p" | "div"
            | "br"
            | "li"
            | "tr"
            | "td"
            | "th"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "blockquote"
            | "hr"
            | "section"
            | "article"
            | "dt"
            | "dd"
    )
}

pub(super) fn strip_html_to_plain_text(raw: &str) -> String {
    let mut text = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut skip_end_tag: Option<&'static str> = None;

    while i < len {
        if let Some(end_tag) = skip_end_tag {
            if bytes[i] == b'<'
                && let Some(close_rel) = raw[i..].find('>')
            {
                let inner = raw[i + 1..i + close_rel].trim();
                if let Some(after_slash) = inner.strip_prefix('/') {
                    let name = after_slash.split_whitespace().next().unwrap_or("");
                    if name.eq_ignore_ascii_case(end_tag) {
                        skip_end_tag = None;
                        i += close_rel + 1;
                        continue;
                    }
                }
            }
            if let Some(ch) = raw[i..].chars().next() {
                i += ch.len_utf8();
            } else {
                break;
            }
            continue;
        }

        if bytes[i] == b'<' {
            if raw[i..].starts_with("<!--") {
                if let Some(end_rel) = raw[i + 4..].find("-->") {
                    i += 4 + end_rel + 3;
                } else {
                    break;
                }
                continue;
            }
            let next_b = bytes.get(i + 1).copied();
            if next_b.is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'/' | b'!' | b'?'))
                && let Some(close_rel) = raw[i..].find('>')
            {
                let inner = raw[i + 1..i + close_rel].trim();
                let is_closing = inner.starts_with('/');
                let is_self_closing = inner.ends_with('/');
                let tag_name = inner
                    .trim_start_matches('/')
                    .split(|c: char| c.is_ascii_whitespace() || c == '/')
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();

                if !is_closing && !is_self_closing {
                    if tag_name == "script" {
                        skip_end_tag = Some("script");
                    } else if tag_name == "style" {
                        skip_end_tag = Some("style");
                    }
                }
                if is_block_html_tag(&tag_name) && !text.is_empty() && !text.ends_with(' ') {
                    text.push(' ');
                }
                i += close_rel + 1;
                continue;
            }
        }

        if let Some(ch) = raw[i..].chars().next() {
            text.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    let decoded = decode_html_entities(&text);
    collapse_whitespace(&decoded)
}

fn decode_html_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp_idx) = rest.find('&') {
        out.push_str(&rest[..amp_idx]);
        let after_amp = &rest[amp_idx + 1..];
        if let Some(semi_idx) = after_amp.find(';')
            && semi_idx > 0
            && semi_idx <= 16
        {
            let entity = &after_amp[..semi_idx];
            if let Some(ch) = decode_single_entity(entity) {
                out.push(ch);
                rest = &after_amp[semi_idx + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after_amp;
    }
    out.push_str(rest);
    out
}

fn decode_single_entity(entity: &str) -> Option<char> {
    if let Some(hex) = entity
        .strip_prefix("#x")
        .or_else(|| entity.strip_prefix("#X"))
    {
        return u32::from_str_radix(hex, 16)
            .ok()
            .filter(|&cp| cp != 0)
            .and_then(char::from_u32);
    }
    if let Some(dec) = entity.strip_prefix('#') {
        return dec
            .parse::<u32>()
            .ok()
            .filter(|&cp| cp != 0)
            .and_then(char::from_u32);
    }
    match entity {
        "amp" | "AMP" => Some('&'),
        "lt" | "LT" => Some('<'),
        "gt" | "GT" => Some('>'),
        "quot" | "QUOT" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        "mdash" => Some('\u{2014}'),
        "ndash" => Some('\u{2013}'),
        "hellip" => Some('\u{2026}'),
        "lsquo" => Some('\u{2018}'),
        "rsquo" => Some('\u{2019}'),
        "ldquo" => Some('\u{201C}'),
        "rdquo" => Some('\u{201D}'),
        "copy" => Some('\u{00A9}'),
        "reg" => Some('\u{00AE}'),
        "trade" => Some('\u{2122}'),
        "bull" => Some('\u{2022}'),
        "middot" => Some('\u{00B7}'),
        "laquo" => Some('\u{00AB}'),
        "raquo" => Some('\u{00BB}'),
        _ => None,
    }
}
