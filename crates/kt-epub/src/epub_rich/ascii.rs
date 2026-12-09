// ============================================================================
// Zero-Alloc ASCII Case-Insensitive Helpers
// ============================================================================

pub use kt_core::text::contains_ascii_ignore_case;

#[inline]
pub fn find_ascii_ignore_case(haystack: &[u8], needle: &[u8]) -> Option<usize> {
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

#[inline]
pub fn starts_with_ascii_ignore_case(haystack: &str, prefix: &str) -> bool {
    let hb = haystack.as_bytes();
    let pb = prefix.as_bytes();
    hb.len() >= pb.len() && hb[..pb.len()].eq_ignore_ascii_case(pb)
}

#[inline]
pub fn ends_with_ascii_ignore_case(haystack: &str, suffix: &str) -> bool {
    let hb = haystack.as_bytes();
    let sb = suffix.as_bytes();
    hb.len() >= sb.len() && hb[hb.len() - sb.len()..].eq_ignore_ascii_case(sb)
}

#[inline]
pub fn strip_suffix_ascii_ignore_case<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    if ends_with_ascii_ignore_case(s, suffix) {
        Some(&s[..s.len() - suffix.len()])
    } else {
        None
    }
}

#[inline]
pub fn strip_important(val: &str) -> &str {
    if let Some(pos) = find_ascii_ignore_case(val.as_bytes(), b"!important") {
        val[..pos].trim()
    } else {
        val.trim()
    }
}

#[inline]
pub fn with_ascii_lower<R>(s: &str, f: impl FnOnce(&str) -> R) -> R {
    if !s.bytes().any(|b| b.is_ascii_uppercase()) {
        return f(s);
    }
    if s.len() <= 64 {
        let mut buf = [0u8; 64];
        for (dst, &src) in buf[..s.len()].iter_mut().zip(s.as_bytes()) {
            *dst = src.to_ascii_lowercase();
        }
        if let Ok(lower) = std::str::from_utf8(&buf[..s.len()]) {
            return f(lower);
        }
    }
    let owned = s.to_ascii_lowercase();
    f(&owned)
}
