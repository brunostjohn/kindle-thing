use super::{HighlightSpan, HighlightState, TokenKind, push_span, slice_starts_with};

pub(super) fn highlight_diff(chars: &[char]) -> Vec<HighlightSpan> {
    let n = chars.len();
    if n == 0 {
        return Vec::new();
    }
    if slice_starts_with(chars, 0, &['+', '+', '+', ' '])
        || slice_starts_with(chars, 0, &['-', '-', '-', ' '])
        || slice_starts_with(chars, 0, &['d', 'i', 'f', 'f', ' '])
        || slice_starts_with(chars, 0, &['i', 'n', 'd', 'e', 'x', ' '])
    {
        return vec![HighlightSpan {
            start: 0,
            len: n,
            kind: TokenKind::Function,
        }];
    }
    if slice_starts_with(chars, 0, &['@', '@']) {
        let mut end_hunk = 2;
        while end_hunk + 1 < n {
            if chars[end_hunk] == '@' && chars[end_hunk + 1] == '@' {
                end_hunk += 2;
                break;
            }
            end_hunk += 1;
        }
        let mut out = vec![HighlightSpan {
            start: 0,
            len: end_hunk.min(n),
            kind: TokenKind::Keyword,
        }];
        if end_hunk < n {
            out.push(HighlightSpan {
                start: end_hunk,
                len: n - end_hunk,
                kind: TokenKind::Comment,
            });
        }
        return out;
    }
    if chars[0] == '+' {
        return vec![HighlightSpan {
            start: 0,
            len: n,
            kind: TokenKind::StringLit,
        }];
    }
    if chars[0] == '-' {
        return vec![HighlightSpan {
            start: 0,
            len: n,
            kind: TokenKind::Macro,
        }];
    }
    Vec::new()
}

pub(super) fn highlight_html_xml(chars: &[char], state: &mut HighlightState) -> Vec<HighlightSpan> {
    let n = chars.len();
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < n {
        if state.in_html_comment {
            let start = i;
            while i < n {
                if slice_starts_with(chars, i, &['-', '-', '>']) {
                    i += 3;
                    state.in_html_comment = false;
                    break;
                }
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Comment);
            continue;
        }

        if slice_starts_with(chars, i, &['<', '!', '-', '-']) {
            let start = i;
            i += 4;
            state.in_html_comment = true;
            while i < n {
                if slice_starts_with(chars, i, &['-', '-', '>']) {
                    i += 3;
                    state.in_html_comment = false;
                    break;
                }
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Comment);
            continue;
        }

        if slice_starts_with(chars, i, &['<', '!']) || slice_starts_with(chars, i, &['<', '?']) {
            let start = i;
            i += 2;
            while i < n && chars[i] != '>' {
                i += 1;
            }
            if i < n {
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Macro);
            continue;
        }

        if chars[i] == '<' {
            let open_start = i;
            i += 1;
            if i < n && chars[i] == '/' {
                i += 1;
            }
            push_span(&mut out, open_start, i - open_start, TokenKind::Punctuation);
            // Tag name
            let name_start = i;
            while i < n
                && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], ':' | '-' | '_' | '.'))
            {
                i += 1;
            }
            push_span(&mut out, name_start, i - name_start, TokenKind::Keyword);
            // Attributes until '>'
            while i < n {
                if chars[i] == '>' {
                    push_span(&mut out, i, 1, TokenKind::Punctuation);
                    i += 1;
                    break;
                }
                if slice_starts_with(chars, i, &['/', '>']) {
                    push_span(&mut out, i, 2, TokenKind::Punctuation);
                    i += 2;
                    break;
                }
                if chars[i].is_whitespace() {
                    i += 1;
                    continue;
                }
                if chars[i] == '=' {
                    push_span(&mut out, i, 1, TokenKind::Punctuation);
                    i += 1;
                    continue;
                }
                if chars[i] == '"' || chars[i] == '\'' {
                    let q = chars[i];
                    let s_start = i;
                    i += 1;
                    while i < n && chars[i] != q {
                        i += 1;
                    }
                    if i < n {
                        i += 1;
                    }
                    push_span(&mut out, s_start, i - s_start, TokenKind::StringLit);
                    continue;
                }
                if chars[i].is_ascii_alphabetic() || chars[i] == '_' {
                    let a_start = i;
                    while i < n
                        && (chars[i].is_ascii_alphanumeric()
                            || matches!(chars[i], ':' | '-' | '_' | '.'))
                    {
                        i += 1;
                    }
                    push_span(&mut out, a_start, i - a_start, TokenKind::Property);
                    continue;
                }
                i += 1;
            }
            continue;
        }

        if chars[i] == '&' {
            let e_start = i;
            let mut j = i + 1;
            while j < n
                && j - e_start <= 12
                && (chars[j].is_ascii_alphanumeric() || chars[j] == '#')
            {
                j += 1;
            }
            if j < n && chars[j] == ';' && j > e_start + 1 {
                push_span(&mut out, e_start, j + 1 - e_start, TokenKind::Macro);
                i = j + 1;
                continue;
            }
        }

        i += 1;
    }
    out
}

pub(super) fn highlight_css(chars: &[char], state: &mut HighlightState) -> Vec<HighlightSpan> {
    let n = chars.len();
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < n {
        if state.block_comment_depth > 0 {
            let start = i;
            while i < n {
                if slice_starts_with(chars, i, &['*', '/']) {
                    i += 2;
                    state.block_comment_depth = 0;
                    break;
                }
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Comment);
            continue;
        }
        if slice_starts_with(chars, i, &['/', '*']) {
            let start = i;
            i += 2;
            state.block_comment_depth = 1;
            while i < n {
                if slice_starts_with(chars, i, &['*', '/']) {
                    i += 2;
                    state.block_comment_depth = 0;
                    break;
                }
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Comment);
            continue;
        }
        if chars[i] == '"' || chars[i] == '\'' {
            let q = chars[i];
            let start = i;
            i += 1;
            while i < n {
                if chars[i] == '\\' && i + 1 < n {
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
        if chars[i] == '@' {
            let start = i;
            i += 1;
            while i < n && (chars[i].is_ascii_alphanumeric() || chars[i] == '-') {
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Macro);
            continue;
        }
        if chars[i] == '!' {
            let start = i;
            i += 1;
            while i < n && chars[i].is_ascii_alphabetic() {
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Keyword);
            continue;
        }
        if chars[i] == '#' && i + 1 < n && chars[i + 1].is_ascii_hexdigit() {
            let start = i;
            i += 1;
            let mut hex_only = true;
            while i < n && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '-' | '_')) {
                if !chars[i].is_ascii_hexdigit() {
                    hex_only = false;
                }
                i += 1;
            }
            let len = i - start;
            let kind = if hex_only && matches!(len - 1, 3 | 4 | 6 | 8) {
                TokenKind::Number
            } else {
                TokenKind::Function
            };
            push_span(&mut out, start, len, kind);
            continue;
        }
        if chars[i].is_ascii_digit()
            || (chars[i] == '.' && i + 1 < n && chars[i + 1].is_ascii_digit())
        {
            let start = i;
            i += 1;
            while i < n && (chars[i].is_ascii_digit() || chars[i] == '.') {
                i += 1;
            }
            while i < n && (chars[i].is_ascii_alphabetic() || chars[i] == '%') {
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Number);
            continue;
        }
        if chars[i] == '.'
            && i + 1 < n
            && (chars[i + 1].is_ascii_alphabetic() || chars[i + 1] == '_')
        {
            let start = i;
            i += 1;
            while i < n && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '-' | '_')) {
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Type);
            continue;
        }
        if chars[i].is_ascii_alphabetic() || chars[i] == '-' || chars[i] == '_' {
            let start = i;
            while i < n && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '-' | '_')) {
                i += 1;
            }
            let mut peek = i;
            while peek < n && chars[peek].is_whitespace() {
                peek += 1;
            }
            if peek < n && chars[peek] == ':' && !(peek + 1 < n && chars[peek + 1] == ':') {
                push_span(&mut out, start, i - start, TokenKind::Property);
            } else if peek < n && chars[peek] == '(' {
                push_span(&mut out, start, i - start, TokenKind::Function);
            }
            continue;
        }
        i += 1;
    }
    out
}
