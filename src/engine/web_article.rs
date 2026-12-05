use crate::engine::doc_formats::{
    MAX_EMBEDDED_IMAGE_BYTES, NormalizedBook, NormalizedChapter, NormalizedImage,
    decode_data_image_uri, decode_text_bytes, sniff_image_mime_and_ext, xml_escape,
};
use anyhow::{Context, Result, bail};
use html5ever::{ParseOpts, parse_document, tendril::TendrilSink as _};
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use std::{
    collections::HashMap,
    io::{Cursor, Read as _},
    net::IpAddr,
    time::Duration,
};
use url::Url;

const MAX_HTML_BYTES: u64 = 16 * 1024 * 1024;
const MAX_WEB_IMAGES: usize = 60;
const USER_AGENT: &str = concat!(
    "KindleThing/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/brunostjohn/kindle-thing)"
);

/// Validate that a URL is public `http(s)` and does not target loopback, private, or link-local hosts.
pub fn validate_public_http_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw.trim()).context("Enter a valid http:// or https:// article URL.")?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!("Only http:// and https:// article URLs are supported.");
    }
    let host = url
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("Article URL is missing a host name."))?;
    let host_lower = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if host_lower == "localhost"
        || host_lower.ends_with(".localhost")
        || host_lower.ends_with(".local")
        || host_lower.ends_with(".internal")
    {
        bail!("Private or local network URLs cannot be fetched.");
    }
    if let Ok(ip) = host_lower.parse::<IpAddr>() {
        let forbidden = match ip {
            IpAddr::V4(v4) => {
                v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local()
                    || v4.is_unspecified()
                    || v4.is_broadcast()
                    || v4.is_multicast()
            }
            IpAddr::V6(v6) => {
                v6.is_loopback()
                    || v6.is_unspecified()
                    || v6.is_multicast()
                    || (v6.segments()[0] & 0xfe00) == 0xfc00
                    || (v6.segments()[0] & 0xffc0) == 0xfe80
            }
        };
        if forbidden {
            bail!("Private or local network IP addresses cannot be fetched.");
        }
    }
    Ok(url)
}

/// Fetch a public web article URL, run Readability-style main-article extraction, download inline
/// images & cover art, and return a `NormalizedBook` ready for Enhanced-Typesetting KFX + sidecars!
pub fn fetch_web_article_as_book<F>(article_url: &str, mut progress: F) -> Result<NormalizedBook>
where
    F: FnMut(&str, f32),
{
    let url = validate_public_http_url(article_url)?;
    progress("Downloading web article…", 0.05);

    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        .timeout_connect(Some(Duration::from_secs(10)))
        .user_agent(USER_AGENT)
        .build();
    let agent: ureq::Agent = config.into();

    let mut resp = agent
        .get(url.as_str())
        .call()
        .with_context(|| format!("Couldn't fetch {article_url}"))?;
    let mut raw = Vec::new();
    resp.body_mut()
        .as_reader()
        .take(MAX_HTML_BYTES)
        .read_to_end(&mut raw)?;
    let html = decode_text_bytes(&raw);

    progress("Extracting clean article text & structure…", 0.25);
    let fallback_title = url
        .path_segments()
        .and_then(|mut s| s.rfind(|seg| !seg.is_empty()))
        .unwrap_or_else(|| url.host_str().unwrap_or("Web Article"))
        .replace(['-', '_'], " ");

    let (mut book, pending_urls, og_image_url) =
        extract_article_dom(&html, Some(&url), &fallback_title)?;

    // Download referenced remote article images (plus og:image cover if present)
    let mut all_urls = pending_urls;
    if let Some(og) = og_image_url.as_ref()
        && !all_urls.iter().any(|(_, u)| u == og)
    {
        all_urls.push(("__og_cover__".into(), og.clone()));
    }
    let total_imgs = all_urls.len().min(MAX_WEB_IMAGES);
    for (idx, (placeholder_href, img_url)) in all_urls.into_iter().take(MAX_WEB_IMAGES).enumerate()
    {
        if validate_public_http_url(&img_url).is_err() {
            continue;
        }
        progress(
            &format!("Downloading image {} of {total_imgs}…", idx + 1),
            0.30 + 0.65 * (idx as f32 / total_imgs.max(1) as f32),
        );
        let Ok(mut r) = agent.get(&img_url).call() else {
            continue;
        };
        let mut bytes = Vec::new();
        if r.body_mut()
            .as_reader()
            .take(MAX_EMBEDDED_IMAGE_BYTES)
            .read_to_end(&mut bytes)
            .is_err()
        {
            continue;
        }
        let Some((mime, ext)) = sniff_image_mime_and_ext(&bytes) else {
            continue;
        };
        let real_href = format!("images/web_{}.{}", book.images.len(), ext);
        if placeholder_href == "__og_cover__" {
            if book.cover_href.is_none() {
                book.cover_href = Some(real_href.clone());
            }
        } else {
            for ch in &mut book.chapters {
                ch.body_xhtml = ch.body_xhtml.replace(&placeholder_href, &real_href);
            }
            if book.cover_href.is_none() {
                book.cover_href = Some(real_href.clone());
            }
        }
        book.images.push(NormalizedImage {
            href: real_href,
            mime: mime.to_owned(),
            bytes,
        });
    }

    // Strip any unresolved remote placeholder `<img>` tags cleanly
    for ch in &mut book.chapters {
        while let Some(pos) = ch.body_xhtml.find("<img src=\"__pending_web_img_") {
            if let Some(end) = ch.body_xhtml[pos..].find("/>") {
                ch.body_xhtml.replace_range(pos..pos + end + 2, "");
            } else {
                break;
            }
        }
    }

    progress("Web article extracted", 1.0);
    Ok(book)
}

/// Offline pure-Rust Readability-style HTML article extractor.
#[cfg_attr(not(test), allow(dead_code))]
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

type ExtractedArticleDom = (NormalizedBook, Vec<(String, String)>, Option<String>);

fn extract_article_dom(
    html: &str,
    base_url: Option<&Url>,
    fallback_title: &str,
) -> Result<ExtractedArticleDom> {
    let dom = parse_document(RcDom::default(), ParseOpts::default())
        .from_utf8()
        .read_from(&mut Cursor::new(html.as_bytes()))
        .context("Couldn't parse article HTML.")?;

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

fn resolve_url(base: Option<&Url>, raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() || t.starts_with("javascript:") || t.starts_with("data:") {
        return None;
    }
    if let Ok(u) = Url::parse(t) {
        return Some(u.into());
    }
    base.and_then(|b| b.join(t).ok()).map(String::from)
}

fn elem_name(node: &Handle) -> Option<String> {
    match &node.data {
        NodeData::Element { name, .. } => Some(name.local.as_ref().to_ascii_lowercase()),
        _ => None,
    }
}

fn elem_attr(node: &Handle, key: &str) -> Option<String> {
    match &node.data {
        NodeData::Element { attrs, .. } => attrs
            .borrow()
            .iter()
            .find(|a| a.name.local.as_ref().eq_ignore_ascii_case(key))
            .map(|a| a.value.to_string()),
        _ => None,
    }
}

fn collect_text(node: &Handle, out: &mut String) {
    match &node.data {
        NodeData::Text { contents } => out.push_str(&contents.borrow()),
        NodeData::Element { .. } => {
            if let Some(t) = elem_name(node)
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
    if let Some(tag) = elem_name(node) {
        match tag.as_str() {
            "html" => {
                if let Some(l) = elem_attr(node, "lang")
                    && !l.trim().is_empty()
                {
                    meta.lang = Some(l.trim().to_owned());
                }
                if elem_attr(node, "dir").is_some_and(|d| d.eq_ignore_ascii_case("rtl")) {
                    meta.rtl = true;
                }
            }
            "title" if meta.title.is_none() => {
                let mut t = String::new();
                collect_text(node, &mut t);
                let clean = t.split_whitespace().collect::<Vec<_>>().join(" ");
                if !clean.is_empty() {
                    meta.title = Some(clean);
                }
            }
            "meta" => {
                let name = elem_attr(node, "name")
                    .or_else(|| elem_attr(node, "property"))
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let content = elem_attr(node, "content").unwrap_or_default();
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

fn is_boilerplate_node(node: &Handle, inside_article: bool) -> bool {
    let Some(tag) = elem_name(node) else {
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
        elem_attr(node, "class").unwrap_or_default(),
        elem_attr(node, "id").unwrap_or_default()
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
    if let Some(tag) = elem_name(node) {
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
                let tag = elem_name(n).unwrap_or_default();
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

struct SerializeCtx<'a> {
    base_url: Option<&'a Url>,
    images: &'a mut Vec<NormalizedImage>,
    cover_href: &'a mut Option<String>,
    pending_urls: &'a mut Vec<(String, String)>,
    url_to_placeholder: &'a mut HashMap<String, String>,
    first_para_done: bool,
    title_lower: String,
}

fn serialize_clean_article(node: &Handle, out: &mut String, ctx: &mut SerializeCtx<'_>) {
    match &node.data {
        NodeData::Text { contents } => {
            out.push_str(&xml_escape(&contents.borrow()));
        }
        NodeData::Element { attrs, .. } => {
            let Some(tag) = elem_name(node) else {
                return;
            };
            if is_boilerplate_node(node, true) {
                return;
            }
            if tag == "img" {
                let raw_src = elem_attr(node, "src")
                    .or_else(|| elem_attr(node, "data-src"))
                    .or_else(|| elem_attr(node, "data-original"))
                    .or_else(|| {
                        elem_attr(node, "srcset").and_then(|s| {
                            s.split(',')
                                .next()
                                .map(|p| p.split_whitespace().next().unwrap_or("").to_owned())
                        })
                    })
                    .unwrap_or_default();
                let alt = elem_attr(node, "alt").unwrap_or_default();
                if let Some(bytes) = decode_data_image_uri(&raw_src)
                    && let Some((mime, ext)) = sniff_image_mime_and_ext(&bytes)
                {
                    let href = format!("images/web_{}.{ext}", ctx.images.len());
                    if ctx.cover_href.is_none() {
                        *ctx.cover_href = Some(href.clone());
                    }
                    ctx.images.push(NormalizedImage {
                        href: href.clone(),
                        mime: mime.to_owned(),
                        bytes,
                    });
                    out.push_str(&format!(
                        "<img src=\"{}\" alt=\"{}\"/>",
                        xml_escape(&href),
                        xml_escape(&alt)
                    ));
                } else if let Some(abs_url) = resolve_url(ctx.base_url, &raw_src) {
                    let placeholder = ctx
                        .url_to_placeholder
                        .entry(abs_url.clone())
                        .or_insert_with(|| {
                            let idx = ctx.pending_urls.len();
                            let ph = format!("__pending_web_img_{idx}__");
                            ctx.pending_urls.push((ph.clone(), abs_url));
                            ph
                        })
                        .clone();
                    out.push_str(&format!(
                        "<img src=\"{}\" alt=\"{}\"/>",
                        xml_escape(&placeholder),
                        xml_escape(&alt)
                    ));
                }
                return;
            }
            // Skip duplicate H1 matching the article title we already emitted
            if tag == "h1" {
                let mut t = String::new();
                collect_text(node, &mut t);
                if t.split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_ascii_lowercase()
                    == ctx.title_lower
                {
                    return;
                }
            }
            if matches!(tag.as_str(), "br" | "hr") {
                out.push_str(&format!("<{tag}/>"));
                return;
            }
            // Pass through rich KFX-compatible elements & standard semantic containers
            let keep = matches!(
                tag.as_str(),
                "p" | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "blockquote"
                    | "pre"
                    | "code"
                    | "ul"
                    | "ol"
                    | "li"
                    | "table"
                    | "thead"
                    | "tbody"
                    | "tr"
                    | "th"
                    | "td"
                    | "caption"
                    | "figure"
                    | "figcaption"
                    | "aside"
                    | "a"
                    | "strong"
                    | "b"
                    | "em"
                    | "i"
                    | "u"
                    | "s"
                    | "del"
                    | "sup"
                    | "sub"
                    | "ruby"
                    | "rb"
                    | "rt"
                    | "rp"
                    | "svg"
                    | "path"
                    | "rect"
                    | "circle"
                    | "ellipse"
                    | "line"
                    | "polygon"
                    | "polyline"
                    | "g"
                    | "math"
                    | "mi"
                    | "mn"
                    | "mo"
                    | "msup"
                    | "msub"
                    | "mfrac"
                    | "msqrt"
                    | "mrow"
                    | "mtext"
                    | "bdi"
                    | "bdo"
            );
            if keep {
                let mut open = format!("<{tag}");
                if tag == "p" && !ctx.first_para_done {
                    let mut txt = String::new();
                    collect_text(node, &mut txt);
                    if txt.trim().len() >= 40 {
                        open.push_str(" class=\"chapter-lead\"");
                        ctx.first_para_done = true;
                    }
                }
                for attr in attrs.borrow().iter() {
                    let k = attr.name.local.as_ref();
                    let keep_attr = matches!(
                        k,
                        "id" | "href"
                            | "colspan"
                            | "rowspan"
                            | "dir"
                            | "lang"
                            | "type"
                            | "role"
                            | "display"
                            | "viewBox"
                            | "width"
                            | "height"
                            | "d"
                            | "x"
                            | "y"
                            | "cx"
                            | "cy"
                            | "r"
                            | "rx"
                            | "ry"
                            | "x1"
                            | "y1"
                            | "x2"
                            | "y2"
                            | "points"
                            | "fill"
                            | "stroke"
                            | "stroke-width"
                    );
                    if keep_attr {
                        let attr_name = if attr.name.ns.as_ref() == "http://www.idpf.org/2007/ops"
                            && k == "type"
                        {
                            "epub:type"
                        } else {
                            k
                        };
                        open.push_str(&format!(" {attr_name}=\"{}\"", xml_escape(&attr.value)));
                    }
                }
                open.push('>');
                out.push_str(&open);
                for ch in node.children.borrow().iter() {
                    serialize_clean_article(ch, out, ctx);
                }
                out.push_str(&format!("</{tag}>"));
            } else {
                for ch in node.children.borrow().iter() {
                    serialize_clean_article(ch, out, ctx);
                }
            }
        }
        _ => {
            for ch in node.children.borrow().iter() {
                serialize_clean_article(ch, out, ctx);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_private_and_non_http_urls() {
        for bad in [
            "file:///etc/passwd",
            "ftp://example.com/a",
            "http://localhost/admin",
            "http://127.0.0.1:8080/test",
            "http://192.168.1.1/router",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.5/internal",
            "http://[::1]/secret",
        ] {
            assert!(
                validate_public_http_url(bad).is_err(),
                "expected URL rejection for {bad}"
            );
        }
        assert!(validate_public_http_url("https://example.com/articles/deep-dive").is_ok());
    }

    #[test]
    fn readability_extracts_article_prose_metadata_and_strips_boilerplate() {
        let html = r#"<!DOCTYPE html>
        <html lang="en">
        <head>
          <title>Ignored Site Suffix - My Essay</title>
          <meta property="og:title" content="How E-Ink Screens Actually Work"/>
          <meta property="og:site_name" content="Hardware Weekly"/>
          <meta name="author" content="Elena Vance"/>
          <meta property="article:published_time" content="2026-04-15T12:00:00Z"/>
        </head>
        <body>
          <nav class="navbar"><a href="/">Home</a><a href="/about">About</a></nav>
          <div class="cookie-banner">Accept all cookies right now!</div>
          <article>
            <h1>How E-Ink Screens Actually Work</h1>
            <p>Electrophoretic displays suspend millions of positively and negatively charged pigment microcapsules in a clear fluid layer between transparent electrodes.</p>
            <p>Because each microcapsule stays physically parked once voltage is removed, the screen consumes essentially zero power while you read a page of text.</p>
            <div class="share-buttons">Share on Twitter!</div>
          </article>
          <footer>Copyright 2026</footer>
        </body></html>"#;

        let book = extract_web_article_from_html(html, None, "Fallback").unwrap();
        assert_eq!(book.title, "How E-Ink Screens Actually Work");
        assert_eq!(book.authors, vec!["Elena Vance"]);
        assert_eq!(book.publisher.as_deref(), Some("Hardware Weekly"));
        assert_eq!(book.issue_date.as_deref(), Some("2026-04-15"));
        let body = &book.chapters[0].body_xhtml;
        assert!(body.contains("Electrophoretic displays"));
        assert!(body.contains("class=\"chapter-lead\""));
        assert!(!body.contains("Accept all cookies"));
        assert!(!body.contains("Share on Twitter"));
        assert!(!body.contains("Copyright 2026"));
    }
}
