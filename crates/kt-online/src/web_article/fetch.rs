//! Public HTTP(S) URL validation and remote web article + image downloading.

use super::extract::extract_article_dom;
use anyhow::{Context, Result, bail};
use kt_core::{
    doc_format::{MAX_EMBEDDED_IMAGE_BYTES, NormalizedBook, NormalizedImage},
    image_sniff::sniff_image_mime_and_ext,
    text::decode_text_bytes,
};
use kt_metadata::{USER_AGENT, is_forbidden_ip};
use std::{io::Read as _, net::IpAddr, time::Duration};
use url::Url;

const MAX_HTML_BYTES: u64 = 16 * 1024 * 1024;
const MAX_WEB_IMAGES: usize = 60;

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
        || host_lower.ends_with(".home.arpa")
    {
        bail!("Private or local network URLs cannot be fetched.");
    }
    if let Ok(ip) = host_lower.parse::<IpAddr>()
        && is_forbidden_ip(ip)
    {
        bail!("Private or local network IP addresses cannot be fetched.");
    }
    Ok(url)
}

/// Fetch a public web article URL, run Readability-style main-article extraction, download inline
/// images & cover art, and return a `NormalizedBook` ready for Enhanced-Typesetting KFX + sidecars.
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

    // Download referenced remote article images (plus og:image cover if present).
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

    // Strip any unresolved remote placeholder `<img>` tags cleanly.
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
