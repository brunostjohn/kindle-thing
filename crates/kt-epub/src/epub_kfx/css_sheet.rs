use super::CssCache;
use super::css_parse::{CssProps, parse_css_declarations_with_base};
use crate::epub_rich::{FontFaceSpec, contains_ascii_ignore_case, extract_font_face_declarations};
use kt_core::dom_util::dom_attr;
use kt_core::text::strip_css_comments;
use kt_core::zip_util::{read_zip_entry, resolve_zip_relative};
use markup5ever_rcdom::{Handle, NodeData};
use rustc_hash::FxHashMap;
use std::fs::File;

#[derive(Default)]
pub(super) struct CssSheet {
    by_tag: FxHashMap<String, CssProps>,
    by_class: FxHashMap<String, CssProps>,
    by_tag_class: FxHashMap<String, FxHashMap<String, CssProps>>,
    by_id: FxHashMap<String, CssProps>,
}

impl CssSheet {
    pub(super) fn is_empty(&self) -> bool {
        self.by_tag.is_empty()
            && self.by_class.is_empty()
            && self.by_tag_class.is_empty()
            && self.by_id.is_empty()
    }

    pub(super) fn parse_css(&mut self, css: &str) {
        self.parse_css_with_base(css, None);
    }

    pub(super) fn parse_css_with_base(&mut self, css: &str, base_path: Option<&str>) {
        let stripped = strip_css_comments(css);
        let s: &str = &stripped;
        let bytes = s.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            // Skip @-rules like @media, @font-face, @page
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            if bytes[i] == b'@' {
                // Skip until matching '}' or ';'
                let mut depth = 0i32;
                while i < bytes.len() {
                    if bytes[i] == b';' && depth == 0 {
                        i += 1;
                        break;
                    }
                    if bytes[i] == b'{' {
                        depth += 1;
                    } else if bytes[i] == b'}' {
                        depth -= 1;
                        if depth <= 0 {
                            i += 1;
                            break;
                        }
                    }
                    i += 1;
                }
                continue;
            }
            let Some(brace_rel) = s[i..].find('{') else {
                break;
            };
            let sel_str = &s[i..i + brace_rel];
            let body_start = i + brace_rel + 1;
            let Some(end_rel) = s[body_start..].find('}') else {
                break;
            };
            let body_str = &s[body_start..body_start + end_rel];
            i = body_start + end_rel + 1;

            let props = parse_css_declarations_with_base(body_str, base_path);
            for raw_sel in sel_str.split(',') {
                let sel = raw_sel.trim();
                if sel.is_empty() || sel.contains(' ') || sel.contains('>') {
                    continue;
                }
                // Handle ::first-letter drop caps and ::first-line small-caps rules
                if let Some((base_sel, pseudo)) = sel.split_once(':') {
                    let pseudo_clean = pseudo.trim_start_matches(':');
                    let base_sel = base_sel.trim();
                    let mut pseudo_props = CssProps::default();
                    if pseudo_clean.eq_ignore_ascii_case("first-letter")
                        && (props.rich.as_deref().is_some_and(|r| r.float_sid.is_some())
                            || props.font_size_milli.is_some_and(|fs| fs >= 1500))
                    {
                        let r = pseudo_props.rich_mut();
                        r.dropcap_lines = Some(3);
                        r.dropcap_chars = Some(1);
                    } else if pseudo_clean.eq_ignore_ascii_case("first-line")
                        && props
                            .rich
                            .as_deref()
                            .is_some_and(|r| r.small_caps.is_some())
                    {
                        pseudo_props.first_line_small_caps = true;
                    } else {
                        continue;
                    }
                    self.insert_selector_props(base_sel, &pseudo_props);
                    continue;
                }
                self.insert_selector_props(sel, &props);
            }
        }
    }

    fn insert_selector_props(&mut self, sel: &str, props: &CssProps) {
        if let Some(id) = sel.strip_prefix('#') {
            self.by_id.entry(id.to_owned()).or_default().merge(props);
        } else if let Some(cls) = sel.strip_prefix('.') {
            self.by_class
                .entry(cls.to_owned())
                .or_default()
                .merge(props);
        } else if let Some((tag, cls)) = sel.split_once('.') {
            self.by_tag_class
                .entry(tag.to_ascii_lowercase())
                .or_default()
                .entry(cls.to_owned())
                .or_default()
                .merge(props);
        } else if !sel.is_empty() {
            self.by_tag
                .entry(sel.to_ascii_lowercase())
                .or_default()
                .merge(props);
        }
    }
}

pub(super) enum CssLayer<'a> {
    Borrowed(&'a CssSheet),
    Owned(CssSheet),
}

impl<'a> CssLayer<'a> {
    #[inline]
    fn sheet(&self) -> &CssSheet {
        match self {
            Self::Borrowed(s) => s,
            Self::Owned(s) => s,
        }
    }
}

#[derive(Default)]
pub(super) struct ChapterCss<'a> {
    pub(super) layers: Vec<CssLayer<'a>>,
}

impl<'a> ChapterCss<'a> {
    pub(super) fn resolve(
        &self,
        tag: &str,
        classes: &[&str],
        id: Option<&str>,
        inline_style: Option<&str>,
        doc_path: &str,
    ) -> CssProps {
        let mut out = CssProps::default();
        if self.layers.len() == 1 {
            let s = self.layers[0].sheet();
            if let Some(p) = s.by_tag.get(tag) {
                out.merge(p);
            }
            if !classes.is_empty() {
                let tag_map = s.by_tag_class.get(tag);
                for cls in classes {
                    if let Some(p) = s.by_class.get(*cls) {
                        out.merge(p);
                    }
                    if let Some(p) = tag_map.and_then(|m| m.get(*cls)) {
                        out.merge(p);
                    }
                }
            }
            if let Some(id) = id
                && let Some(p) = s.by_id.get(id)
            {
                out.merge(p);
            }
        } else if !self.layers.is_empty() {
            for layer in &self.layers {
                if let Some(p) = layer.sheet().by_tag.get(tag) {
                    out.merge(p);
                }
            }
            for cls in classes {
                for layer in &self.layers {
                    if let Some(p) = layer.sheet().by_class.get(*cls) {
                        out.merge(p);
                    }
                }
                for layer in &self.layers {
                    if let Some(p) = layer
                        .sheet()
                        .by_tag_class
                        .get(tag)
                        .and_then(|m| m.get(*cls))
                    {
                        out.merge(p);
                    }
                }
            }
            if let Some(id) = id {
                for layer in &self.layers {
                    if let Some(p) = layer.sheet().by_id.get(id) {
                        out.merge(p);
                    }
                }
            }
        }
        if let Some(inline) = inline_style {
            out.merge(&parse_css_declarations_with_base(inline, Some(doc_path)));
        }
        out
    }
}

pub(super) struct ClassesBuf<'a> {
    inline: [&'a str; 8],
    len: usize,
    overflow: Vec<&'a str>,
}

impl<'a> ClassesBuf<'a> {
    pub(super) fn from_attr(attr: Option<&'a str>) -> Self {
        let mut buf = Self {
            inline: [""; 8],
            len: 0,
            overflow: Vec::new(),
        };
        if let Some(s) = attr {
            for tok in s.split_whitespace() {
                buf.push(tok);
            }
        }
        buf
    }

    pub(super) fn push(&mut self, cls: &'a str) {
        if !self.overflow.is_empty() {
            self.overflow.push(cls);
        } else if self.len < 8 {
            self.inline[self.len] = cls;
            self.len += 1;
        } else {
            self.overflow.reserve(12);
            self.overflow.extend_from_slice(&self.inline);
            self.overflow.push(cls);
        }
    }

    pub(super) fn as_slice(&self) -> &[&'a str] {
        if self.overflow.is_empty() {
            &self.inline[..self.len]
        } else {
            &self.overflow
        }
    }
}

#[inline]
pub(super) fn elem_attr(node: &Handle, attr_name: &str) -> Option<String> {
    dom_attr(node, attr_name)
}

pub(super) fn elem_tag_eq(node: &Handle, expected: &str) -> bool {
    if let NodeData::Element { name, .. } = &node.data {
        name.local.as_ref().eq_ignore_ascii_case(expected)
    } else {
        false
    }
}

pub(super) fn collect_chapter_css<'a>(
    root: &Handle,
    doc_path: &str,
    archive: &mut zip::ZipArchive<File>,
    css_cache: &'a CssCache,
    chapter_css: &mut ChapterCss<'a>,
    font_specs: &mut Vec<FontFaceSpec>,
) {
    let mut stack = vec![root.clone()];
    while let Some(node) = stack.pop() {
        if let NodeData::Element { name, attrs, .. } = &node.data {
            let tag = name.local.as_ref();
            if tag.eq_ignore_ascii_case("link") {
                let css_href = {
                    let attrs_ref = attrs.borrow();
                    let mut is_stylesheet = false;
                    let mut href: Option<&str> = None;
                    for a in attrs_ref.iter() {
                        let local = a.name.local.as_ref();
                        if local.eq_ignore_ascii_case("rel") {
                            is_stylesheet = contains_ascii_ignore_case(&a.value, "stylesheet");
                        } else if href.is_none() && local.eq_ignore_ascii_case("href") {
                            href = Some(&a.value);
                        }
                    }
                    if is_stylesheet {
                        href.map(str::to_owned)
                    } else {
                        None
                    }
                };
                if let Some(href) = css_href {
                    let css_path = resolve_zip_relative(doc_path, &href);
                    if let Some((cached_sheet, cached_fonts)) = css_cache.get(&css_path) {
                        font_specs.extend(cached_fonts.iter().cloned());
                        if !cached_sheet.is_empty() {
                            chapter_css.layers.push(CssLayer::Borrowed(cached_sheet));
                        }
                    } else if let Some(bytes) = read_zip_entry(archive, &css_path) {
                        let css_text = String::from_utf8_lossy(&bytes);
                        font_specs.extend(extract_font_face_declarations(&css_text, &css_path));
                        let mut sheet = CssSheet::default();
                        sheet.parse_css_with_base(&css_text, Some(&css_path));
                        if !sheet.is_empty() {
                            chapter_css.layers.push(CssLayer::Owned(sheet));
                        }
                    }
                }
                continue;
            }
            if tag.eq_ignore_ascii_case("style") {
                let mut css = String::new();
                collect_plain_text(&node, &mut css);
                font_specs.extend(extract_font_face_declarations(&css, doc_path));
                let mut sheet = CssSheet::default();
                sheet.parse_css_with_base(&css, Some(doc_path));
                if !sheet.is_empty() {
                    chapter_css.layers.push(CssLayer::Owned(sheet));
                }
                continue;
            }
        }
        for child in node.children.borrow().iter().rev() {
            stack.push(child.clone());
        }
    }
}

pub(super) fn collect_plain_text(root: &Handle, out: &mut String) {
    let mut stack = vec![root.clone()];
    while let Some(node) = stack.pop() {
        match &node.data {
            NodeData::Text { contents } => out.push_str(&contents.borrow()),
            NodeData::Element { .. } | NodeData::Document => {
                for child in node.children.borrow().iter().rev() {
                    stack.push(child.clone());
                }
            }
            _ => {}
        }
    }
}
