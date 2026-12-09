use std::path::{Path, PathBuf};

use super::clean_path;

fn is_bare_filesystem_path(s: &str) -> bool {
    if s.starts_with('/')
        || s.starts_with("./")
        || s.starts_with("../")
        || s.starts_with(r"\\")
        || s.starts_with(r".\")
        || s.starts_with(r"..\")
    {
        return true;
    }
    let bytes = s.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

/// Convert a `file://` URL (e.g. from macOS Finder/Dock drops) or an existing bare filesystem path
/// into a local `PathBuf`.
pub fn file_url_to_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file://"))
    {
        let after_scheme = &trimmed[7..];
        let rest_preview = if after_scheme
            .get(..9)
            .is_some_and(|h| h.eq_ignore_ascii_case("localhost"))
            && after_scheme.as_bytes().get(9).is_none_or(|&b| b == b'/')
        {
            &after_scheme[9..]
        } else {
            after_scheme
        };
        if rest_preview
            .split(['?', '#'])
            .next()
            .unwrap_or("")
            .is_empty()
        {
            return None;
        }
        if let Ok(parsed) = url::Url::parse(trimmed)
            && parsed.scheme().eq_ignore_ascii_case("file")
            && let Ok(path) = parsed.to_file_path()
        {
            if let Some(s) = path.to_str() {
                let mut normalized = s.to_owned();
                let bytes = normalized.as_bytes();
                if bytes.len() >= 4
                    && bytes[0] == b'/'
                    && bytes[1].is_ascii_alphabetic()
                    && bytes[2] == b':'
                    && (bytes[3] == b'/' || bytes[3] == b'\\')
                {
                    normalized.remove(0);
                }
                while normalized.len() > 1
                    && normalized.ends_with('/')
                    && !normalized.ends_with(":/")
                {
                    normalized.pop();
                }
                return Some(clean_path(PathBuf::from(normalized)));
            }
            return Some(clean_path(path));
        }
        // Fallback for non-standard `file://` strings (e.g. unescaped spaces or Windows paths on POSIX tests).
        let after_scheme = &trimmed[7..];
        let rest = if after_scheme
            .get(..9)
            .is_some_and(|h| h.eq_ignore_ascii_case("localhost"))
            && after_scheme.as_bytes().get(9).is_none_or(|&b| b == b'/')
        {
            &after_scheme[9..]
        } else {
            after_scheme
        };
        let without_query = rest.split(['?', '#']).next().unwrap_or(rest);
        let mut decoded = kt_core::text::percent_decode(without_query);
        if decoded.is_empty() {
            return None;
        }
        // Strip leading '/' before a Windows drive letter like "/C:/Users/..."
        let bytes = decoded.as_bytes();
        if bytes.len() >= 4
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
            && (bytes[3] == b'/' || bytes[3] == b'\\')
        {
            decoded.remove(0);
        }
        while decoded.len() > 1 && decoded.ends_with('/') && !decoded.ends_with(":/") {
            decoded.pop();
        }
        return Some(clean_path(PathBuf::from(decoded)));
    }

    let candidate = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| {
            trimmed
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
        })
        .unwrap_or(trimmed);
    if is_bare_filesystem_path(candidate) && Path::new(candidate).exists() {
        return Some(clean_path(PathBuf::from(candidate)));
    }
    None
}
