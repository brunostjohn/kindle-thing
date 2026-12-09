use super::{
    HighlightState, MultilineString, SyntaxLang, TokenKind, chars_to_string, is_ident_cont,
    is_ident_start, slice_starts_with,
};

pub(super) fn continue_multiline_string(
    chars: &[char],
    mut i: usize,
    lang: SyntaxLang,
    ms: MultilineString,
    state: &mut HighlightState,
) -> usize {
    let n = chars.len();
    match ms {
        MultilineString::TripleDouble => {
            while i < n {
                if chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if slice_starts_with(chars, i, &['"', '"', '"']) {
                    i += 3;
                    state.multiline_string = None;
                    break;
                }
                i += 1;
            }
        }
        MultilineString::TripleSingle => {
            while i < n {
                if chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if slice_starts_with(chars, i, &['\'', '\'', '\'']) {
                    i += 3;
                    state.multiline_string = None;
                    break;
                }
                i += 1;
            }
        }
        MultilineString::Backtick => {
            while i < n {
                if lang != SyntaxLang::Go && chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if chars[i] == '`' {
                    i += 1;
                    state.multiline_string = None;
                    break;
                }
                i += 1;
            }
        }
        MultilineString::RustRaw { hashes } => {
            while i < n {
                if chars[i] == '"'
                    && i + hashes < n
                    && chars[i + 1..=i + hashes].iter().all(|&c| c == '#')
                {
                    i += 1 + hashes;
                    state.multiline_string = None;
                    break;
                }
                i += 1;
            }
        }
    }
    i
}

pub(super) fn scan_string_or_char_literal(
    chars: &[char],
    mut i: usize,
    lang: SyntaxLang,
    state: &mut HighlightState,
) -> Option<(usize, TokenKind)> {
    let n = chars.len();
    let ch = chars[i];

    // 8. Rust raw strings `r#"..."#`, `br#"..."#`, `cr#"..."#`
    if lang == SyntaxLang::Rust
        && let Some((prefix_len, hashes)) = match_rust_raw_string(chars, i)
    {
        i += prefix_len;
        state.multiline_string = Some(MultilineString::RustRaw { hashes });
        while i < n {
            if chars[i] == '"'
                && i + hashes < n
                && chars[i + 1..=i + hashes].iter().all(|&c| c == '#')
            {
                i += 1 + hashes;
                state.multiline_string = None;
                break;
            }
            i += 1;
        }
        return Some((i, TokenKind::StringLit));
    }

    // 9. Python prefixed strings (`f"..."`, `r"""..."""`, `b'...'`)
    if lang == SyntaxLang::Python
        && let Some(prefix_len) = match_python_string_prefix(chars, i)
    {
        i += prefix_len;
        let q = chars[i];
        if slice_starts_with(chars, i, &[q, q, q]) {
            let ms = if q == '"' {
                MultilineString::TripleDouble
            } else {
                MultilineString::TripleSingle
            };
            i += 3;
            state.multiline_string = Some(ms);
            while i < n {
                if chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if slice_starts_with(chars, i, &[q, q, q]) {
                    i += 3;
                    state.multiline_string = None;
                    break;
                }
                i += 1;
            }
        } else {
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
        }
        return Some((i, TokenKind::StringLit));
    }

    // 10. Rust byte/c-string literal `b"..."`, `c"..."`, `b'...'`
    if lang == SyntaxLang::Rust
        && matches!(ch, 'b' | 'c')
        && i + 1 < n
        && (chars[i + 1] == '"' || (ch == 'b' && chars[i + 1] == '\''))
    {
        let q = chars[i + 1];
        i += 2;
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
        return Some((i, TokenKind::StringLit));
    }

    // 11. Triple-quoted Python strings (`"""`, `'''`)
    if lang == SyntaxLang::Python
        && (slice_starts_with(chars, i, &['"', '"', '"'])
            || slice_starts_with(chars, i, &['\'', '\'', '\'']))
    {
        let q = ch;
        let ms = if q == '"' {
            MultilineString::TripleDouble
        } else {
            MultilineString::TripleSingle
        };
        i += 3;
        state.multiline_string = Some(ms);
        while i < n {
            if chars[i] == '\\' && i + 1 < n {
                i += 2;
                continue;
            }
            if slice_starts_with(chars, i, &[q, q, q]) {
                i += 3;
                state.multiline_string = None;
                break;
            }
            i += 1;
        }
        return Some((i, TokenKind::StringLit));
    }

    // 12. Backtick strings (JS/TS/Go/Shell)
    if ch == '`'
        && matches!(
            lang,
            SyntaxLang::JavaScript | SyntaxLang::TypeScript | SyntaxLang::Go | SyntaxLang::Shell
        )
    {
        i += 1;
        let multiline = matches!(
            lang,
            SyntaxLang::JavaScript | SyntaxLang::TypeScript | SyntaxLang::Go
        );
        if multiline {
            state.multiline_string = Some(MultilineString::Backtick);
        }
        while i < n {
            if lang != SyntaxLang::Go && chars[i] == '\\' && i + 1 < n {
                i += 2;
                continue;
            }
            if chars[i] == '`' {
                i += 1;
                state.multiline_string = None;
                break;
            }
            i += 1;
        }
        return Some((i, TokenKind::StringLit));
    }

    // 13. Double-quoted string
    if ch == '"' {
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
        return Some((i, TokenKind::StringLit));
    }

    // 14. Single-quoted string / char literal / Rust lifetime
    if ch == '\'' {
        if lang == SyntaxLang::Rust {
            if let Some(end) = match_rust_char_literal(chars, i) {
                return Some((end, TokenKind::StringLit));
            }
            if i + 1 < n && is_ident_start(chars[i + 1], false) {
                i += 1;
                while i < n && is_ident_cont(chars[i], false) {
                    i += 1;
                }
                return Some((i, TokenKind::Type));
            }
        } else {
            i += 1;
            while i < n {
                if lang == SyntaxLang::Sql {
                    if chars[i] == '\'' {
                        if i + 1 < n && chars[i + 1] == '\'' {
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    i += 1;
                    continue;
                }
                if lang != SyntaxLang::Shell && chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if chars[i] == '\'' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            return Some((i, TokenKind::StringLit));
        }
    }

    None
}

pub(super) fn scan_number(chars: &[char], mut i: usize) -> usize {
    let n = chars.len();
    let ch = chars[i];
    if ch == '0' && i + 1 < n && matches!(chars[i + 1], 'x' | 'X' | 'b' | 'B' | 'o' | 'O') {
        i += 2;
        while i < n && (chars[i].is_ascii_hexdigit() || chars[i] == '_') {
            i += 1;
        }
    } else {
        i += 1;
        while i < n && (chars[i].is_ascii_digit() || chars[i] == '_') {
            i += 1;
        }
        if i + 1 < n && chars[i] == '.' && chars[i + 1].is_ascii_digit() {
            i += 1;
            while i < n && (chars[i].is_ascii_digit() || chars[i] == '_') {
                i += 1;
            }
        }
        if i < n && matches!(chars[i], 'e' | 'E') {
            let mut j = i + 1;
            if j < n && matches!(chars[j], '+' | '-') {
                j += 1;
            }
            if j < n && chars[j].is_ascii_digit() {
                i = j + 1;
                while i < n && (chars[i].is_ascii_digit() || chars[i] == '_') {
                    i += 1;
                }
            }
        }
    }
    // Optional numeric type suffix (e.g. f64, u32, usize, L, UL, f)
    if i < n && chars[i].is_ascii_alphabetic() {
        let suf_start = i;
        while i < n && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
            i += 1;
        }
        let suf = chars_to_string(&chars[suf_start..i]);
        if !is_number_suffix(&suf) {
            i = suf_start;
        }
    }
    i
}

fn match_rust_raw_string(chars: &[char], i: usize) -> Option<(usize, usize)> {
    let n = chars.len();
    let mut j = i;
    if j < n && matches!(chars[j], 'b' | 'c') {
        j += 1;
    }
    if j >= n || chars[j] != 'r' {
        return None;
    }
    j += 1;
    let mut hashes = 0usize;
    while j < n && chars[j] == '#' {
        hashes += 1;
        j += 1;
    }
    if j < n && chars[j] == '"' {
        Some((j + 1 - i, hashes))
    } else {
        None
    }
}

fn match_rust_char_literal(chars: &[char], i: usize) -> Option<usize> {
    let n = chars.len();
    if i + 2 >= n || chars[i] != '\'' {
        return None;
    }
    if chars[i + 1] == '\\' {
        let mut j = i + 2;
        if j >= n {
            return None;
        }
        if chars[j] == 'u' && j + 1 < n && chars[j + 1] == '{' {
            j += 2;
            while j < n && chars[j] != '}' && j - i <= 12 {
                j += 1;
            }
            if j + 1 < n && chars[j] == '}' && chars[j + 1] == '\'' {
                return Some(j + 2);
            }
            return None;
        }
        if chars[j] == 'x' && j + 3 < n && chars[j + 3] == '\'' {
            return Some(j + 4);
        }
        if j + 1 < n && chars[j + 1] == '\'' {
            return Some(j + 2);
        }
        return None;
    }
    if chars[i + 1] != '\'' && chars[i + 2] == '\'' {
        return Some(i + 3);
    }
    None
}

fn match_python_string_prefix(chars: &[char], i: usize) -> Option<usize> {
    let n = chars.len();
    if i + 1 < n
        && matches!(chars[i], 'f' | 'F' | 'r' | 'R' | 'b' | 'B' | 'u' | 'U')
        && matches!(chars[i + 1], '"' | '\'')
    {
        return Some(1);
    }
    if i + 2 < n
        && matches!(chars[i], 'f' | 'F' | 'r' | 'R' | 'b' | 'B')
        && matches!(chars[i + 1], 'f' | 'F' | 'r' | 'R' | 'b' | 'B')
        && !chars[i].eq_ignore_ascii_case(&chars[i + 1])
        && matches!(chars[i + 2], '"' | '\'')
    {
        return Some(2);
    }
    None
}

fn is_number_suffix(s: &str) -> bool {
    matches!(
        s,
        "i8" | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "f32"
            | "f64"
            | "u"
            | "U"
            | "l"
            | "L"
            | "ul"
            | "UL"
            | "ll"
            | "LL"
            | "ull"
            | "ULL"
            | "f"
            | "F"
            | "d"
            | "D"
            | "n"
            | "j"
            | "J"
    )
}

pub(super) fn is_pascal_case(word: &str) -> bool {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_uppercase() && chars.any(|c| c.is_ascii_lowercase())
}
