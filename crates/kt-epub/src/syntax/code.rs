use super::{
    HighlightSpan, HighlightState, SyntaxLang, TokenKind,
    builtins::{is_builtin_type, is_shell_builtin},
    chars_to_string,
    code_literals::{
        continue_multiline_string, is_pascal_case, scan_number, scan_string_or_char_literal,
    },
    is_ident_cont, is_ident_start,
    keywords::is_keyword,
    push_span, slice_starts_with,
};

pub(super) fn highlight_code(
    chars: &[char],
    lang: SyntaxLang,
    state: &mut HighlightState,
) -> Vec<HighlightSpan> {
    let n = chars.len();
    let mut out = Vec::new();
    let mut i = 0usize;
    let allow_dollar = matches!(lang, SyntaxLang::JavaScript | SyntaxLang::TypeScript);
    let nested_block_comments = lang == SyntaxLang::Rust;
    let has_c_comments = matches!(
        lang,
        SyntaxLang::Rust
            | SyntaxLang::JavaScript
            | SyntaxLang::TypeScript
            | SyntaxLang::C
            | SyntaxLang::Cpp
            | SyntaxLang::Go
            | SyntaxLang::Java
    );
    let has_hash_comments = matches!(lang, SyntaxLang::Python | SyntaxLang::Shell);
    let has_sql_comments = lang == SyntaxLang::Sql;

    let mut expect_fn_name = false;
    let mut at_line_start = true;

    while i < n {
        // 1. Continue multi-line block comment
        if state.block_comment_depth > 0 {
            let start = i;
            while i < n && state.block_comment_depth > 0 {
                if nested_block_comments && slice_starts_with(chars, i, &['/', '*']) {
                    state.block_comment_depth += 1;
                    i += 2;
                } else if slice_starts_with(chars, i, &['*', '/']) {
                    state.block_comment_depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            push_span(&mut out, start, i - start, TokenKind::Comment);
            continue;
        }

        // 2. Continue multi-line string
        if let Some(ms) = state.multiline_string {
            let start = i;
            i = continue_multiline_string(chars, i, lang, ms, state);
            push_span(&mut out, start, i - start, TokenKind::StringLit);
            continue;
        }

        let ch = chars[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }

        // 3. Comments
        if has_c_comments && slice_starts_with(chars, i, &['/', '/']) {
            push_span(&mut out, i, n - i, TokenKind::Comment);
            break;
        }
        if (has_c_comments || has_sql_comments) && slice_starts_with(chars, i, &['/', '*']) {
            let start = i;
            i += 2;
            state.block_comment_depth = 1;
            while i < n && state.block_comment_depth > 0 {
                if nested_block_comments && slice_starts_with(chars, i, &['/', '*']) {
                    state.block_comment_depth += 1;
                    i += 2;
                } else if slice_starts_with(chars, i, &['*', '/']) {
                    state.block_comment_depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            push_span(&mut out, start, i - start, TokenKind::Comment);
            continue;
        }
        if has_sql_comments && slice_starts_with(chars, i, &['-', '-']) {
            push_span(&mut out, i, n - i, TokenKind::Comment);
            break;
        }
        if has_hash_comments && ch == '#' {
            let kind = if lang == SyntaxLang::Shell
                && i == 0
                && slice_starts_with(chars, 0, &['#', '!'])
            {
                TokenKind::Macro
            } else {
                TokenKind::Comment
            };
            push_span(&mut out, i, n - i, kind);
            break;
        }

        // 4. C/C++ preprocessor directives (#include, #define, etc.)
        if matches!(lang, SyntaxLang::C | SyntaxLang::Cpp) && at_line_start && ch == '#' {
            let start = i;
            i += 1;
            while i < n && chars[i].is_whitespace() {
                i += 1;
            }
            let kw_start = i;
            while i < n && chars[i].is_ascii_alphabetic() {
                i += 1;
            }
            let dir_name = chars_to_string(&chars[kw_start..i]);
            push_span(&mut out, start, i - start, TokenKind::Macro);
            at_line_start = false;
            if dir_name == "include" {
                while i < n && chars[i].is_whitespace() {
                    i += 1;
                }
                if i < n && (chars[i] == '<' || chars[i] == '"') {
                    let close = if chars[i] == '<' { '>' } else { '"' };
                    let s_start = i;
                    i += 1;
                    while i < n && chars[i] != close {
                        i += 1;
                    }
                    if i < n {
                        i += 1;
                    }
                    push_span(&mut out, s_start, i - s_start, TokenKind::StringLit);
                }
            }
            continue;
        }

        // 5. Rust attributes `#[...]` / `#![...]`
        if lang == SyntaxLang::Rust
            && (slice_starts_with(chars, i, &['#', '['])
                || slice_starts_with(chars, i, &['#', '!', '[']))
        {
            let start = i;
            i += if chars[i + 1] == '!' { 3 } else { 2 };
            while i < n && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '_' | ':')) {
                i += 1;
            }
            if i < n && chars[i] == ']' {
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Macro);
            at_line_start = false;
            continue;
        }

        // 6. Decorators / Annotations (`@property`, `@Override`)
        if matches!(
            lang,
            SyntaxLang::Python | SyntaxLang::Java | SyntaxLang::TypeScript | SyntaxLang::JavaScript
        ) && ch == '@'
            && i + 1 < n
            && is_ident_start(chars[i + 1], false)
        {
            let start = i;
            i += 1;
            while i < n && (is_ident_cont(chars[i], false) || chars[i] == '.') {
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Macro);
            at_line_start = false;
            continue;
        }

        // 7. Shell variables (`$VAR`, `${VAR}`, `$1`)
        if lang == SyntaxLang::Shell && ch == '$' {
            let start = i;
            i += 1;
            if i < n && chars[i] == '{' {
                i += 1;
                while i < n && chars[i] != '}' {
                    i += 1;
                }
                if i < n {
                    i += 1;
                }
            } else if i < n && (is_ident_start(chars[i], false) || chars[i].is_ascii_digit()) {
                while i < n && is_ident_cont(chars[i], false) {
                    i += 1;
                }
            } else if i < n && matches!(chars[i], '?' | '@' | '*' | '#' | '$' | '!') {
                i += 1;
            }
            if i > start + 1 {
                push_span(&mut out, start, i - start, TokenKind::Property);
                at_line_start = false;
                continue;
            }
        }

        at_line_start = false;

        // 8-14. Strings, char literals, Rust raw strings, lifetimes
        if let Some((next_i, kind)) = scan_string_or_char_literal(chars, i, lang, state) {
            push_span(&mut out, i, next_i - i, kind);
            i = next_i;
            expect_fn_name = false;
            continue;
        }

        // 15. Numbers (hex, binary, octal, floats with `_` separators & type suffixes)
        if ch.is_ascii_digit() {
            let next_i = scan_number(chars, i);
            push_span(&mut out, i, next_i - i, TokenKind::Number);
            i = next_i;
            expect_fn_name = false;
            continue;
        }

        // 16. Identifiers, keywords, types, functions, macros
        if is_ident_start(ch, allow_dollar) {
            let start = i;
            i += 1;
            while i < n && is_ident_cont(chars[i], allow_dollar) {
                i += 1;
            }
            let word = chars_to_string(&chars[start..i]);

            // Rust macro invocation `foo!` (not `!=`)
            if lang == SyntaxLang::Rust
                && i < n
                && chars[i] == '!'
                && chars.get(i + 1) != Some(&'=')
            {
                i += 1;
                push_span(&mut out, start, i - start, TokenKind::Macro);
                expect_fn_name = false;
                continue;
            }

            let kind = if is_keyword(lang, &word) {
                expect_fn_name = matches!(
                    (lang, word.as_str()),
                    (SyntaxLang::Rust, "fn")
                        | (SyntaxLang::Python, "def")
                        | (SyntaxLang::Go, "func")
                        | (SyntaxLang::JavaScript | SyntaxLang::TypeScript, "function")
                        | (SyntaxLang::Shell, "function")
                );
                TokenKind::Keyword
            } else if expect_fn_name {
                expect_fn_name = false;
                TokenKind::Function
            } else if is_builtin_type(lang, &word) {
                TokenKind::Type
            } else if lang == SyntaxLang::Shell && is_shell_builtin(&word) {
                TokenKind::Function
            } else {
                let mut peek = i;
                while peek < n && chars[peek].is_whitespace() {
                    peek += 1;
                }
                if peek < n && chars[peek] == '(' {
                    TokenKind::Function
                } else if is_pascal_case(&word) {
                    TokenKind::Type
                } else {
                    TokenKind::Plain
                }
            };
            push_span(&mut out, start, i - start, kind);
            continue;
        }

        // 17. Operators & punctuation
        expect_fn_name = false;
        if matches!(
            ch,
            '+' | '-' | '*' | '/' | '%' | '=' | '<' | '>' | '!' | '&' | '|' | '^' | '~' | '?'
        ) {
            push_span(&mut out, i, 1, TokenKind::Operator);
            i += 1;
            continue;
        }
        if matches!(
            ch,
            '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | ':' | '.'
        ) {
            push_span(&mut out, i, 1, TokenKind::Punctuation);
            i += 1;
            continue;
        }

        push_span(&mut out, i, 1, TokenKind::Plain);
        i += 1;
    }

    out
}
