use crate::engine::doc_formats::{
    MAX_EMBEDDED_IMAGE_BYTES, MAX_EMBEDDED_IMAGES, NormalizedBook, NormalizedChapter,
    NormalizedFootnote, NormalizedImage, decode_data_image_uri, decode_text_bytes,
    safe_read_local_asset, sniff_image_mime_and_ext, win1252_byte_to_char, xml_escape,
};
use anyhow::{Context, Result};
use html5ever::{ParseOpts, parse_document, tendril::TendrilSink as _};
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use std::{collections::HashMap, fs, io::Cursor, path::Path};

// ============================================================================
// Pure-Rust LaTeX Math -> Presentation MathML Converter (shared with doc_tech)
// ============================================================================

/// Convert common LaTeX math syntax (`\frac`, `\sqrt`, `^`, `_`, Greek letters, operators)
/// into valid Presentation MathML so our native KVG math renderer draws crisp vector equations.
pub(crate) fn latex_math_to_mathml(expr: &str, display_block: bool) -> String {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let inner = convert_math_seq(trimmed);
    let disp = if display_block { "block" } else { "inline" };
    format!(
        "<math xmlns=\"http://www.w3.org/1998/Math/MathML\" display=\"{disp}\"><mrow>{inner}</mrow></math>"
    )
}

fn read_braced_group(s: &str, start: usize) -> Option<(String, usize)> {
    let bytes = s.as_bytes();
    let mut i = start;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() {
        return None;
    }
    if bytes[i] == b'{' {
        let mut depth = 1usize;
        let content_start = i + 1;
        i += 1;
        while i < bytes.len() && depth > 0 {
            match bytes[i] {
                b'\\' if i + 1 < bytes.len() => i += 2,
                b'{' => {
                    depth += 1;
                    i += 1;
                }
                b'}' => {
                    depth -= 1;
                    i += 1;
                }
                _ => i += 1,
            }
        }
        let end = if depth == 0 { i - 1 } else { i };
        Some((s[content_start..end].to_owned(), i))
    } else if bytes[i] == b'\\' {
        let cmd_start = i;
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        if i == cmd_start + 1 && i < bytes.len() {
            i += 1;
        }
        Some((s[cmd_start..i].to_owned(), i))
    } else {
        let ch = s[i..].chars().next()?;
        Some((ch.to_string(), i + ch.len_utf8()))
    }
}

fn latex_symbol_to_mathml(cmd: &str) -> Option<(&'static str, &'static str)> {
    match cmd {
        "alpha" => Some(("mi", "\u{03B1}")),
        "beta" => Some(("mi", "\u{03B2}")),
        "gamma" => Some(("mi", "\u{03B3}")),
        "delta" => Some(("mi", "\u{03B4}")),
        "epsilon" | "varepsilon" => Some(("mi", "\u{03B5}")),
        "zeta" => Some(("mi", "\u{03B6}")),
        "eta" => Some(("mi", "\u{03B7}")),
        "theta" | "vartheta" => Some(("mi", "\u{03B8}")),
        "iota" => Some(("mi", "\u{03B9}")),
        "kappa" => Some(("mi", "\u{03BA}")),
        "lambda" => Some(("mi", "\u{03BB}")),
        "mu" => Some(("mi", "\u{03BC}")),
        "nu" => Some(("mi", "\u{03BD}")),
        "xi" => Some(("mi", "\u{03BE}")),
        "pi" => Some(("mi", "\u{03C0}")),
        "rho" | "varrho" => Some(("mi", "\u{03C1}")),
        "sigma" | "varsigma" => Some(("mi", "\u{03C3}")),
        "tau" => Some(("mi", "\u{03C4}")),
        "upsilon" => Some(("mi", "\u{03C5}")),
        "phi" | "varphi" => Some(("mi", "\u{03C6}")),
        "chi" => Some(("mi", "\u{03C7}")),
        "psi" => Some(("mi", "\u{03C8}")),
        "omega" => Some(("mi", "\u{03C9}")),
        "Gamma" => Some(("mi", "\u{0393}")),
        "Delta" => Some(("mi", "\u{0394}")),
        "Theta" => Some(("mi", "\u{0398}")),
        "Lambda" => Some(("mi", "\u{039B}")),
        "Xi" => Some(("mi", "\u{039E}")),
        "Pi" => Some(("mi", "\u{03A0}")),
        "Sigma" => Some(("mi", "\u{03A3}")),
        "Upsilon" => Some(("mi", "\u{03A5}")),
        "Phi" => Some(("mi", "\u{03A6}")),
        "Psi" => Some(("mi", "\u{03A8}")),
        "Omega" => Some(("mi", "\u{03A9}")),
        "infty" => Some(("mi", "\u{221E}")),
        "hbar" => Some(("mi", "\u{210F}")),
        "ell" => Some(("mi", "\u{2113}")),
        "Re" => Some(("mi", "\u{211C}")),
        "Im" => Some(("mi", "\u{2111}")),
        "partial" => Some(("mo", "\u{2202}")),
        "nabla" => Some(("mo", "\u{2207}")),
        "sum" => Some(("mo", "\u{2211}")),
        "prod" => Some(("mo", "\u{220F}")),
        "int" => Some(("mo", "\u{222B}")),
        "oint" => Some(("mo", "\u{222E}")),
        "pm" => Some(("mo", "\u{00B1}")),
        "mp" => Some(("mo", "\u{2213}")),
        "times" => Some(("mo", "\u{00D7}")),
        "cdot" => Some(("mo", "\u{22C5}")),
        "div" => Some(("mo", "\u{00F7}")),
        "circ" | "degree" => Some(("mo", "\u{00B0}")),
        "le" | "leq" => Some(("mo", "\u{2264}")),
        "ge" | "geq" => Some(("mo", "\u{2265}")),
        "ne" | "neq" => Some(("mo", "\u{2260}")),
        "approx" => Some(("mo", "\u{2248}")),
        "equiv" => Some(("mo", "\u{2261}")),
        "sim" => Some(("mo", "\u{223C}")),
        "propto" => Some(("mo", "\u{221D}")),
        "perp" => Some(("mo", "\u{22A5}")),
        "parallel" => Some(("mo", "\u{2225}")),
        "angle" => Some(("mo", "\u{2220}")),
        "langle" => Some(("mo", "\u{27E8}")),
        "rangle" => Some(("mo", "\u{27E9}")),
        "lfloor" => Some(("mo", "\u{230A}")),
        "rfloor" => Some(("mo", "\u{230B}")),
        "lceil" => Some(("mo", "\u{2308}")),
        "rceil" => Some(("mo", "\u{2309}")),
        "mid" => Some(("mo", "\u{2223}")),
        "to" | "rightarrow" => Some(("mo", "\u{2192}")),
        "leftarrow" => Some(("mo", "\u{2190}")),
        "Rightarrow" | "implies" => Some(("mo", "\u{21D2}")),
        "iff" | "Leftrightarrow" => Some(("mo", "\u{21D4}")),
        "forall" => Some(("mo", "\u{2200}")),
        "exists" => Some(("mo", "\u{2203}")),
        "in" => Some(("mo", "\u{2208}")),
        "notin" => Some(("mo", "\u{2209}")),
        "subset" => Some(("mo", "\u{2282}")),
        "subseteq" => Some(("mo", "\u{2286}")),
        "cup" => Some(("mo", "\u{222A}")),
        "cap" => Some(("mo", "\u{2229}")),
        "emptyset" | "varnothing" => Some(("mi", "\u{2205}")),
        "ldots" | "cdots" | "dots" => Some(("mo", "\u{2026}")),
        // Standard upright math function names (multi-char <mi> renders upright per MathML spec)
        "log" => Some(("mi", "log")),
        "ln" => Some(("mi", "ln")),
        "exp" => Some(("mi", "exp")),
        "sin" => Some(("mi", "sin")),
        "cos" => Some(("mi", "cos")),
        "tan" => Some(("mi", "tan")),
        "sec" => Some(("mi", "sec")),
        "csc" => Some(("mi", "csc")),
        "cot" => Some(("mi", "cot")),
        "sinh" => Some(("mi", "sinh")),
        "cosh" => Some(("mi", "cosh")),
        "tanh" => Some(("mi", "tanh")),
        "arcsin" => Some(("mi", "arcsin")),
        "arccos" => Some(("mi", "arccos")),
        "arctan" => Some(("mi", "arctan")),
        "lim" => Some(("mi", "lim")),
        "max" => Some(("mi", "max")),
        "min" => Some(("mi", "min")),
        "sup" => Some(("mi", "sup")),
        "inf" => Some(("mi", "inf")),
        "det" => Some(("mi", "det")),
        "arg" => Some(("mi", "arg")),
        "deg" => Some(("mi", "deg")),
        "gcd" => Some(("mi", "gcd")),
        "Pr" => Some(("mi", "Pr")),
        _ => None,
    }
}

fn is_big_operator_token(token: &str) -> bool {
    matches!(
        token,
        "<mo>\u{2211}</mo>"
            | "<mo>\u{220F}</mo>"
            | "<mo>\u{222B}</mo>"
            | "<mo>\u{222E}</mo>"
            | "<mi>lim</mi>"
            | "<mi>max</mi>"
            | "<mi>min</mi>"
            | "<mi>sup</mi>"
            | "<mi>inf</mi>"
    )
}

fn convert_math_seq(s: &str) -> String {
    let mut tokens: Vec<String> = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'^' || b == b'_' {
            let is_sup = b == b'^';
            let base = tokens.pop().unwrap_or_else(|| "<mrow/>".into());
            if let Some((first_arg, next1)) = read_braced_group(s, i + 1) {
                let mut peek = next1;
                while peek < bytes.len() && bytes[peek].is_ascii_whitespace() {
                    peek += 1;
                }
                let opposite = if is_sup { b'_' } else { b'^' };
                if bytes.get(peek) == Some(&opposite)
                    && let Some((second_arg, next2)) = read_braced_group(s, peek + 1)
                {
                    let (sub_arg, sup_arg) = if is_sup {
                        (second_arg, first_arg)
                    } else {
                        (first_arg, second_arg)
                    };
                    let sub_ml = format!("<mrow>{}</mrow>", convert_math_seq(&sub_arg));
                    let sup_ml = format!("<mrow>{}</mrow>", convert_math_seq(&sup_arg));
                    let tag = if is_big_operator_token(&base) {
                        "munderover"
                    } else {
                        "msubsup"
                    };
                    tokens.push(format!("<{tag}>{base}{sub_ml}{sup_ml}</{tag}>"));
                    i = next2;
                    continue;
                }
                let script = format!("<mrow>{}</mrow>", convert_math_seq(&first_arg));
                let tag = if is_sup {
                    "msup"
                } else if is_big_operator_token(&base) {
                    "munder"
                } else {
                    "msub"
                };
                tokens.push(format!("<{tag}>{base}{script}</{tag}>"));
                i = next1;
                continue;
            }
            i += 1;
            continue;
        }
        if b == b'{' {
            if let Some((inner, next)) = read_braced_group(s, i) {
                tokens.push(format!("<mrow>{}</mrow>", convert_math_seq(&inner)));
                i = next;
                continue;
            }
            i += 1;
            continue;
        }
        if b == b'&' {
            // Alignment tab inside \begin{align}...\end{align}
            i += 1;
            continue;
        }
        if b == b'\\' {
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            let cmd = if i > start {
                &s[start..i]
            } else if i < bytes.len() {
                let c = &s[i..i + 1];
                i += 1;
                c
            } else {
                ""
            };
            match cmd {
                "frac" | "dfrac" | "tfrac" => {
                    if let Some((num, n1)) = read_braced_group(s, i)
                        && let Some((den, n2)) = read_braced_group(s, n1)
                    {
                        tokens.push(format!(
                            "<mfrac><mrow>{}</mrow><mrow>{}</mrow></mfrac>",
                            convert_math_seq(&num),
                            convert_math_seq(&den)
                        ));
                        i = n2;
                        continue;
                    }
                }
                "sqrt" => {
                    let mut cur = i;
                    while cur < bytes.len() && bytes[cur].is_ascii_whitespace() {
                        cur += 1;
                    }
                    let mut root_idx: Option<&str> = None;
                    if bytes.get(cur) == Some(&b'[') {
                        let idx_start = cur + 1;
                        let mut depth = 1usize;
                        let mut k = idx_start;
                        while k < bytes.len() && depth > 0 {
                            if bytes[k] == b'[' {
                                depth += 1;
                            } else if bytes[k] == b']' {
                                depth -= 1;
                            }
                            k += 1;
                        }
                        if depth == 0 {
                            let idx_str = s[idx_start..k - 1].trim();
                            if !idx_str.is_empty() {
                                root_idx = Some(idx_str);
                            }
                            cur = k;
                        }
                    }
                    if let Some((arg, next)) = read_braced_group(s, cur) {
                        if let Some(n_str) = root_idx {
                            tokens.push(format!(
                                "<mroot><mrow>{}</mrow><mrow>{}</mrow></mroot>",
                                convert_math_seq(&arg),
                                convert_math_seq(n_str)
                            ));
                        } else {
                            tokens.push(format!(
                                "<msqrt><mrow>{}</mrow></msqrt>",
                                convert_math_seq(&arg)
                            ));
                        }
                        i = next;
                        continue;
                    }
                }
                "hat" | "widehat" => {
                    if let Some((arg, next)) = read_braced_group(s, i) {
                        tokens.push(format!(
                            "<mover><mrow>{}</mrow><mo>^</mo></mover>",
                            convert_math_seq(&arg)
                        ));
                        i = next;
                        continue;
                    }
                }
                "bar" | "overline" => {
                    if let Some((arg, next)) = read_braced_group(s, i) {
                        tokens.push(format!(
                            "<mover><mrow>{}</mrow><mo>\u{00AF}</mo></mover>",
                            convert_math_seq(&arg)
                        ));
                        i = next;
                        continue;
                    }
                }
                "vec" => {
                    if let Some((arg, next)) = read_braced_group(s, i) {
                        tokens.push(format!(
                            "<mover><mrow>{}</mrow><mo>\u{2192}</mo></mover>",
                            convert_math_seq(&arg)
                        ));
                        i = next;
                        continue;
                    }
                }
                "tilde" | "widetilde" => {
                    if let Some((arg, next)) = read_braced_group(s, i) {
                        tokens.push(format!(
                            "<mover><mrow>{}</mrow><mo>\u{02DC}</mo></mover>",
                            convert_math_seq(&arg)
                        ));
                        i = next;
                        continue;
                    }
                }
                "dot" => {
                    if let Some((arg, next)) = read_braced_group(s, i) {
                        tokens.push(format!(
                            "<mover><mrow>{}</mrow><mo>\u{02D9}</mo></mover>",
                            convert_math_seq(&arg)
                        ));
                        i = next;
                        continue;
                    }
                }
                "ddot" => {
                    if let Some((arg, next)) = read_braced_group(s, i) {
                        tokens.push(format!(
                            "<mover><mrow>{}</mrow><mo>\u{00A8}</mo></mover>",
                            convert_math_seq(&arg)
                        ));
                        i = next;
                        continue;
                    }
                }
                "underline" => {
                    if let Some((arg, next)) = read_braced_group(s, i) {
                        tokens.push(format!(
                            "<munder><mrow>{}</mrow><mo>_</mo></munder>",
                            convert_math_seq(&arg)
                        ));
                        i = next;
                        continue;
                    }
                }
                "text" | "mathrm" | "operatorname" | "mathbf" | "mathit" => {
                    if let Some((arg, next)) = read_braced_group(s, i) {
                        tokens.push(format!("<mtext>{}</mtext>", xml_escape(&arg)));
                        i = next;
                        continue;
                    }
                }
                "left" | "right" => {
                    let mut cur = i;
                    while cur < bytes.len() && bytes[cur].is_ascii_whitespace() {
                        cur += 1;
                    }
                    if bytes.get(cur) == Some(&b'.') {
                        i = cur + 1;
                    }
                }
                "quad" | "qquad" | "," | ";" | ":" | "!" | " " | "\\" => {}
                "|" => {
                    tokens.push("<mo>\u{2225}</mo>".into());
                }
                "{" | "}" | "%" | "$" | "&" | "_" => {
                    tokens.push(format!("<mo>{}</mo>", xml_escape(cmd)));
                }
                other => {
                    if let Some((tag, glyph)) = latex_symbol_to_mathml(other) {
                        tokens.push(format!("<{tag}>{glyph}</{tag}>"));
                    } else if !other.is_empty() {
                        tokens.push(format!("<mi>{}</mi>", xml_escape(other)));
                    }
                }
            }
            continue;
        }
        if b.is_ascii_digit() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            tokens.push(format!("<mn>{}</mn>", &s[start..i]));
            continue;
        }
        if b.is_ascii_alphabetic() {
            let ch = s[i..].chars().next().unwrap();
            tokens.push(format!("<mi>{ch}</mi>"));
            i += ch.len_utf8();
            continue;
        }
        let ch = s[i..].chars().next().unwrap();
        tokens.push(format!("<mo>{}</mo>", xml_escape(&ch.to_string())));
        i += ch.len_utf8();
    }
    tokens.concat()
}

// ============================================================================
// Pure-Rust Markdown (.md / .markdown) Parser
// ============================================================================

pub fn parse_markdown_file(path: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let raw = fs::read(path).with_context(|| format!("Couldn't read {}", path.display()))?;
    let text = decode_text_bytes(&raw);
    let base_dir = path.parent().unwrap_or(Path::new("."));
    parse_markdown_str(&text, base_dir, fallback_title)
}

pub(crate) fn parse_markdown_str(
    input: &str,
    base_dir: &Path,
    fallback_title: &str,
) -> Result<NormalizedBook> {
    let mut book = NormalizedBook {
        title: fallback_title.to_owned(),
        language: "en".into(),
        ..Default::default()
    };

    let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
    let mut body_text = normalized.as_str();

    // 1. Optional YAML frontmatter
    if let Some(after_start) = body_text.strip_prefix("---\n")
        && let Some(end_idx) = after_start.find("\n---")
    {
        let fm = &after_start[..end_idx];
        for line in fm.lines() {
            let Some((k, v)) = line.split_once(':') else {
                continue;
            };
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().trim_matches('"').trim_matches('\'').trim();
            if val.is_empty() {
                continue;
            }
            match key.as_str() {
                "title" => book.title = val.to_owned(),
                "author" | "authors" => {
                    for part in val.split([',', ';']) {
                        let a = part.trim();
                        if !a.is_empty() && !book.authors.iter().any(|x| x == a) {
                            book.authors.push(a.to_owned());
                        }
                    }
                }
                "lang" | "language" => {
                    book.language = val.to_owned();
                    let l = val.to_ascii_lowercase();
                    book.rtl = l.starts_with("ar") || l.starts_with("he") || l.starts_with("fa");
                }
                "dir" => book.rtl = val.eq_ignore_ascii_case("rtl"),
                "series" => book.series = Some(val.to_owned()),
                "series_index" | "volume" | "book" => {
                    let norm = crate::engine::metadata::normalize_series_index(val);
                    if !norm.is_empty() {
                        book.series_index = Some(norm);
                    }
                }
                "publisher" => book.publisher = Some(val.to_owned()),
                "description" | "summary" => book.description = Some(val.to_owned()),
                "date" => book.issue_date = Some(val.to_owned()),
                "isbn" => book.isbn = Some(val.to_owned()),
                "asin" => book.asin = Some(val.to_owned()),
                "cover" | "cover-image" => {
                    if let Some(href) =
                        register_local_or_data_image(val, base_dir, &mut book.images)
                    {
                        book.cover_href = Some(href);
                    }
                }
                _ => {}
            }
        }
        let rest_start = end_idx + 4;
        body_text = after_start[rest_start..].trim_start_matches('\n');
    }

    // 2. First pass: extract footnote definitions `[^id]: text`
    let raw_lines: Vec<&str> = body_text.lines().collect();
    let mut kept_lines: Vec<&str> = Vec::with_capacity(raw_lines.len());
    let mut fn_defs: HashMap<String, String> = HashMap::new();
    let mut fn_order: Vec<String> = Vec::new();
    let mut idx = 0usize;
    while idx < raw_lines.len() {
        let line = raw_lines[idx];
        if let Some(rest) = line.strip_prefix("[^")
            && let Some((label, after)) = rest.split_once("]:")
            && !label.is_empty()
            && !label.contains(' ')
        {
            let mut body = after.trim().to_owned();
            idx += 1;
            while idx < raw_lines.len()
                && (raw_lines[idx].starts_with("    ") || raw_lines[idx].starts_with('\t'))
            {
                body.push(' ');
                body.push_str(raw_lines[idx].trim());
                idx += 1;
            }
            if !fn_defs.contains_key(label) {
                fn_order.push(label.to_owned());
            }
            fn_defs.insert(label.to_owned(), body);
            continue;
        }
        kept_lines.push(line);
        idx += 1;
    }

    let mut fn_id_map: HashMap<String, String> = HashMap::new();
    for (n, label) in fn_order.iter().enumerate() {
        let clean_id = format!("md_fn_{}", n + 1);
        fn_id_map.insert(label.clone(), clean_id.clone());
    }
    for (n, label) in fn_order.iter().enumerate() {
        if let (Some(clean_id), Some(body)) = (fn_id_map.get(label), fn_defs.get(label)) {
            let rendered = render_md_inline(body, base_dir, &mut book.images, &fn_id_map);
            let num = n + 1;
            book.footnotes.push(NormalizedFootnote {
                id: clean_id.clone(),
                body_xhtml: format!("<p><strong>{num}.</strong> {rendered}</p>"),
            });
        }
    }

    // 3. Second pass: parse blocks and split chapters on `# Heading`
    let mut cur_title = book.title.clone();
    let mut cur_html = String::new();
    let mut chapter_has_lead = false;
    let mut i = 0usize;

    while i < kept_lines.len() {
        let line = kept_lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // Fenced code block (``` or ~~~)
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let fence = if trimmed.starts_with("```") {
                "```"
            } else {
                "~~~"
            };
            let fence_char = fence.as_bytes()[0];
            let fence_len = trimmed.bytes().take_while(|&b| b == fence_char).count();
            let info = trimmed[fence_len..].trim();
            let lang_token = info
                .split(|c: char| c.is_whitespace() || c == ',' || c == '{' || c == ';')
                .next()
                .unwrap_or("")
                .trim_start_matches('.');
            i += 1;
            let mut code = String::new();
            while i < kept_lines.len() && !kept_lines[i].trim_start().starts_with(fence) {
                code.push_str(kept_lines[i]);
                code.push('\n');
                i += 1;
            }
            if i < kept_lines.len() {
                i += 1;
            }
            if !lang_token.is_empty()
                && lang_token
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '#' | '-' | '_'))
            {
                cur_html.push_str(&format!(
                    "<pre><code class=\"language-{}\">{}</code></pre>\n",
                    xml_escape(&lang_token.to_ascii_lowercase()),
                    xml_escape(&code)
                ));
            } else {
                cur_html.push_str(&format!("<pre><code>{}</code></pre>\n", xml_escape(&code)));
            }
            continue;
        }

        // Display math block ($$ ... $$)
        if trimmed.starts_with("$$") {
            let mut math = String::new();
            if let Some(single) = trimmed
                .strip_prefix("$$")
                .and_then(|s| s.strip_suffix("$$"))
                && trimmed.len() > 4
            {
                math.push_str(single);
                i += 1;
            } else {
                math.push_str(trimmed.trim_start_matches("$$"));
                math.push('\n');
                i += 1;
                while i < kept_lines.len() && !kept_lines[i].trim().ends_with("$$") {
                    math.push_str(kept_lines[i]);
                    math.push('\n');
                    i += 1;
                }
                if i < kept_lines.len() {
                    math.push_str(kept_lines[i].trim().trim_end_matches("$$"));
                    i += 1;
                }
            }
            let mml = latex_math_to_mathml(&math, true);
            if !mml.is_empty() {
                cur_html.push_str(&format!("<div>{mml}</div>\n"));
            }
            continue;
        }

        // ATX Headings (#..######)
        if let Some((lvl, heading_text)) = parse_atx_heading(trimmed) {
            let clean_title = strip_md_markup(heading_text);
            if lvl == 1 && !cur_html.trim().is_empty() {
                let href = format!("ch{}.xhtml", book.chapters.len());
                book.chapters.push(NormalizedChapter {
                    title: cur_title.clone(),
                    href,
                    body_xhtml: std::mem::take(&mut cur_html),
                });
                chapter_has_lead = false;
            }
            if lvl == 1 && !clean_title.is_empty() {
                if book.title == fallback_title && book.chapters.is_empty() {
                    book.title = clean_title.clone();
                }
                cur_title = clean_title;
            }
            let inner = render_md_inline(heading_text, base_dir, &mut book.images, &fn_id_map);
            cur_html.push_str(&format!("<h{lvl}>{inner}</h{lvl}>\n"));
            i += 1;
            continue;
        }

        // Setext heading (=== or --- on next line)
        if i + 1 < kept_lines.len() && is_setext_underline(kept_lines[i + 1].trim()) {
            let lvl = if kept_lines[i + 1].trim().starts_with('=') {
                1
            } else {
                2
            };
            let clean_title = strip_md_markup(trimmed);
            if lvl == 1 && !cur_html.trim().is_empty() {
                let href = format!("ch{}.xhtml", book.chapters.len());
                book.chapters.push(NormalizedChapter {
                    title: cur_title.clone(),
                    href,
                    body_xhtml: std::mem::take(&mut cur_html),
                });
                chapter_has_lead = false;
            }
            if lvl == 1 && !clean_title.is_empty() {
                cur_title = clean_title;
            }
            let inner = render_md_inline(trimmed, base_dir, &mut book.images, &fn_id_map);
            cur_html.push_str(&format!("<h{lvl}>{inner}</h{lvl}>\n"));
            i += 2;
            continue;
        }

        // Horizontal rule
        if is_md_hr(trimmed) {
            cur_html.push_str("<hr/>\n");
            i += 1;
            continue;
        }

        // GFM Table
        if trimmed.contains('|')
            && i + 1 < kept_lines.len()
            && is_gfm_table_divider(kept_lines[i + 1].trim())
        {
            let headers = split_gfm_row(trimmed);
            i += 2;
            cur_html.push_str("<table>\n  <thead><tr>");
            for h in &headers {
                cur_html.push_str(&format!(
                    "<th>{}</th>",
                    render_md_inline(h, base_dir, &mut book.images, &fn_id_map)
                ));
            }
            cur_html.push_str("</tr></thead>\n  <tbody>\n");
            while i < kept_lines.len()
                && kept_lines[i].contains('|')
                && !kept_lines[i].trim().is_empty()
            {
                let cells = split_gfm_row(kept_lines[i].trim());
                cur_html.push_str("    <tr>");
                for c in &cells {
                    cur_html.push_str(&format!(
                        "<td>{}</td>",
                        render_md_inline(c, base_dir, &mut book.images, &fn_id_map)
                    ));
                }
                cur_html.push_str("</tr>\n");
                i += 1;
            }
            cur_html.push_str("  </tbody>\n</table>\n");
            continue;
        }

        // Blockquote
        if trimmed.starts_with('>') {
            let mut q_lines = Vec::new();
            while i < kept_lines.len() && kept_lines[i].trim_start().starts_with('>') {
                let s = kept_lines[i]
                    .trim_start()
                    .trim_start_matches('>')
                    .trim_start();
                q_lines.push(s);
                i += 1;
            }
            let joined = q_lines.join(" ");
            let inner = render_md_inline(&joined, base_dir, &mut book.images, &fn_id_map);
            cur_html.push_str(&format!("<blockquote><p>{inner}</p></blockquote>\n"));
            continue;
        }

        // Unordered or Ordered List
        if is_ul_item(trimmed).is_some() || is_ol_item(trimmed).is_some() {
            let ordered = is_ol_item(trimmed).is_some();
            cur_html.push_str(if ordered { "<ol>\n" } else { "<ul>\n" });
            while i < kept_lines.len() {
                let t = kept_lines[i].trim();
                let item_text = if ordered {
                    is_ol_item(t)
                } else {
                    is_ul_item(t)
                };
                let Some(first) = item_text else {
                    break;
                };
                let inner = render_md_inline(first, base_dir, &mut book.images, &fn_id_map);
                cur_html.push_str(&format!("  <li>{inner}</li>\n"));
                i += 1;
            }
            cur_html.push_str(if ordered { "</ol>\n" } else { "</ul>\n" });
            continue;
        }

        // Paragraph
        let mut p_lines = Vec::new();
        while i < kept_lines.len() {
            let l = kept_lines[i];
            let t = l.trim();
            if t.is_empty()
                || t.starts_with("```")
                || t.starts_with("~~~")
                || t.starts_with("$$")
                || t.starts_with('>')
                || parse_atx_heading(t).is_some()
                || is_md_hr(t)
                || is_ul_item(t).is_some()
                || is_ol_item(t).is_some()
            {
                break;
            }
            if i + 1 < kept_lines.len()
                && is_setext_underline(kept_lines[i + 1].trim())
                && !p_lines.is_empty()
            {
                break;
            }
            p_lines.push(l);
            i += 1;
        }
        let mut joined = String::new();
        for (li, pl) in p_lines.iter().enumerate() {
            if li > 0 {
                if p_lines[li - 1].ends_with("  ") {
                    joined.push('\n');
                } else {
                    joined.push(' ');
                }
            }
            joined.push_str(pl.trim());
        }
        let inner = render_md_inline(&joined, base_dir, &mut book.images, &fn_id_map);
        if !inner.trim().is_empty() {
            if !chapter_has_lead && !inner.starts_with("<img ") {
                cur_html.push_str(&format!("<p class=\"chapter-lead\">{inner}</p>\n"));
                chapter_has_lead = true;
            } else {
                cur_html.push_str(&format!("<p>{inner}</p>\n"));
            }
        }
    }

    if !cur_html.trim().is_empty() {
        let href = format!("ch{}.xhtml", book.chapters.len());
        book.chapters.push(NormalizedChapter {
            title: cur_title,
            href,
            body_xhtml: cur_html,
        });
    }

    Ok(book)
}

fn parse_atx_heading(line: &str) -> Option<(u8, &str)> {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) {
        let rest = &line[hashes..];
        if rest.starts_with(' ') || rest.starts_with('\t') {
            return Some((hashes as u8, rest.trim().trim_end_matches('#').trim()));
        }
    }
    None
}

fn is_setext_underline(s: &str) -> bool {
    s.len() >= 3 && (s.bytes().all(|b| b == b'=') || s.bytes().all(|b| b == b'-'))
}

fn is_md_hr(s: &str) -> bool {
    let compact: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    compact.len() >= 3
        && (compact.bytes().all(|b| b == b'-')
            || compact.bytes().all(|b| b == b'*')
            || compact.bytes().all(|b| b == b'_'))
}

fn is_gfm_table_divider(s: &str) -> bool {
    let trimmed = s.trim().trim_matches('|');
    if !trimmed.contains('-') {
        return false;
    }
    trimmed.split('|').all(|cell| {
        let c = cell.trim();
        !c.is_empty() && c.bytes().all(|b| matches!(b, b'-' | b':'))
    })
}

fn split_gfm_row(s: &str) -> Vec<&str> {
    s.trim()
        .trim_matches('|')
        .split('|')
        .map(str::trim)
        .collect()
}

fn is_ul_item(s: &str) -> Option<&str> {
    s.strip_prefix("- ")
        .or_else(|| s.strip_prefix("* "))
        .or_else(|| s.strip_prefix("+ "))
}

fn is_ol_item(s: &str) -> Option<&str> {
    let digits = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 && digits <= 5 {
        let rest = &s[digits..];
        if let Some(after) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
            return Some(after);
        }
    }
    None
}

fn strip_md_markup(s: &str) -> String {
    s.replace("**", "")
        .replace("__", "")
        .replace("~~", "")
        .replace(['*', '`'], "")
        .trim()
        .to_owned()
}

pub(crate) fn register_local_or_data_image(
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

fn render_md_inline(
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

// ============================================================================
// Pure-Rust Standalone HTML / XHTML Parser
// ============================================================================

pub fn parse_html_file(path: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let raw = fs::read(path).with_context(|| format!("Couldn't read {}", path.display()))?;
    let html = decode_text_bytes(&raw);
    let base_dir = path.parent().unwrap_or(Path::new("."));
    parse_html_str(&html, base_dir, fallback_title)
}

pub(crate) fn parse_html_str(
    html: &str,
    base_dir: &Path,
    fallback_title: &str,
) -> Result<NormalizedBook> {
    let dom = parse_document(RcDom::default(), ParseOpts::default())
        .from_utf8()
        .read_from(&mut Cursor::new(html.as_bytes()))
        .context("Couldn't parse HTML document.")?;

    let mut book = NormalizedBook {
        title: fallback_title.to_owned(),
        language: "en".into(),
        ..Default::default()
    };

    extract_html_head_meta(&dom.document, base_dir, &mut book);

    let body = find_html_tag(&dom.document, "body").unwrap_or_else(|| dom.document.clone());
    let mut xhtml = String::new();
    for child in body.children.borrow().iter() {
        serialize_html_node_to_xhtml(child, base_dir, &mut book.images, &mut xhtml);
    }

    if !xhtml.trim().is_empty() {
        book.chapters.push(NormalizedChapter {
            title: book.title.clone(),
            href: "ch0.xhtml".into(),
            body_xhtml: xhtml,
        });
    }
    Ok(book)
}

fn html_elem_tag(node: &Handle) -> Option<String> {
    match &node.data {
        NodeData::Element { name, .. } => Some(name.local.as_ref().to_ascii_lowercase()),
        _ => None,
    }
}

fn html_elem_attr(node: &Handle, attr_name: &str) -> Option<String> {
    match &node.data {
        NodeData::Element { attrs, .. } => attrs
            .borrow()
            .iter()
            .find(|a| a.name.local.as_ref().eq_ignore_ascii_case(attr_name))
            .map(|a| a.value.to_string()),
        _ => None,
    }
}

fn html_plain_text(node: &Handle, out: &mut String) {
    match &node.data {
        NodeData::Text { contents } => out.push_str(&contents.borrow()),
        NodeData::Element { .. } | NodeData::Document => {
            for c in node.children.borrow().iter() {
                html_plain_text(c, out);
            }
        }
        _ => {}
    }
}

fn find_html_tag(node: &Handle, target: &str) -> Option<Handle> {
    if html_elem_tag(node).as_deref() == Some(target) {
        return Some(node.clone());
    }
    for c in node.children.borrow().iter() {
        if let Some(found) = find_html_tag(c, target) {
            return Some(found);
        }
    }
    None
}

fn extract_html_head_meta(node: &Handle, base_dir: &Path, book: &mut NormalizedBook) {
    if let Some(tag) = html_elem_tag(node) {
        match tag.as_str() {
            "html" => {
                if let Some(lang) = html_elem_attr(node, "lang")
                    && !lang.trim().is_empty()
                {
                    book.language = lang.trim().to_owned();
                }
                if html_elem_attr(node, "dir").is_some_and(|d| d.eq_ignore_ascii_case("rtl")) {
                    book.rtl = true;
                }
            }
            "title" => {
                let mut t = String::new();
                html_plain_text(node, &mut t);
                let clean = t.split_whitespace().collect::<Vec<_>>().join(" ");
                if !clean.is_empty() {
                    book.title = clean;
                }
            }
            "meta" => {
                let name = html_elem_attr(node, "name")
                    .or_else(|| html_elem_attr(node, "property"))
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let content = html_elem_attr(node, "content").unwrap_or_default();
                let val = content.trim();
                if !val.is_empty() {
                    match name.as_str() {
                        "author" | "dc.creator" | "article:author" => {
                            if !book.authors.iter().any(|a| a == val) {
                                book.authors.push(val.to_owned());
                            }
                        }
                        "description" | "og:description" | "dc.description"
                            if book.description.is_none() =>
                        {
                            book.description = Some(val.to_owned());
                        }
                        "dc.publisher" | "publisher" if book.publisher.is_none() => {
                            book.publisher = Some(val.to_owned());
                        }
                        "dc.language" | "language" => book.language = val.to_owned(),
                        "isbn" => book.isbn = Some(val.to_owned()),
                        "series" => book.series = Some(val.to_owned()),
                        "series_index" => {
                            let norm = crate::engine::metadata::normalize_series_index(val);
                            if !norm.is_empty() {
                                book.series_index = Some(norm);
                            }
                        }
                        _ => {}
                    }
                }
            }
            "style" => {
                let mut css = String::new();
                html_plain_text(node, &mut css);
                if !css.trim().is_empty() && book.extra_css.len() < 256 * 1024 {
                    book.extra_css.push('\n');
                    book.extra_css.push_str(&css);
                }
            }
            "link" => {
                let rel = html_elem_attr(node, "rel").unwrap_or_default();
                if rel.to_ascii_lowercase().contains("stylesheet")
                    && let Some(href) = html_elem_attr(node, "href")
                    && let Some(bytes) = safe_read_local_asset(base_dir, &href, 256 * 1024)
                    && book.extra_css.len() < 256 * 1024
                {
                    book.extra_css.push('\n');
                    book.extra_css.push_str(&decode_text_bytes(&bytes));
                }
            }
            _ => {}
        }
    }
    for c in node.children.borrow().iter() {
        extract_html_head_meta(c, base_dir, book);
    }
}

fn serialize_html_node_to_xhtml(
    node: &Handle,
    base_dir: &Path,
    images: &mut Vec<NormalizedImage>,
    out: &mut String,
) {
    match &node.data {
        NodeData::Text { contents } => {
            out.push_str(&xml_escape(&contents.borrow()));
        }
        NodeData::Element { name, attrs, .. } => {
            let tag = name.local.as_ref().to_ascii_lowercase();
            if matches!(
                tag.as_str(),
                "script" | "style" | "noscript" | "iframe" | "object" | "embed" | "form" | "head"
            ) {
                return;
            }
            if tag == "img" {
                let src = html_elem_attr(node, "src").unwrap_or_default();
                let alt = html_elem_attr(node, "alt").unwrap_or_default();
                if let Some(href) = register_local_or_data_image(&src, base_dir, images) {
                    let mut extra = String::new();
                    if let Some(st) = html_elem_attr(node, "style") {
                        extra.push_str(&format!(" style=\"{}\"", xml_escape(&st)));
                    }
                    if let Some(cl) = html_elem_attr(node, "class") {
                        extra.push_str(&format!(" class=\"{}\"", xml_escape(&cl)));
                    }
                    out.push_str(&format!(
                        "<img src=\"{}\" alt=\"{}\"{extra}/>",
                        xml_escape(&href),
                        xml_escape(&alt)
                    ));
                }
                return;
            }

            let is_void = matches!(
                tag.as_str(),
                "br" | "hr" | "wbr" | "col" | "area" | "source"
            );
            out.push('<');
            out.push_str(&tag);
            for attr in attrs.borrow().iter() {
                let local = attr.name.local.as_ref();
                let lower = local.to_ascii_lowercase();
                if lower.starts_with("on") || lower == "xmlns" {
                    continue;
                }
                if lower == "epub:type" || lower == "type" && tag == "aside" {
                    out.push_str(&format!(" epub:type=\"{}\"", xml_escape(&attr.value)));
                    continue;
                }
                let allowed = matches!(
                    lower.as_str(),
                    "id" | "class"
                        | "style"
                        | "dir"
                        | "lang"
                        | "href"
                        | "role"
                        | "title"
                        | "colspan"
                        | "rowspan"
                        | "type"
                        | "start"
                        | "viewbox"
                        | "width"
                        | "height"
                        | "d"
                        | "fill"
                        | "stroke"
                        | "stroke-width"
                        | "cx"
                        | "cy"
                        | "r"
                        | "rx"
                        | "ry"
                        | "x"
                        | "y"
                        | "x1"
                        | "y1"
                        | "x2"
                        | "y2"
                        | "points"
                        | "transform"
                        | "display"
                );
                if allowed {
                    let qname = if lower == "viewbox" { "viewBox" } else { local };
                    out.push_str(&format!(" {qname}=\"{}\"", xml_escape(&attr.value)));
                }
            }
            if is_void {
                out.push_str("/>");
                return;
            }
            out.push('>');
            for c in node.children.borrow().iter() {
                serialize_html_node_to_xhtml(c, base_dir, images, out);
            }
            out.push_str(&format!("</{tag}>"));
        }
        _ => {}
    }
}

// ============================================================================
// Pure-Rust Rich Text Format (.rtf) Parser
// ============================================================================

#[derive(Clone, Debug)]
struct RtfState {
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    small_caps: bool,
    sup: bool,
    sub: bool,
    font_size_hp: u16, // half-points (24 = 12pt)
    align: Option<&'static str>,
    uc_skip: usize,
    skip_group: bool,
    dest: RtfDest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RtfDest {
    Body,
    Info,
    InfoTitle,
    InfoAuthor,
    InfoSubject,
    Footnote,
    Pict,
}

impl Default for RtfState {
    fn default() -> Self {
        Self {
            bold: false,
            italic: false,
            underline: false,
            strike: false,
            small_caps: false,
            sup: false,
            sub: false,
            font_size_hp: 24,
            align: None,
            uc_skip: 1,
            skip_group: false,
            dest: RtfDest::Body,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RtfInlineStyle {
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    small_caps: bool,
    sup: bool,
    sub: bool,
}

impl RtfInlineStyle {
    fn from_state(state: &RtfState) -> Self {
        Self {
            bold: state.bold,
            italic: state.italic,
            underline: state.underline,
            strike: state.strike,
            small_caps: state.small_caps,
            sup: state.sup,
            sub: state.sub,
        }
    }
}

#[derive(Default)]
struct RtfParaBuf {
    html: String,
    run_style: RtfInlineStyle,
    run_text: String,
}

impl RtfParaBuf {
    fn flush_run(&mut self) {
        if self.run_text.is_empty() {
            return;
        }
        let mut s = xml_escape(&self.run_text);
        self.run_text.clear();
        if self.run_style.small_caps {
            s = format!("<span class=\"scaps\">{s}</span>");
        }
        if self.run_style.underline {
            s = format!("<u>{s}</u>");
        }
        if self.run_style.strike {
            s = format!("<s>{s}</s>");
        }
        if self.run_style.italic {
            s = format!("<em>{s}</em>");
        }
        if self.run_style.bold {
            s = format!("<strong>{s}</strong>");
        }
        if self.run_style.sup {
            s = format!("<sup>{s}</sup>");
        } else if self.run_style.sub {
            s = format!("<sub>{s}</sub>");
        }
        self.html.push_str(&s);
    }

    fn push_char(&mut self, ch: char, style: RtfInlineStyle) {
        if !self.run_text.is_empty() && self.run_style != style {
            self.flush_run();
        }
        self.run_style = style;
        self.run_text.push(ch);
    }

    fn push_raw_html(&mut self, raw: &str) {
        self.flush_run();
        self.html.push_str(raw);
    }

    fn take_html(&mut self) -> String {
        self.flush_run();
        std::mem::take(&mut self.html)
    }
}

pub fn parse_rtf_file(path: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let raw = fs::read(path).with_context(|| format!("Couldn't read {}", path.display()))?;
    parse_rtf_bytes(&raw, fallback_title)
}

fn parse_rtf_bytes(raw: &[u8], fallback_title: &str) -> Result<NormalizedBook> {
    let mut book = NormalizedBook {
        title: fallback_title.to_owned(),
        language: "en".into(),
        ..Default::default()
    };

    let mut stack: Vec<RtfState> = Vec::new();
    let mut state = RtfState::default();
    let mut info_buf = String::new();
    let mut pict_hex = String::new();
    let mut pict_valid = false;

    let mut cur_para = RtfParaBuf::default();
    let mut cur_para_max_fs = 0u16;
    let mut cur_para_align: Option<&'static str> = None;
    let mut fn_buf = String::new();

    let mut blocks: Vec<(u8, Option<&'static str>, String)> = Vec::new(); // (heading_lvl 0=p, align, html)

    let flush_para = |cur_para: &mut RtfParaBuf,
                      max_fs: &mut u16,
                      align: &mut Option<&'static str>,
                      blocks: &mut Vec<(u8, Option<&'static str>, String)>| {
        let html = cur_para.take_html();
        let trimmed = html.trim().to_owned();
        if !trimmed.is_empty() {
            let plain = strip_html_tags(&trimmed);
            let plain_len = plain.chars().count();
            let upper = plain.trim().to_ascii_uppercase();
            let is_chapter_label = upper.starts_with("CHAPTER ")
                || upper.starts_with("PART ")
                || upper.starts_with("BOOK ")
                || upper == "PROLOGUE"
                || upper == "EPILOGUE";
            let heading =
                if (*max_fs >= 36 || (*max_fs >= 30 && is_chapter_label)) && plain_len < 180 {
                    1
                } else if *max_fs >= 30 && plain_len < 180 {
                    2
                } else {
                    0
                };
            blocks.push((heading, *align, trimmed));
        }
        *max_fs = 0;
        *align = None;
    };

    let mut i = 0usize;
    let mut pending_star = false;

    while i < raw.len() {
        let b = raw[i];
        match b {
            b'{' => {
                stack.push(state.clone());
                pending_star = false;
                i += 1;
            }
            b'}' => {
                // Finalize special destinations on closing brace
                match state.dest {
                    RtfDest::InfoTitle => {
                        let t = info_buf.trim().to_owned();
                        if !t.is_empty() {
                            book.title = t;
                        }
                        info_buf.clear();
                    }
                    RtfDest::InfoAuthor => {
                        let a = info_buf.trim().to_owned();
                        if !a.is_empty() && !book.authors.contains(&a) {
                            book.authors.push(a);
                        }
                        info_buf.clear();
                    }
                    RtfDest::InfoSubject => {
                        let d = info_buf.trim().to_owned();
                        if !d.is_empty() {
                            book.description = Some(d);
                        }
                        info_buf.clear();
                    }
                    RtfDest::Footnote => {
                        let ftext = fn_buf.trim().to_owned();
                        fn_buf.clear();
                        if !ftext.is_empty() {
                            let id = format!("rtf_fn_{}", book.footnotes.len() + 1);
                            let num = book.footnotes.len() + 1;
                            book.footnotes.push(NormalizedFootnote {
                                id: id.clone(),
                                body_xhtml: format!("<p><strong>{num}.</strong> {ftext}</p>"),
                            });
                            cur_para.push_raw_html(&format!(
                                "<a epub:type=\"noteref\" href=\"notes.xhtml#{id}\"><sup>{num}</sup></a>"
                            ));
                        }
                    }
                    RtfDest::Pict => {
                        if pict_valid
                            && !pict_hex.is_empty()
                            && book.images.len() < MAX_EMBEDDED_IMAGES
                            && let Ok(img_bytes) = hex::decode(&pict_hex)
                            && img_bytes.len() as u64 <= MAX_EMBEDDED_IMAGE_BYTES
                            && let Some((mime, ext)) = sniff_image_mime_and_ext(&img_bytes)
                        {
                            let href = format!("images/rtf_{}.{ext}", book.images.len());
                            book.images.push(NormalizedImage {
                                href: href.clone(),
                                mime: mime.to_owned(),
                                bytes: img_bytes,
                            });
                            cur_para.push_raw_html(&format!("<img src=\"{href}\" alt=\"\"/>"));
                        }
                        pict_hex.clear();
                        pict_valid = false;
                    }
                    _ => {}
                }
                if let Some(prev) = stack.pop() {
                    state = prev;
                }
                pending_star = false;
                i += 1;
            }
            b'\r' | b'\n' => {
                i += 1;
            }
            b'\\' => {
                i += 1;
                if i >= raw.len() {
                    break;
                }
                let next = raw[i];
                match next {
                    b'\\' | b'{' | b'}' => {
                        push_rtf_char(
                            next as char,
                            &state,
                            &mut info_buf,
                            &mut fn_buf,
                            &mut cur_para,
                            &mut cur_para_max_fs,
                        );
                        i += 1;
                    }
                    b'*' => {
                        pending_star = true;
                        i += 1;
                    }
                    b'~' => {
                        push_rtf_char(
                            '\u{00A0}',
                            &state,
                            &mut info_buf,
                            &mut fn_buf,
                            &mut cur_para,
                            &mut cur_para_max_fs,
                        );
                        i += 1;
                    }
                    b'-' | b'_' => {
                        push_rtf_char(
                            '-',
                            &state,
                            &mut info_buf,
                            &mut fn_buf,
                            &mut cur_para,
                            &mut cur_para_max_fs,
                        );
                        i += 1;
                    }
                    b'\'' if i + 2 < raw.len() => {
                        let hex_pair = &raw[i + 1..i + 3];
                        if let Ok(s) = std::str::from_utf8(hex_pair)
                            && let Ok(byte_val) = u8::from_str_radix(s, 16)
                        {
                            let ch = win1252_byte_to_char(byte_val);
                            push_rtf_char(
                                ch,
                                &state,
                                &mut info_buf,
                                &mut fn_buf,
                                &mut cur_para,
                                &mut cur_para_max_fs,
                            );
                        }
                        i += 3;
                    }
                    c if c.is_ascii_alphabetic() => {
                        let start = i;
                        while i < raw.len() && raw[i].is_ascii_alphabetic() {
                            i += 1;
                        }
                        let word = std::str::from_utf8(&raw[start..i]).unwrap_or("");
                        let mut sign = 1i32;
                        if i < raw.len() && raw[i] == b'-' {
                            sign = -1;
                            i += 1;
                        }
                        let num_start = i;
                        while i < raw.len() && raw[i].is_ascii_digit() {
                            i += 1;
                        }
                        let param: Option<i32> = if i > num_start {
                            std::str::from_utf8(&raw[num_start..i])
                                .ok()
                                .and_then(|s| s.parse::<i32>().ok())
                                .map(|n| n * sign)
                        } else {
                            None
                        };
                        if i < raw.len() && raw[i] == b' ' {
                            i += 1;
                        }

                        // Handle destinations first
                        if pending_star {
                            pending_star = false;
                            if word == "footnote" {
                                state.dest = RtfDest::Footnote;
                                state.skip_group = false;
                                fn_buf.clear();
                                continue;
                            }
                            state.skip_group = true;
                            continue;
                        }

                        if state.skip_group {
                            continue;
                        }

                        match word {
                            "fonttbl" | "colortbl" | "stylesheet" | "header" | "footer"
                            | "headerl" | "headerr" | "footerl" | "footerr" | "listtable"
                            | "listoverridetable" | "generator" | "revtbl" | "rsidtbl"
                            | "fldinst" | "mmathPr" => {
                                state.skip_group = true;
                            }
                            "info" => state.dest = RtfDest::Info,
                            "title" if state.dest == RtfDest::Info => {
                                state.dest = RtfDest::InfoTitle;
                                info_buf.clear();
                            }
                            "author" if state.dest == RtfDest::Info => {
                                state.dest = RtfDest::InfoAuthor;
                                info_buf.clear();
                            }
                            "subject" if state.dest == RtfDest::Info => {
                                state.dest = RtfDest::InfoSubject;
                                info_buf.clear();
                            }
                            "footnote" => {
                                state.dest = RtfDest::Footnote;
                                fn_buf.clear();
                            }
                            "pict" => {
                                state.dest = RtfDest::Pict;
                                pict_hex.clear();
                                pict_valid = false;
                            }
                            "pngblip" | "jpegblip" if state.dest == RtfDest::Pict => {
                                pict_valid = true;
                            }
                            "b" => state.bold = param != Some(0),
                            "i" => state.italic = param != Some(0),
                            "ul" => state.underline = param != Some(0),
                            "ulnone" => state.underline = false,
                            "strike" => state.strike = param != Some(0),
                            "scaps" => state.small_caps = param != Some(0),
                            "super" => {
                                state.sup = true;
                                state.sub = false;
                            }
                            "sub" => {
                                state.sub = true;
                                state.sup = false;
                            }
                            "nosupersub" => {
                                state.sup = false;
                                state.sub = false;
                            }
                            "plain" => {
                                state.bold = false;
                                state.italic = false;
                                state.underline = false;
                                state.strike = false;
                                state.small_caps = false;
                                state.sup = false;
                                state.sub = false;
                                state.font_size_hp = 24;
                            }
                            "pard" => {
                                state.align = None;
                            }
                            "qc" => {
                                state.align = Some("center");
                                cur_para_align = Some("center");
                            }
                            "qr" => {
                                state.align = Some("right");
                                cur_para_align = Some("right");
                            }
                            "qj" => {
                                state.align = Some("justify");
                                cur_para_align = Some("justify");
                            }
                            "ql" => {
                                state.align = None;
                                cur_para_align = None;
                            }
                            "fs" => {
                                if let Some(p) = param
                                    && p > 0
                                {
                                    state.font_size_hp = p as u16;
                                }
                            }
                            "uc" => {
                                if let Some(p) = param
                                    && p >= 0
                                {
                                    state.uc_skip = p as usize;
                                }
                            }
                            "u" => {
                                if let Some(code) = param {
                                    let u16_val = if code < 0 {
                                        (code + 65536) as u32
                                    } else {
                                        code as u32
                                    };
                                    if let Some(ch) = char::from_u32(u16_val) {
                                        push_rtf_char(
                                            ch,
                                            &state,
                                            &mut info_buf,
                                            &mut fn_buf,
                                            &mut cur_para,
                                            &mut cur_para_max_fs,
                                        );
                                    }
                                    // Skip uc_skip replacement bytes/escapes
                                    for _ in 0..state.uc_skip {
                                        if i >= raw.len() {
                                            break;
                                        }
                                        if raw[i] == b'\\' && raw.get(i + 1) == Some(&b'\'') {
                                            i = (i + 4).min(raw.len());
                                        } else if raw[i] != b'{' && raw[i] != b'}' {
                                            i += 1;
                                        } else {
                                            break;
                                        }
                                    }
                                }
                            }
                            "par" if state.dest == RtfDest::Body => {
                                flush_para(
                                    &mut cur_para,
                                    &mut cur_para_max_fs,
                                    &mut cur_para_align,
                                    &mut blocks,
                                );
                            }
                            "line" if state.dest == RtfDest::Body => {
                                cur_para.push_raw_html("<br/>")
                            }
                            "tab" => push_rtf_char(
                                ' ',
                                &state,
                                &mut info_buf,
                                &mut fn_buf,
                                &mut cur_para,
                                &mut cur_para_max_fs,
                            ),
                            "emdash" => push_rtf_char(
                                '\u{2014}',
                                &state,
                                &mut info_buf,
                                &mut fn_buf,
                                &mut cur_para,
                                &mut cur_para_max_fs,
                            ),
                            "endash" => push_rtf_char(
                                '\u{2013}',
                                &state,
                                &mut info_buf,
                                &mut fn_buf,
                                &mut cur_para,
                                &mut cur_para_max_fs,
                            ),
                            "lquote" => push_rtf_char(
                                '\u{2018}',
                                &state,
                                &mut info_buf,
                                &mut fn_buf,
                                &mut cur_para,
                                &mut cur_para_max_fs,
                            ),
                            "rquote" => push_rtf_char(
                                '\u{2019}',
                                &state,
                                &mut info_buf,
                                &mut fn_buf,
                                &mut cur_para,
                                &mut cur_para_max_fs,
                            ),
                            "ldblquote" => push_rtf_char(
                                '\u{201C}',
                                &state,
                                &mut info_buf,
                                &mut fn_buf,
                                &mut cur_para,
                                &mut cur_para_max_fs,
                            ),
                            "rdblquote" => push_rtf_char(
                                '\u{201D}',
                                &state,
                                &mut info_buf,
                                &mut fn_buf,
                                &mut cur_para,
                                &mut cur_para_max_fs,
                            ),
                            _ => {}
                        }
                    }
                    _ => {
                        i += 1;
                    }
                }
            }
            other => {
                if !state.skip_group {
                    if state.dest == RtfDest::Pict {
                        if pict_valid && other.is_ascii_hexdigit() {
                            pict_hex.push(other as char);
                        }
                    } else {
                        let ch = win1252_byte_to_char(other);
                        push_rtf_char(
                            ch,
                            &state,
                            &mut info_buf,
                            &mut fn_buf,
                            &mut cur_para,
                            &mut cur_para_max_fs,
                        );
                    }
                }
                i += 1;
            }
        }
    }
    flush_para(
        &mut cur_para,
        &mut cur_para_max_fs,
        &mut cur_para_align,
        &mut blocks,
    );

    // Group blocks into chapters on H1 boundaries
    let mut cur_title = book.title.clone();
    let mut cur_html = String::new();
    let mut has_lead = false;
    for (heading, align, html) in blocks {
        let align_css = align
            .map(|a| format!(" style=\"text-align: {a};\""))
            .unwrap_or_default();
        if heading == 1 {
            if !cur_html.trim().is_empty() {
                let href = format!("ch{}.xhtml", book.chapters.len());
                book.chapters.push(NormalizedChapter {
                    title: cur_title.clone(),
                    href,
                    body_xhtml: std::mem::take(&mut cur_html),
                });
                has_lead = false;
            }
            cur_title = strip_html_tags(&html);
            cur_html.push_str(&format!("<h1{align_css}>{html}</h1>\n"));
        } else if heading == 2 {
            cur_html.push_str(&format!("<h2{align_css}>{html}</h2>\n"));
        } else if !has_lead && !html.starts_with("<img ") {
            cur_html.push_str(&format!(
                "<p class=\"chapter-lead\"{align_css}>{html}</p>\n"
            ));
            has_lead = true;
        } else {
            cur_html.push_str(&format!("<p{align_css}>{html}</p>\n"));
        }
    }
    if !cur_html.trim().is_empty() {
        let href = format!("ch{}.xhtml", book.chapters.len());
        book.chapters.push(NormalizedChapter {
            title: cur_title,
            href,
            body_xhtml: cur_html,
        });
    }
    Ok(book)
}

fn push_rtf_char(
    ch: char,
    state: &RtfState,
    info_buf: &mut String,
    fn_buf: &mut String,
    cur_para: &mut RtfParaBuf,
    cur_para_max_fs: &mut u16,
) {
    if state.skip_group {
        return;
    }
    match state.dest {
        RtfDest::InfoTitle | RtfDest::InfoAuthor | RtfDest::InfoSubject => info_buf.push(ch),
        RtfDest::Footnote => fn_buf.push_str(&xml_escape(&ch.to_string())),
        RtfDest::Body => {
            if !ch.is_whitespace() {
                *cur_para_max_fs = (*cur_para_max_fs).max(state.font_size_hp);
            }
            cur_para.push_char(ch, RtfInlineStyle::from_state(state));
        }
        RtfDest::Info | RtfDest::Pict => {}
    }
}

fn strip_html_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

// ============================================================================
// Pure-Rust Plain Text (.txt) + Project Gutenberg Parser
// ============================================================================

pub fn parse_txt_file(path: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let raw = fs::read(path).with_context(|| format!("Couldn't read {}", path.display()))?;
    let text = decode_text_bytes(&raw);
    parse_txt_str(&text, fallback_title)
}

pub(crate) fn parse_txt_str(input: &str, fallback_title: &str) -> Result<NormalizedBook> {
    let mut book = NormalizedBook {
        title: fallback_title.to_owned(),
        language: "en".into(),
        ..Default::default()
    };

    let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.lines().collect();

    // Detect Project Gutenberg START / END markers and extract header metadata
    let mut start_line = 0usize;
    let mut end_line = lines.len();
    for (idx, line) in lines.iter().enumerate() {
        let up = line.trim().to_ascii_uppercase();
        if up.starts_with("*** START OF") && up.contains("PROJECT GUTENBERG") {
            start_line = idx + 1;
            break;
        }
    }
    let apply_txt_header_line = |line: &str, book: &mut NormalizedBook| -> bool {
        if let Some(v) = line.strip_prefix("Title:") {
            let t = v.trim();
            if !t.is_empty() {
                book.title = t.to_owned();
            }
            true
        } else if let Some(v) = line.strip_prefix("Author:") {
            let a = v.trim();
            if !a.is_empty() && !book.authors.iter().any(|x| x == a) {
                book.authors.push(a.to_owned());
            }
            true
        } else if let Some(v) = line.strip_prefix("Language:") {
            let l = v.trim().to_ascii_lowercase();
            if l.starts_with("en") {
                book.language = "en".into();
            } else if l.starts_with("fr") {
                book.language = "fr".into();
            } else if l.starts_with("de") {
                book.language = "de".into();
            } else if l.starts_with("es") {
                book.language = "es".into();
            } else if !l.is_empty() {
                book.language = l;
            }
            true
        } else {
            false
        }
    };

    if start_line > 0 {
        for line in &lines[..start_line] {
            apply_txt_header_line(line, &mut book);
        }
        for (idx, line) in lines.iter().enumerate().skip(start_line) {
            let up = line.trim().to_ascii_uppercase();
            if up.starts_with("*** END OF") && up.contains("PROJECT GUTENBERG") {
                end_line = idx;
                break;
            }
        }
    } else {
        // Also extract standalone leading `Title:` / `Author:` / `Language:` metadata blocks
        // (before the first blank line) in plain-text manuscripts without a Gutenberg banner.
        let mut first_non_empty = 0usize;
        while first_non_empty < lines.len() && lines[first_non_empty].trim().is_empty() {
            first_non_empty += 1;
        }
        let mut block_end = first_non_empty;
        while block_end < lines.len() && !lines[block_end].trim().is_empty() {
            block_end += 1;
        }
        let block = &lines[first_non_empty..block_end];
        let is_meta_header = !block.is_empty()
            && block.len() <= 6
            && block.iter().all(|l| {
                let t = l.trim();
                t.starts_with("Title:") || t.starts_with("Author:") || t.starts_with("Language:")
            });
        if is_meta_header && block_end < lines.len() {
            for line in block {
                apply_txt_header_line(line.trim(), &mut book);
            }
            start_line = block_end + 1;
        }
    }

    let content = lines[start_line..end_line].join("\n");
    let mut cur_title = book.title.clone();
    let mut cur_html = String::new();
    let mut has_lead = false;

    for raw_para in content.split("\n\n") {
        let joined: String = raw_para
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if joined.is_empty() {
            continue;
        }
        if is_txt_scene_break(&joined) {
            cur_html.push_str("<hr/>\n");
            continue;
        }
        if is_txt_chapter_heading(&joined) {
            if !cur_html.trim().is_empty() {
                let href = format!("ch{}.xhtml", book.chapters.len());
                book.chapters.push(NormalizedChapter {
                    title: cur_title.clone(),
                    href,
                    body_xhtml: std::mem::take(&mut cur_html),
                });
                has_lead = false;
            }
            cur_title = joined.clone();
            cur_html.push_str(&format!("<h1>{}</h1>\n", xml_escape(&joined)));
            continue;
        }
        if !has_lead {
            cur_html.push_str(&format!(
                "<p class=\"chapter-lead\">{}</p>\n",
                xml_escape(&joined)
            ));
            has_lead = true;
        } else {
            cur_html.push_str(&format!("<p>{}</p>\n", xml_escape(&joined)));
        }
    }

    if !cur_html.trim().is_empty() {
        let href = format!("ch{}.xhtml", book.chapters.len());
        book.chapters.push(NormalizedChapter {
            title: cur_title,
            href,
            body_xhtml: cur_html,
        });
    }
    Ok(book)
}

fn is_txt_scene_break(s: &str) -> bool {
    let compact: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    compact.len() >= 3
        && compact.len() <= 20
        && compact
            .bytes()
            .all(|b| matches!(b, b'*' | b'-' | b'_' | b'~' | b'#'))
}

fn is_txt_chapter_heading(s: &str) -> bool {
    if s.len() > 80 {
        return false;
    }
    let up = s.to_ascii_uppercase();
    for prefix in ["CHAPTER ", "PART ", "BOOK ", "ACT ", "SCENE ", "SECTION "] {
        if up.starts_with(prefix) {
            return true;
        }
    }
    matches!(
        up.as_str(),
        "PROLOGUE" | "EPILOGUE" | "INTRODUCTION" | "PREFACE" | "FOREWORD" | "AFTERWORD"
    ) || is_standalone_roman(&up)
}

fn is_standalone_roman(s: &str) -> bool {
    let clean = s.trim_end_matches('.');
    !clean.is_empty()
        && clean.len() <= 7
        && clean
            .bytes()
            .all(|b| matches!(b, b'I' | b'V' | b'X' | b'L' | b'C'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn parses_markdown_frontmatter_tables_math_footnotes_and_blocks_traversal() {
        let dir = std::env::temp_dir().join(format!("kindle-md-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let md = r#"---
title: Quantum Notes
author: Richard Feynman
series: Lecture Series
series_index: 3
---

# Chapter 1

Energy satisfies $E = \frac{1}{2} m v^2$ as shown[^e1].

| Symbol | Meaning |
|---|---|
| E | Energy |

![blocked](../../../etc/passwd)

[^e1]: Kinetic energy formula.
"#;
        let book = parse_markdown_str(md, &dir, "Fallback").unwrap();
        assert_eq!(book.title, "Quantum Notes");
        assert_eq!(book.authors, vec!["Richard Feynman"]);
        assert_eq!(book.series.as_deref(), Some("Lecture Series"));
        assert_eq!(book.series_index.as_deref(), Some("3"));
        assert_eq!(book.footnotes.len(), 1);
        assert!(book.images.is_empty()); // traversal blocked
        assert!(book.chapters[0].body_xhtml.contains("<math "));
        assert!(book.chapters[0].body_xhtml.contains("<mfrac>"));
        assert!(book.chapters[0].body_xhtml.contains("<table>"));
        assert!(book.chapters[0].body_xhtml.contains("notes.xhtml#md_fn_1"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn parses_html_preserving_ruby_svg_and_inline_styles() {
        let dir = std::env::temp_dir().join(format!("kindle-html-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let html = r#"<!doctype html><html lang="ja"><head><title>Tokyo Essay</title><meta name="author" content="Soseki"/><style>p { color: #222; }</style></head><body><h1>Intro</h1><p><ruby>漢字<rt>かんじ</rt></ruby></p><script>alert(1)</script></body></html>"#;
        let book = parse_html_str(html, &dir, "Fallback").unwrap();
        assert_eq!(book.title, "Tokyo Essay");
        assert_eq!(book.authors, vec!["Soseki"]);
        assert!(book.extra_css.contains("color: #222"));
        assert!(book.chapters[0].body_xhtml.contains("<ruby>"));
        assert!(!book.chapters[0].body_xhtml.contains("alert(1)"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn parses_rtf_info_formatting_unicode_and_footnotes() {
        let rtf = br#"{\rtf1\ansi{\info{\title RTF Novel}{\author Jane Doe}}\pard\fs36\b Chapter 1: Unicode Escapes in RTF\b0\fs24\par Hello \b world\b0 \u8212?{\*\footnote RTF popup note.}\par\pard\fs32\b Chapter 2: Typographic Verification\b0\fs24\par Smart quotes \u8220?like these\u8221?.\par}"#;
        let book = parse_rtf_bytes(rtf, "Fallback").unwrap();
        assert_eq!(book.title, "RTF Novel");
        assert_eq!(book.authors, vec!["Jane Doe"]);
        assert_eq!(book.footnotes.len(), 1);
        assert_eq!(book.chapters.len(), 2);
        assert!(
            book.chapters[0]
                .body_xhtml
                .contains("<h1><strong>Chapter 1: Unicode Escapes in RTF</strong></h1>"),
            "bold RTF H1 must be detected via plain char length and coalesced: {}",
            book.chapters[0].body_xhtml
        );
        assert!(
            book.chapters[1]
                .body_xhtml
                .contains("<h1><strong>Chapter 2: Typographic Verification</strong></h1>"),
            "RTF Chapter 2 heading at \\fs32 must promote to H1 chapter boundary: {}",
            book.chapters[1].body_xhtml
        );
        assert!(
            book.chapters[0]
                .body_xhtml
                .contains("<strong>world</strong>")
        );
        assert!(book.chapters[0].body_xhtml.contains('\u{2014}'));
        assert!(book.chapters[0].body_xhtml.contains("notes.xhtml#rtf_fn_1"));
    }

    #[test]
    fn parses_plain_txt_leading_metadata_headers_without_gutenberg_banner() {
        let txt = "Title: Dune & The Art of \"Testing\"\nAuthor: Sanitization QA\n\nCHAPTER I\n\nBody paragraph here.\n";
        let book = parse_txt_str(txt, "Fallback").unwrap();
        assert_eq!(book.title, "Dune & The Art of \"Testing\"");
        assert_eq!(book.authors, vec!["Sanitization QA"]);
        assert_eq!(book.chapters.len(), 1);
        assert!(
            !book.chapters[0]
                .body_xhtml
                .contains("Author: Sanitization QA")
        );
        assert!(book.chapters[0].body_xhtml.contains("<h1>CHAPTER I</h1>"));
    }

    #[test]
    fn parses_project_gutenberg_txt_chapters_and_scene_breaks() {
        let txt = "Title: Pride and Prejudice\nAuthor: Jane Austen\n\n*** START OF THE PROJECT GUTENBERG EBOOK ***\n\nCHAPTER I\n\nIt is a truth universally acknowledged.\n\n***\n\nCHAPTER II\n\nMr. Bennet was among the earliest.\n\n*** END OF THE PROJECT GUTENBERG EBOOK ***\nFooter text.";
        let book = parse_txt_str(txt, "Fallback").unwrap();
        assert_eq!(book.title, "Pride and Prejudice");
        assert_eq!(book.authors, vec!["Jane Austen"]);
        assert_eq!(book.chapters.len(), 2);
        assert!(book.chapters[0].body_xhtml.contains("<hr/>"));
        assert!(
            book.chapters[0]
                .body_xhtml
                .contains("class=\"chapter-lead\"")
        );
        assert!(!book.chapters[1].body_xhtml.contains("Footer text"));
    }

    #[test]
    fn converts_latex_math_accents_big_ops_functions_roots_and_md_code_langs() {
        let fourier = latex_math_to_mathml(
            r"\hat{L}(k_x, k_y) = \sum_{x=0}^{N-1} \sum^{N-1}_{y=0} L(x, y) \log N",
            true,
        );
        assert!(
            fourier.contains("<mover><mrow><mi>L</mi></mrow><mo>^</mo></mover>"),
            "expected <mover> for \\hat{{L}}: {fourier}"
        );
        assert!(
            fourier.contains("<munderover><mo>\u{2211}</mo>"),
            "expected <munderover> for \\sum with _ and ^: {fourier}"
        );
        assert!(
            fourier.contains("<mi>log</mi>"),
            "expected upright <mi>log</mi>: {fourier}"
        );

        let deg = latex_math_to_mathml(r"45^\circ", false);
        assert!(
            deg.contains("<mo>\u{00B0}</mo>"),
            "expected degree sign: {deg}"
        );

        let root = latex_math_to_mathml(r"\sqrt[3]{f_x^2 + \hbar}", false);
        assert!(root.contains("<mroot>"), "expected <mroot>: {root}");
        assert!(
            root.contains("<msubsup>"),
            "expected <msubsup> for f_x^2: {root}"
        );
        assert!(root.contains("\u{210F}"), "expected hbar: {root}");

        let dir = std::env::temp_dir().join(format!("kindle-md-lang-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let md = "# Code\n\n```rust\npub fn f() {}\n```\n\n```\nplain text\n```\n";
        let book = parse_markdown_str(md, &dir, "Code").unwrap();
        assert!(
            book.chapters[0]
                .body_xhtml
                .contains("<pre><code class=\"language-rust\">")
        );
        assert!(
            book.chapters[0]
                .body_xhtml
                .contains("<pre><code>plain text")
        );
        let _ = fs::remove_dir_all(dir);
    }
}
