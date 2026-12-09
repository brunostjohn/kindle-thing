use super::{
    HighlightSpan, HighlightState, MultilineString, TokenKind, chars_to_string, is_ident_cont,
    push_span, slice_starts_with,
};

pub(super) fn highlight_json(chars: &[char]) -> Vec<HighlightSpan> {
    let n = chars.len();
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < n {
        if chars[i] == '"' {
            let start = i;
            i += 1;
            while i < n {
                if chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if chars[i] == '"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            let mut peek = i;
            while peek < n && chars[peek].is_whitespace() {
                peek += 1;
            }
            let kind = if peek < n && chars[peek] == ':' {
                TokenKind::Property
            } else {
                TokenKind::StringLit
            };
            push_span(&mut out, start, i - start, kind);
            continue;
        }
        if chars[i].is_ascii_digit()
            || (chars[i] == '-' && i + 1 < n && chars[i + 1].is_ascii_digit())
        {
            let start = i;
            i += 1;
            while i < n
                && (chars[i].is_ascii_digit() || matches!(chars[i], '.' | 'e' | 'E' | '+' | '-'))
            {
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Number);
            continue;
        }
        if chars[i].is_ascii_alphabetic() {
            let start = i;
            while i < n && chars[i].is_ascii_alphabetic() {
                i += 1;
            }
            let word = chars_to_string(&chars[start..i]);
            if matches!(word.as_str(), "true" | "false" | "null") {
                push_span(&mut out, start, i - start, TokenKind::Keyword);
            }
            continue;
        }
        i += 1;
    }
    out
}

pub(super) fn highlight_yaml(chars: &[char]) -> Vec<HighlightSpan> {
    let n = chars.len();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < n && chars[i].is_whitespace() {
        i += 1;
    }
    if i < n && chars[i] == '#' {
        push_span(&mut out, i, n - i, TokenKind::Comment);
        return out;
    }
    if slice_starts_with(chars, i, &['-', '-', '-'])
        || slice_starts_with(chars, i, &['.', '.', '.'])
    {
        push_span(&mut out, i, 3, TokenKind::Punctuation);
        i += 3;
    }
    // Skip leading list marker `- `
    if i + 1 < n && chars[i] == '-' && chars[i + 1] == ' ' {
        i += 2;
        while i < n && chars[i].is_whitespace() {
            i += 1;
        }
    }
    // Check for `key:` mapping at start
    let key_start = i;
    let mut j = i;
    while j < n && (chars[j].is_ascii_alphanumeric() || matches!(chars[j], '_' | '-' | '.')) {
        j += 1;
    }
    if j > key_start && j < n && chars[j] == ':' && (j + 1 == n || chars[j + 1].is_whitespace()) {
        push_span(&mut out, key_start, j - key_start, TokenKind::Property);
        i = j + 1;
    }
    while i < n {
        if chars[i] == '#' && (i == 0 || chars[i - 1].is_whitespace()) {
            push_span(&mut out, i, n - i, TokenKind::Comment);
            break;
        }
        if chars[i] == '"' || chars[i] == '\'' {
            let q = chars[i];
            let start = i;
            i += 1;
            while i < n {
                if q == '"' && chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if chars[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::StringLit);
            continue;
        }
        if (chars[i].is_ascii_digit()
            || (chars[i] == '-' && i + 1 < n && chars[i + 1].is_ascii_digit()))
            && (i == 0 || !is_ident_cont(chars[i - 1], false))
        {
            let start = i;
            i += 1;
            while i < n && (chars[i].is_ascii_digit() || matches!(chars[i], '.' | '_' | 'e' | 'E'))
            {
                i += 1;
            }
            if i == n || chars[i].is_whitespace() || matches!(chars[i], ',' | ']' | '}') {
                push_span(&mut out, start, i - start, TokenKind::Number);
            }
            continue;
        }
        if chars[i].is_ascii_alphabetic() && (i == 0 || !is_ident_cont(chars[i - 1], false)) {
            let start = i;
            while i < n && is_ident_cont(chars[i], false) {
                i += 1;
            }
            let w = chars_to_string(&chars[start..i]).to_ascii_lowercase();
            if matches!(w.as_str(), "true" | "false" | "null" | "yes" | "no")
                && (i == n || chars[i].is_whitespace() || matches!(chars[i], ',' | ']' | '}'))
            {
                push_span(&mut out, start, i - start, TokenKind::Keyword);
            }
            continue;
        }
        i += 1;
    }
    out
}

pub(super) fn highlight_toml(chars: &[char], state: &mut HighlightState) -> Vec<HighlightSpan> {
    let n = chars.len();
    let mut out = Vec::new();
    let mut i = 0usize;

    if let Some(ms) = state.multiline_string {
        let delim = match ms {
            MultilineString::TripleDouble => ['"', '"', '"'],
            _ => ['\'', '\'', '\''],
        };
        let start = i;
        while i < n {
            if ms == MultilineString::TripleDouble && chars[i] == '\\' && i + 1 < n {
                i += 2;
                continue;
            }
            if slice_starts_with(chars, i, &delim) {
                i += 3;
                state.multiline_string = None;
                break;
            }
            i += 1;
        }
        push_span(&mut out, start, i - start, TokenKind::StringLit);
        if i >= n {
            return out;
        }
    }

    while i < n && chars[i].is_whitespace() {
        i += 1;
    }
    if i < n && chars[i] == '[' {
        let start = i;
        while i < n && chars[i] != '#' {
            i += 1;
        }
        let mut end = i;
        while end > start && chars[end - 1].is_whitespace() {
            end -= 1;
        }
        push_span(&mut out, start, end - start, TokenKind::Type);
        if i < n && chars[i] == '#' {
            push_span(&mut out, i, n - i, TokenKind::Comment);
        }
        return out;
    }

    // Check leading key before '='
    let key_start = i;
    let mut j = i;
    while j < n && (chars[j].is_ascii_alphanumeric() || matches!(chars[j], '_' | '-' | '.')) {
        j += 1;
    }
    let mut peek = j;
    while peek < n && chars[peek].is_whitespace() {
        peek += 1;
    }
    if j > key_start && peek < n && chars[peek] == '=' {
        push_span(&mut out, key_start, j - key_start, TokenKind::Property);
        i = peek + 1;
    }

    while i < n {
        if chars[i] == '#' {
            push_span(&mut out, i, n - i, TokenKind::Comment);
            break;
        }
        if slice_starts_with(chars, i, &['"', '"', '"'])
            || slice_starts_with(chars, i, &['\'', '\'', '\''])
        {
            let q = chars[i];
            let ms = if q == '"' {
                MultilineString::TripleDouble
            } else {
                MultilineString::TripleSingle
            };
            let delim = [q, q, q];
            let start = i;
            i += 3;
            state.multiline_string = Some(ms);
            while i < n {
                if q == '"' && chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if slice_starts_with(chars, i, &delim) {
                    i += 3;
                    state.multiline_string = None;
                    break;
                }
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::StringLit);
            continue;
        }
        if chars[i] == '"' || chars[i] == '\'' {
            let q = chars[i];
            let start = i;
            i += 1;
            while i < n {
                if q == '"' && chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if chars[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::StringLit);
            continue;
        }
        if chars[i].is_ascii_digit()
            || (matches!(chars[i], '+' | '-') && i + 1 < n && chars[i + 1].is_ascii_digit())
        {
            let start = i;
            i += 1;
            while i < n
                && (chars[i].is_ascii_alphanumeric()
                    || matches!(chars[i], '.' | '_' | '-' | ':' | '+'))
            {
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Number);
            continue;
        }
        if chars[i].is_ascii_alphabetic() {
            let start = i;
            while i < n && is_ident_cont(chars[i], false) {
                i += 1;
            }
            let w = chars_to_string(&chars[start..i]);
            if matches!(w.as_str(), "true" | "false") {
                push_span(&mut out, start, i - start, TokenKind::Keyword);
            }
            continue;
        }
        i += 1;
    }
    out
}
