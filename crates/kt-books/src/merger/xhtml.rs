//! Single-pass collision-free XHTML attribute rewriter for merged EPUB anthologies.

use rustc_hash::FxHashMap;
use std::borrow::Cow;

/// Single-pass XHTML attribute scanner rewriting `src="..."`, `href="..."`, `xlink:href="..."`,
/// and `id="..."` attribute values using O(1) `FxHashMap` exact lookups so prefix collisions
/// (such as `#fn1` vs `#fn10`) can never corrupt longer IDs or prose outside markup tags.
pub(super) fn rewrite_xhtml_attributes<'a>(
    xhtml: &'a str,
    img_map: &FxHashMap<&str, &str>,
    fn_map: &FxHashMap<&str, &str>,
) -> Cow<'a, str> {
    if img_map.is_empty() && fn_map.is_empty() {
        return Cow::Borrowed(xhtml);
    }

    let bytes = xhtml.as_bytes();
    let len = bytes.len();
    let mut out = String::new();
    let mut last_copied = 0usize;
    let mut i = 0usize;

    while i < len {
        let Some(rel_lt) = bytes[i..].iter().position(|&b| b == b'<') else {
            break;
        };
        let lt = i + rel_lt;

        if bytes[lt..].starts_with(b"<!--") {
            if let Some(end_rel) = xhtml[lt + 4..].find("-->") {
                i = lt + 4 + end_rel + 3;
                continue;
            }
            break;
        }
        if bytes[lt..].starts_with(b"<![CDATA[") {
            if let Some(end_rel) = xhtml[lt + 9..].find("]]>") {
                i = lt + 9 + end_rel + 3;
                continue;
            }
            break;
        }
        if bytes
            .get(lt + 1)
            .is_some_and(|&b| matches!(b, b'/' | b'?' | b'!'))
        {
            if let Some(gt_rel) = bytes[lt + 2..].iter().position(|&b| b == b'>') {
                i = lt + 2 + gt_rel + 1;
                continue;
            }
            break;
        }

        // Start tag: advance past tag name
        let mut p = lt + 1;
        while p < len && !bytes[p].is_ascii_whitespace() && bytes[p] != b'>' && bytes[p] != b'/' {
            p += 1;
        }

        while p < len {
            while p < len && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            if p >= len || bytes[p] == b'>' {
                break;
            }
            if bytes[p] == b'/' {
                p += 1;
                continue;
            }

            let attr_start = p;
            while p < len
                && !bytes[p].is_ascii_whitespace()
                && !matches!(bytes[p], b'=' | b'>' | b'/')
            {
                p += 1;
            }
            let attr_end = p;
            if attr_start == attr_end {
                p += 1;
                continue;
            }

            while p < len && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            if p < len && bytes[p] == b'=' {
                p += 1;
                while p < len && bytes[p].is_ascii_whitespace() {
                    p += 1;
                }
                if p >= len {
                    break;
                }
                let (val_start, val_end) = if bytes[p] == b'"' || bytes[p] == b'\'' {
                    let quote = bytes[p];
                    p += 1;
                    let vs = p;
                    while p < len && bytes[p] != quote {
                        p += 1;
                    }
                    let ve = p;
                    if p < len {
                        p += 1;
                    }
                    (vs, ve)
                } else {
                    let vs = p;
                    while p < len && !bytes[p].is_ascii_whitespace() && bytes[p] != b'>' {
                        p += 1;
                    }
                    (vs, p)
                };

                let attr_name = &xhtml[attr_start..attr_end];
                let attr_val = &xhtml[val_start..val_end];
                let replacement: Option<(&str, &str)> = if attr_name.eq_ignore_ascii_case("src") {
                    img_map.get(attr_val).map(|&new_v| ("", new_v))
                } else if attr_name.eq_ignore_ascii_case("href")
                    || attr_name.eq_ignore_ascii_case("xlink:href")
                {
                    if let Some(frag) = attr_val.strip_prefix("notes.xhtml#") {
                        fn_map.get(frag).map(|&new_id| ("notes.xhtml#", new_id))
                    } else if let Some(frag) = attr_val.strip_prefix('#') {
                        fn_map.get(frag).map(|&new_id| ("#", new_id))
                    } else {
                        img_map.get(attr_val).map(|&new_v| ("", new_v))
                    }
                } else if attr_name.eq_ignore_ascii_case("id") {
                    fn_map.get(attr_val).map(|&new_id| ("", new_id))
                } else {
                    None
                };

                if let Some((prefix, new_val)) = replacement {
                    if out.is_empty() {
                        out.reserve(xhtml.len() + 64);
                    }
                    out.push_str(&xhtml[last_copied..val_start]);
                    out.push_str(prefix);
                    out.push_str(new_val);
                    last_copied = val_end;
                }
            }
        }

        i = if p < len && bytes[p] == b'>' {
            p + 1
        } else {
            p
        };
    }

    if last_copied == 0 {
        Cow::Borrowed(xhtml)
    } else {
        out.push_str(&xhtml[last_copied..]);
        Cow::Owned(out)
    }
}
