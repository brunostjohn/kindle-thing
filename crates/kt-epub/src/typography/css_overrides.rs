use super::types::{CssLength, CustomCssOverrides, LiveTextAlign};
use crate::epub_rich::parse_css_color_argb;
use image::Rgb;
use kt_core::{text::strip_css_comments, typography_config::sanitize_custom_css};

#[derive(Clone, Copy, Default)]
struct SelectorScope {
    body: bool,
    para: bool,
    heading: bool,
    code: bool,
}

fn classify_css_selector_list(selectors: &str) -> SelectorScope {
    let mut scope = SelectorScope::default();
    for raw_sel in selectors.split(',') {
        let sel = raw_sel.trim().to_ascii_lowercase();
        if sel.is_empty()
            || sel.contains("::first-letter")
            || sel.contains(":first-letter")
            || sel.contains("::before")
            || sel.contains(":before")
            || sel.contains("::after")
            || sel.contains(":after")
            || sel.contains(".chapter-lead")
        {
            continue;
        }
        if matches!(sel.as_str(), "body" | "html" | "*" | "@page")
            || sel.starts_with("body.")
            || sel.starts_with("body#")
            || sel.starts_with("@page ")
        {
            scope.body = true;
            continue;
        }
        if matches!(sel.as_str(), "p" | "div" | "section" | "article" | "main")
            || sel.starts_with("p.")
            || sel.starts_with("p#")
            || sel.ends_with(" p")
            || sel.ends_with(">p")
            || sel.ends_with("+p")
            || sel.ends_with("~p")
        {
            scope.para = true;
            continue;
        }
        if matches!(sel.as_str(), "h1" | "h2" | "h3")
            || sel.starts_with("h1.")
            || sel.starts_with("h2.")
            || sel.starts_with("h1#")
            || sel.starts_with("h2#")
            || sel.ends_with(" h1")
            || sel.ends_with(" h2")
            || sel.ends_with(">h1")
            || sel.ends_with(">h2")
        {
            scope.heading = true;
            continue;
        }
        if matches!(sel.as_str(), "pre" | "code")
            || sel.starts_with("pre.")
            || sel.starts_with("code.")
            || sel.ends_with(" pre")
            || sel.ends_with(" code")
            || sel.ends_with(">pre")
            || sel.ends_with(">code")
        {
            scope.code = true;
        }
    }
    scope
}

fn parse_css_color_rgb(raw: &str) -> Option<Rgb<u8>> {
    let argb = parse_css_color_argb(raw)?;
    let r = ((argb >> 16) & 0xFF) as u8;
    let g = ((argb >> 8) & 0xFF) as u8;
    let b = (argb & 0xFF) as u8;
    Some(Rgb([r, g, b]))
}

fn parse_css_length(raw: &str) -> Option<CssLength> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || matches!(s.as_str(), "auto" | "none" | "inherit" | "initial") {
        return None;
    }
    if s == "0" {
        return Some(CssLength::Px(0.0));
    }
    if let Some(n) = s.strip_suffix("rem").or_else(|| s.strip_suffix("em")) {
        let v = n.trim().parse::<f32>().ok()?;
        return v.is_finite().then_some(CssLength::Em(v));
    }
    if let Some(n) = s.strip_suffix("px") {
        let v = n.trim().parse::<f32>().ok()?;
        return v.is_finite().then_some(CssLength::Px(v));
    }
    if let Some(n) = s.strip_suffix("pt") {
        let v = n.trim().parse::<f32>().ok()?;
        return v.is_finite().then_some(CssLength::Px(v * (4.0 / 3.0)));
    }
    if let Some(n) = s.strip_suffix('%') {
        let v = n.trim().parse::<f32>().ok()?;
        return v.is_finite().then_some(CssLength::Pct(v));
    }
    if let Some(n) = s.strip_suffix("ch") {
        let v = n.trim().parse::<f32>().ok()?;
        return v.is_finite().then_some(CssLength::Em(v * 0.55));
    }
    None
}

fn parse_css_line_height(raw: &str) -> Option<f32> {
    let s = raw.trim().to_ascii_lowercase();
    if s == "normal" {
        return Some(1.45);
    }
    let ratio = if let Some(n) = s.strip_suffix('%') {
        n.trim().parse::<f32>().ok()? / 100.0
    } else if let Some(n) = s.strip_suffix("rem").or_else(|| s.strip_suffix("em")) {
        n.trim().parse::<f32>().ok()?
    } else if let Some(n) = s.strip_suffix("px") {
        n.trim().parse::<f32>().ok()? / 16.0
    } else if let Some(n) = s.strip_suffix("pt") {
        n.trim().parse::<f32>().ok()? / 12.0
    } else {
        s.parse::<f32>().ok()?
    };
    ratio.is_finite().then_some(ratio.clamp(1.0, 2.6))
}

fn parse_css_font_size_mult(raw: &str) -> Option<f32> {
    let s = raw.trim().to_ascii_lowercase();
    let mult = match s.as_str() {
        "xx-small" => 0.72,
        "x-small" => 0.80,
        "small" | "smaller" => 0.88,
        "medium" => 1.0,
        "large" | "larger" => 1.15,
        "x-large" => 1.32,
        "xx-large" => 1.50,
        _ => {
            if let Some(n) = s.strip_suffix('%') {
                n.trim().parse::<f32>().ok()? / 100.0
            } else if let Some(n) = s.strip_suffix("rem").or_else(|| s.strip_suffix("em")) {
                n.trim().parse::<f32>().ok()?
            } else if let Some(n) = s.strip_suffix("px") {
                n.trim().parse::<f32>().ok()? / 16.0
            } else {
                let n = s.strip_suffix("pt")?;
                n.trim().parse::<f32>().ok()? / 12.0
            }
        }
    };
    mult.is_finite().then_some(mult.clamp(0.65, 1.85))
}

fn parse_css_letter_spacing_em(raw: &str) -> Option<f32> {
    let s = raw.trim().to_ascii_lowercase();
    if s == "normal" || s == "0" {
        return Some(0.0);
    }
    let em = if let Some(n) = s.strip_suffix("rem").or_else(|| s.strip_suffix("em")) {
        n.trim().parse::<f32>().ok()?
    } else if let Some(n) = s.strip_suffix("px") {
        n.trim().parse::<f32>().ok()? / 16.0
    } else {
        let n = s.strip_suffix("pt")?;
        n.trim().parse::<f32>().ok()? / 12.0
    };
    em.is_finite().then_some(em.clamp(-0.04, 0.35))
}

fn parse_css_text_align(raw: &str) -> Option<LiveTextAlign> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "left" | "start" => Some(LiveTextAlign::Left),
        "right" | "end" => Some(LiveTextAlign::Right),
        "center" => Some(LiveTextAlign::Center),
        "justify" => Some(LiveTextAlign::Justify),
        _ => None,
    }
}

fn apply_css_declarations(decls: &str, scope: SelectorScope, out: &mut CustomCssOverrides) {
    let text_scope = scope.body || scope.para;
    for raw_decl in decls.split(';') {
        let Some((k, v)) = raw_decl.split_once(':') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.split("!important").next().unwrap_or(v).trim();
        if val.is_empty() {
            continue;
        }
        match key.as_str() {
            "line-height" if text_scope => {
                if let Some(lh) = parse_css_line_height(val) {
                    out.line_height = Some(lh);
                }
            }
            "text-indent" if text_scope => {
                if let Some(len) = parse_css_length(val) {
                    out.text_indent = Some(len);
                }
            }
            "margin-bottom" if scope.para => {
                if let Some(len) = parse_css_length(val) {
                    out.margin_bottom = Some(len);
                }
            }
            "margin-left" if text_scope => {
                if let Some(len) = parse_css_length(val) {
                    out.margin_left = Some(len);
                }
            }
            "margin-right" if text_scope => {
                if let Some(len) = parse_css_length(val) {
                    out.margin_right = Some(len);
                }
            }
            "margin" if text_scope => {
                let toks: Vec<&str> = val.split_whitespace().collect();
                let (mb, mr, ml) = match toks.len() {
                    1 => (
                        parse_css_length(toks[0]),
                        parse_css_length(toks[0]),
                        parse_css_length(toks[0]),
                    ),
                    2 => (
                        parse_css_length(toks[0]),
                        parse_css_length(toks[1]),
                        parse_css_length(toks[1]),
                    ),
                    3 => (
                        parse_css_length(toks[2]),
                        parse_css_length(toks[1]),
                        parse_css_length(toks[1]),
                    ),
                    4.. => (
                        parse_css_length(toks[2]),
                        parse_css_length(toks[1]),
                        parse_css_length(toks[3]),
                    ),
                    _ => (None, None, None),
                };
                if scope.para
                    && let Some(b) = mb
                {
                    out.margin_bottom = Some(b);
                }
                if let Some(l) = ml {
                    out.margin_left = Some(l);
                }
                if let Some(r) = mr {
                    out.margin_right = Some(r);
                }
            }
            "text-align" => {
                if let Some(align) = parse_css_text_align(val) {
                    if text_scope {
                        out.text_align = Some(align);
                    }
                    if scope.heading {
                        out.heading_align = Some(align);
                    }
                }
            }
            "letter-spacing" if text_scope => {
                if let Some(em) = parse_css_letter_spacing_em(val) {
                    out.letter_spacing_em = Some(em);
                }
            }
            "font-size" => {
                if let Some(mult) = parse_css_font_size_mult(val) {
                    if text_scope {
                        out.font_size_mult = Some(mult);
                    }
                    if scope.code {
                        out.code_font_size_mult = Some(mult);
                    }
                }
            }
            "color" => {
                if let Some(rgb) = parse_css_color_rgb(val) {
                    if scope.body {
                        out.body_color = Some(rgb);
                    }
                    if scope.para {
                        out.para_color = Some(rgb);
                    }
                    if scope.heading {
                        out.heading_color = Some(rgb);
                    }
                    if scope.code {
                        out.code_color = Some(rgb);
                    }
                }
            }
            "background-color" | "background" => {
                if let Some(rgb) = parse_css_color_rgb(val) {
                    if scope.body {
                        out.body_bg = Some(rgb);
                    } else if scope.para {
                        out.para_bg = Some(rgb);
                    }
                    if scope.code {
                        out.code_bg = Some(rgb);
                    }
                }
            }
            _ => {}
        }
    }
}

fn find_matching_brace(s: &str) -> Option<usize> {
    let mut depth = 1usize;
    for (idx, b) in s.bytes().enumerate() {
        match b {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

const MAX_CSS_BLOCK_DEPTH: usize = 32;

fn parse_css_blocks(css: &str, out: &mut CustomCssOverrides) {
    parse_css_blocks_inner(css, out, 0);
}

fn parse_css_blocks_inner(css: &str, out: &mut CustomCssOverrides, depth: usize) {
    if depth >= MAX_CSS_BLOCK_DEPTH {
        return;
    }
    let mut rest = css.trim();
    if rest.is_empty() {
        return;
    }
    if !rest.contains('{') {
        apply_css_declarations(
            rest,
            SelectorScope {
                body: true,
                para: true,
                heading: false,
                code: false,
            },
            out,
        );
        return;
    }

    while let Some(open) = rest.find('{') {
        let sel = rest[..open].trim();
        let after_open = &rest[open + 1..];
        let sel_lower = sel.to_ascii_lowercase();
        if sel_lower.starts_with("@media") || sel_lower.starts_with("@supports") {
            if let Some(close) = find_matching_brace(after_open) {
                parse_css_blocks_inner(&after_open[..close], out, depth + 1);
                rest = after_open[close + 1..].trim_start();
            } else {
                parse_css_blocks_inner(after_open, out, depth + 1);
                break;
            }
            continue;
        }
        if sel_lower.starts_with("@font-face") || sel_lower.starts_with("@keyframes") {
            if let Some(close) = find_matching_brace(after_open) {
                rest = after_open[close + 1..].trim_start();
            } else {
                break;
            }
            continue;
        }

        // Support live unclosed blocks while the user is actively typing in the CSS editor
        let (body, next_rest) = if let Some(close) = after_open.find('}') {
            (&after_open[..close], after_open[close + 1..].trim_start())
        } else {
            (after_open, "")
        };
        let scope = classify_css_selector_list(sel);
        if scope.body || scope.para || scope.heading || scope.code {
            apply_css_declarations(body, scope, out);
        }
        rest = next_rest;
    }
}

pub fn parse_custom_css_overrides(raw: &str) -> CustomCssOverrides {
    let sanitized = sanitize_custom_css(raw);
    if sanitized.is_empty() {
        return CustomCssOverrides::default();
    }
    let stripped = strip_css_comments(&sanitized);
    let mut overrides = CustomCssOverrides::default();
    parse_css_blocks(&stripped, &mut overrides);
    overrides
}
