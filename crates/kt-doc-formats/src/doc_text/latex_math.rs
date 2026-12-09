use crate::doc_formats::xml_escape;

/// Convert common LaTeX math syntax (`\frac`, `\sqrt`, `^`, `_`, Greek letters, operators)
/// into valid Presentation MathML so our native KVG math renderer draws crisp vector equations.
pub fn latex_math_to_mathml(expr: &str, display_block: bool) -> String {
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
