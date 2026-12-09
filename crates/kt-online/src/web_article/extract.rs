//! Readability-style HTML metadata extraction and main-article candidate scoring.

use super::serialize::{SerializeCtx, serialize_clean_article};
use anyhow::{Result, bail};
use kt_core::{
    doc_format::{NormalizedBook, NormalizedChapter, NormalizedImage},
    dom_util::{dom_attr, dom_tag, parse_html_dom},
    image_sniff::{decode_data_image_uri, sniff_image_mime_and_ext},
    text::{collapse_whitespace, xml_escape},
};
use markup5ever_rcdom::{Handle, NodeData};
use std::collections::HashMap;
use url::Url;

/// Offline pure-Rust Readability-style HTML article extractor.
pub fn extract_web_article_from_html(
    html: &str,
    base_url: Option<&Url>,
    fallback_title: &str,
) -> Result<NormalizedBook> {
    let (book, _, _) = extract_article_dom(html, base_url, fallback_title)?;
    Ok(book)
}

#[derive(Default)]
struct WebMeta {
    title: Option<String>,
    author: Option<String>,
    publisher: Option<String>,
    description: Option<String>,
    date: Option<String>,
    og_image: Option<String>,
    lang: Option<String>,
    rtl: bool,
}

pub(super) type ExtractedArticleDom = (NormalizedBook, Vec<(String, String)>, Option<String>);

pub(super) fn extract_article_dom(
    html: &str,
    base_url: Option<&Url>,
    fallback_title: &str,
) -> Result<ExtractedArticleDom> {
    let dom = parse_html_dom(html);

    let mut meta = WebMeta::default();
    collect_web_meta(&dom.document, &mut meta);

    let title = meta
        .title
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback_title.to_owned());
    let lang = meta.lang.unwrap_or_else(|| "en".into());
    let rtl = meta.rtl
        || matches!(
            lang.split(['-', '_']).next().unwrap_or(""),
            "ar" | "he" | "fa" | "iw"
        );

    let root_node = select_main_article_node(&dom.document).unwrap_or_else(|| dom.document.clone());

    let mut images = Vec::new();
    let mut cover_href = None;
    let mut pending_urls: Vec<(String, String)> = Vec::new();
    let mut url_to_placeholder: HashMap<String, String> = HashMap::new();
    let mut body = format!("<h1>{}</h1>\n", xml_escape(&title));

    let mut byline_parts = Vec::new();
    if let Some(ref a) = meta.author {
        byline_parts.push(a.clone());
    }
    if let Some(ref p) = meta.publisher {
        byline_parts.push(p.clone());
    }
    if let Some(ref d) = meta.date {
        byline_parts.push(d.clone());
    }
    if !byline_parts.is_empty() {
        body.push_str(&format!(
            "<p class=\"epigraph\">{}</p>\n<hr/>\n",
            xml_escape(&byline_parts.join(" · "))
        ));
    }

    let mut ctx = SerializeCtx {
        base_url,
        images: &mut images,
        cover_href: &mut cover_href,
        pending_urls: &mut pending_urls,
        url_to_placeholder: &mut url_to_placeholder,
        first_para_done: false,
        title_lower: title.to_ascii_lowercase(),
    };
    serialize_clean_article(&root_node, &mut body, &mut ctx);

    let resolved_og = meta.og_image.and_then(|raw| {
        if let Some(bytes) = decode_data_image_uri(&raw)
            && let Some((mime, ext)) = sniff_image_mime_and_ext(&bytes)
        {
            let href = format!("images/web_{}.{ext}", ctx.images.len());
            if ctx.cover_href.is_none() {
                *ctx.cover_href = Some(href.clone());
            }
            ctx.images.push(NormalizedImage {
                href,
                mime: mime.to_owned(),
                bytes,
            });
            return None;
        }
        resolve_url(base_url, &raw)
    });

    if body.trim().is_empty() {
        bail!("Couldn't extract readable article content from that page.");
    }

    let book = NormalizedBook {
        title: title.clone(),
        authors: meta.author.into_iter().collect(),
        language: lang,
        rtl,
        publisher: meta.publisher,
        description: meta.description,
        issue_date: meta.date,
        cover_href,
        images,
        chapters: vec![NormalizedChapter {
            title,
            href: "ch0.xhtml".into(),
            body_xhtml: body,
        }],
        ..Default::default()
    };
    Ok((book, pending_urls, resolved_og))
}

pub(super) fn resolve_url(base: Option<&Url>, raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() || t.starts_with("javascript:") || t.starts_with("data:") {
        return None;
    }
    if let Ok(u) = Url::parse(t) {
        return Some(u.into());
    }
    base.and_then(|b| b.join(t).ok()).map(String::from)
}

pub(super) fn collect_text(node: &Handle, out: &mut String) {
    match &node.data {
        NodeData::Text { contents } => out.push_str(&contents.borrow()),
        NodeData::Element { .. } => {
            if let Some(t) = dom_tag(node)
                && matches!(t.as_str(), "script" | "style" | "noscript")
            {
                return;
            }
            for ch in node.children.borrow().iter() {
                collect_text(ch, out);
            }
        }
        _ => {
            for ch in node.children.borrow().iter() {
                collect_text(ch, out);
            }
        }
    }
}

fn collect_web_meta(node: &Handle, meta: &mut WebMeta) {
    if let Some(tag) = dom_tag(node) {
        match tag.as_str() {
            "html" => {
                if let Some(l) = dom_attr(node, "lang")
                    && !l.trim().is_empty()
                {
                    meta.lang = Some(l.trim().to_owned());
                }
                if dom_attr(node, "dir").is_some_and(|d| d.eq_ignore_ascii_case("rtl")) {
                    meta.rtl = true;
                }
            }
            "title" if meta.title.is_none() => {
                let mut t = String::new();
                collect_text(node, &mut t);
                let clean = collapse_whitespace(&t);
                if !clean.is_empty() {
                    meta.title = Some(clean);
                }
            }
            "meta" => {
                let name = dom_attr(node, "name")
                    .or_else(|| dom_attr(node, "property"))
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let content = dom_attr(node, "content").unwrap_or_default();
                let val = content.trim();
                if !val.is_empty() {
                    match name.as_str() {
                        "og:title" | "twitter:title" => meta.title = Some(val.to_owned()),
                        "author" | "article:author" | "parsely-author" if meta.author.is_none() => {
                            meta.author = Some(val.to_owned());
                        }
                        "og:site_name" if meta.publisher.is_none() => {
                            meta.publisher = Some(val.to_owned());
                        }
                        "og:description" | "description" if meta.description.is_none() => {
                            meta.description = Some(val.to_owned());
                        }
                        "article:published_time" | "date" | "pubdate" if meta.date.is_none() => {
                            meta.date = Some(val.chars().take(10).collect());
                        }
                        "og:image" | "twitter:image" if meta.og_image.is_none() => {
                            meta.og_image = Some(val.to_owned());
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    for ch in node.children.borrow().iter() {
        collect_web_meta(ch, meta);
    }
}

pub(super) fn is_boilerplate_node(node: &Handle, inside_article: bool) -> bool {
    let Some(tag) = dom_tag(node) else {
        return false;
    };
    if matches!(
        tag.as_str(),
        "script"
            | "style"
            | "noscript"
            | "nav"
            | "footer"
            | "form"
            | "iframe"
            | "button"
            | "input"
            | "select"
            | "textarea"
            | "template"
    ) {
        return true;
    }
    if tag == "header" && !inside_article {
        return true;
    }
    let marker = format!(
        "{} {}",
        dom_attr(node, "class").unwrap_or_default(),
        dom_attr(node, "id").unwrap_or_default()
    )
    .to_ascii_lowercase();
    const NOISE: &[&str] = &[
        "cookie",
        "consent",
        "navbar",
        "nav-bar",
        "sidebar",
        "share-",
        "social",
        "comment",
        "related-post",
        "newsletter",
        "subscribe",
        "advert",
        "sponsored",
        "promo",
        "modal",
        "breadcrumb",
        "menu",
    ];
    NOISE.iter().any(|k| marker.contains(k))
}

fn select_main_article_node(doc: &Handle) -> Option<Handle> {
    let mut best: Option<(i64, Handle)> = None;
    let mut body_fallback: Option<Handle> = None;
    score_candidates(doc, &mut best, &mut body_fallback);
    best.map(|(_, h)| h).or(body_fallback)
}

fn score_candidates(node: &Handle, best: &mut Option<(i64, Handle)>, body: &mut Option<Handle>) {
    if let Some(tag) = dom_tag(node) {
        if tag == "body" {
            *body = Some(node.clone());
        }
        if is_boilerplate_node(node, false) {
            return;
        }
        if matches!(tag.as_str(), "article" | "main" | "section" | "div") {
            let (prose_chars, para_count, link_chars) = measure_prose(node);
            if prose_chars >= 160 {
                let tag_bonus = match tag.as_str() {
                    "article" => 500,
                    "main" => 350,
                    "section" => 100,
                    _ => 0,
                };
                let link_density_penalty = (link_chars * 100)
                    .checked_div(prose_chars)
                    .unwrap_or(0)
                    .saturating_mul(6);
                let score = (prose_chars as i64) + (para_count as i64) * 60 + tag_bonus
                    - (link_density_penalty as i64);
                if best.as_ref().is_none_or(|(s, _)| score > *s) {
                    *best = Some((score, node.clone()));
                }
            }
        }
    }
    for ch in node.children.borrow().iter() {
        score_candidates(ch, best, body);
    }
}

fn measure_prose(node: &Handle) -> (usize, usize, usize) {
    let mut prose = 0usize;
    let mut paras = 0usize;
    let mut links = 0usize;
    fn walk(n: &Handle, in_link: bool, prose: &mut usize, paras: &mut usize, links: &mut usize) {
        if is_boilerplate_node(n, true) {
            return;
        }
        match &n.data {
            NodeData::Text { contents } => {
                let len = contents
                    .borrow()
                    .split_whitespace()
                    .map(str::len)
                    .sum::<usize>();
                *prose += len;
                if in_link {
                    *links += len;
                }
            }
            NodeData::Element { .. } => {
                let tag = dom_tag(n).unwrap_or_default();
                if tag == "p" {
                    *paras += 1;
                }
                let next_link = in_link || tag == "a";
                for ch in n.children.borrow().iter() {
                    walk(ch, next_link, prose, paras, links);
                }
            }
            _ => {
                for ch in n.children.borrow().iter() {
                    walk(ch, in_link, prose, paras, links);
                }
            }
        }
    }
    walk(node, false, &mut prose, &mut paras, &mut links);
    (prose, paras, links)
}
