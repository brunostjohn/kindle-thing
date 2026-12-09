use kt_core::text::decode_text_bytes;
use kt_core::zip_util::read_zip_entry_bounded;
use roxmltree::Node;
use std::fs::File;

/// Decode Windows-1251 (Cyrillic — standard for Russian `.fb2` ebooks) into UTF-8.
pub(super) fn decode_windows_1251(bytes: &[u8]) -> String {
    const HIGH_TABLE: [char; 128] = [
        '\u{0402}', '\u{0403}', '\u{201A}', '\u{0453}', '\u{201E}', '\u{2026}', '\u{2020}',
        '\u{2021}', '\u{20AC}', '\u{2030}', '\u{0409}', '\u{2039}', '\u{040A}', '\u{040C}',
        '\u{040B}', '\u{040F}', '\u{0452}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}',
        '\u{2022}', '\u{2013}', '\u{2014}', '\u{0098}', '\u{2122}', '\u{0459}', '\u{203A}',
        '\u{045A}', '\u{045C}', '\u{045B}', '\u{045F}', '\u{00A0}', '\u{040E}', '\u{045E}',
        '\u{0408}', '\u{00A4}', '\u{0490}', '\u{00A6}', '\u{00A7}', '\u{0401}', '\u{00A9}',
        '\u{0404}', '\u{00AB}', '\u{00AC}', '\u{00AD}', '\u{00AE}', '\u{0407}', '\u{00B0}',
        '\u{00B1}', '\u{0406}', '\u{0456}', '\u{0491}', '\u{00B5}', '\u{00B6}', '\u{00B7}',
        '\u{0451}', '\u{2116}', '\u{0454}', '\u{00BB}', '\u{0458}', '\u{0405}', '\u{0455}',
        '\u{0457}', '\u{0410}', '\u{0411}', '\u{0412}', '\u{0413}', '\u{0414}', '\u{0415}',
        '\u{0416}', '\u{0417}', '\u{0418}', '\u{0419}', '\u{041A}', '\u{041B}', '\u{041C}',
        '\u{041D}', '\u{041E}', '\u{041F}', '\u{0420}', '\u{0421}', '\u{0422}', '\u{0423}',
        '\u{0424}', '\u{0425}', '\u{0426}', '\u{0427}', '\u{0428}', '\u{0429}', '\u{042A}',
        '\u{042B}', '\u{042C}', '\u{042D}', '\u{042E}', '\u{042F}', '\u{0430}', '\u{0431}',
        '\u{0432}', '\u{0433}', '\u{0434}', '\u{0435}', '\u{0436}', '\u{0437}', '\u{0438}',
        '\u{0439}', '\u{043A}', '\u{043B}', '\u{043C}', '\u{043D}', '\u{043E}', '\u{043F}',
        '\u{0440}', '\u{0441}', '\u{0442}', '\u{0443}', '\u{0444}', '\u{0445}', '\u{0446}',
        '\u{0447}', '\u{0448}', '\u{0449}', '\u{044A}', '\u{044B}', '\u{044C}', '\u{044D}',
        '\u{044E}', '\u{044F}',
    ];
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        if b < 0x80 {
            out.push(b as char);
        } else {
            out.push(HIGH_TABLE[(b - 0x80) as usize]);
        }
    }
    out
}

pub(super) fn find_ascii_ignore_case(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let n = needle.len();
    if n == 0 {
        return Some(0);
    }
    if haystack.len() < n {
        return None;
    }
    let first = needle[0];
    let first_upper = first.to_ascii_uppercase();
    let last_start = haystack.len() - n;
    let mut i = 0;
    if first == first_upper {
        while i <= last_start {
            let rel = haystack[i..=last_start].iter().position(|&b| b == first)?;
            let pos = i + rel;
            if haystack[pos..pos + n].eq_ignore_ascii_case(needle) {
                return Some(pos);
            }
            i = pos + 1;
        }
        return None;
    }
    while i <= last_start {
        if (haystack[i] == first || haystack[i] == first_upper)
            && haystack[i..i + n].eq_ignore_ascii_case(needle)
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

pub(super) fn contains_ascii_ignore_case(haystack: &[u8], needle: &[u8]) -> bool {
    find_ascii_ignore_case(haystack, needle).is_some()
}

fn xml_decl_needs_rewrite(decl: &str) -> bool {
    let bytes = decl.as_bytes();
    let Some(pos) = find_ascii_ignore_case(bytes, b"encoding") else {
        return false;
    };
    let mut i = pos + "encoding".len();
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'=' {
        return true;
    }
    i += 1;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() || !matches!(bytes[i], b'"' | b'\'') {
        return true;
    }
    let quote = bytes[i];
    i += 1;
    let start = i;
    while i < bytes.len() && bytes[i] != quote {
        i += 1;
    }
    if i >= bytes.len() {
        return true;
    }
    !decl[start..i].trim().eq_ignore_ascii_case("utf-8")
}

pub(super) fn decode_xml_bytes(bytes: &[u8]) -> String {
    let head = &bytes[..bytes.len().min(256)];
    let mut decoded = if contains_ascii_ignore_case(head, b"windows-1251")
        || contains_ascii_ignore_case(head, b"cp1251")
    {
        decode_windows_1251(bytes)
    } else {
        decode_text_bytes(bytes)
    };
    let trimmed_start = decoded.len() - decoded.trim_start().len();
    if decoded[trimmed_start..].starts_with("<?xml")
        && let Some(end_rel) = decoded[trimmed_start..].find("?>")
    {
        let decl_end = trimmed_start + end_rel + 2;
        if trimmed_start > 0 || xml_decl_needs_rewrite(&decoded[trimmed_start..decl_end]) {
            const UTF8_DECL_PREFIX: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"";
            const MIN_DECL_PREFIX: &str = "<?xml version=\"1.0\"";
            const DECL_SUFFIX: &str = "?>";
            if decl_end >= UTF8_DECL_PREFIX.len() + DECL_SUFFIX.len() {
                let pad = decl_end - UTF8_DECL_PREFIX.len() - DECL_SUFFIX.len();
                let mut patch = String::with_capacity(decl_end);
                patch.push_str(UTF8_DECL_PREFIX);
                for _ in 0..pad {
                    patch.push(' ');
                }
                patch.push_str(DECL_SUFFIX);
                decoded.replace_range(..decl_end, &patch);
            } else if decl_end >= MIN_DECL_PREFIX.len() + DECL_SUFFIX.len() {
                let pad = decl_end - MIN_DECL_PREFIX.len() - DECL_SUFFIX.len();
                let mut patch = String::with_capacity(decl_end);
                patch.push_str(MIN_DECL_PREFIX);
                for _ in 0..pad {
                    patch.push(' ');
                }
                patch.push_str(DECL_SUFFIX);
                decoded.replace_range(..decl_end, &patch);
            } else {
                decoded.replace_range(..decl_end, "<?xml version=\"1.0\" encoding=\"UTF-8\"?>");
            }
        }
    }
    decoded
}

pub(super) fn extract_open_tag_attr(open_tag: &str, attr_local_name: &str) -> Option<String> {
    let bytes = open_tag.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && bytes[i] != b'<' {
        i += 1;
    }
    if i < bytes.len() {
        i += 1;
    }
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && !matches!(bytes[i], b'>' | b'/') {
        i += 1;
    }
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || matches!(bytes[i], b'>' | b'/') {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'=' | b'>' | b'/')
        {
            i += 1;
        }
        let full_name = &open_tag[name_start..i];
        let local = full_name.rsplit(':').next().unwrap_or(full_name);
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || !matches!(bytes[i], b'"' | b'\'') {
            continue;
        }
        let quote = bytes[i];
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        let val = &open_tag[val_start..i];
        if i < bytes.len() {
            i += 1;
        }
        if local.eq_ignore_ascii_case(attr_local_name) {
            return Some(val.trim().to_owned());
        }
    }
    None
}

pub(super) fn node_text(node: Node<'_, '_>) -> String {
    let mut out = String::new();
    for desc in node.descendants() {
        if desc.is_text()
            && let Some(t) = desc.text()
        {
            out.push_str(t);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn attr_local<'a>(node: Node<'a, 'a>, local: &str) -> Option<&'a str> {
    node.attributes()
        .find(|a| a.name().eq_ignore_ascii_case(local))
        .map(|a| a.value())
}

pub(super) fn sanitize_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 3);
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() || out.as_bytes()[0].is_ascii_digit() {
        format!("id_{out}")
    } else {
        out
    }
}

pub(super) fn read_zip_text(
    zip: &mut zip::ZipArchive<File>,
    name: &str,
    max_bytes: u64,
) -> Option<String> {
    let bytes = read_zip_entry_bounded(zip, name, max_bytes)?;
    Some(decode_xml_bytes(&bytes))
}

pub(super) fn read_zip_bytes(
    zip: &mut zip::ZipArchive<File>,
    name: &str,
    max_bytes: u64,
) -> Option<Vec<u8>> {
    read_zip_entry_bounded(zip, name, max_bytes)
}
