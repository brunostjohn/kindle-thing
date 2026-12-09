//! Cover gallery collection and SSRF-safe HTTPS cover image downloader.

use crate::{
    USER_AGENT,
    http::{PublicIpResolver, validate_public_https_url},
    identifiers::normalize_isbn,
    search::{MetadataCandidate, MetadataSearchQuery, MetadataSource, search_metadata_candidates},
};
use anyhow::{Context, Result, bail};
use kt_core::image_sniff::sniff_image_ext_strict;
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, io::Read as _, time::Duration};

const MAX_COVER_DOWNLOAD_BYTES: u64 = 16 * 1024 * 1024;
const MAX_COVER_REDIRECTS: usize = 5;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CoverCandidate {
    pub source: String,
    pub url: String,
    pub label: String,
}

pub(crate) fn validate_downloaded_cover_bytes(bytes: &[u8]) -> Result<()> {
    if bytes.is_empty() {
        bail!("Downloaded cover image was empty.");
    }
    if bytes.len() as u64 > MAX_COVER_DOWNLOAD_BYTES {
        bail!("Cover image exceeds the 16 MiB size limit.");
    }
    let Some(ext) = sniff_image_ext_strict(bytes) else {
        bail!("Downloaded data is not a valid image.");
    };
    if !matches!(ext, "jpg" | "png" | "webp" | "gif") {
        bail!("Unsupported cover image format: {ext}.");
    }
    if ext == "gif" && !(bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        bail!("Downloaded data is not a valid image.");
    }
    Ok(())
}

pub(crate) fn collect_cover_candidates(
    candidates: &[MetadataCandidate],
    isbn: &str,
) -> Vec<CoverCandidate> {
    let mut out: Vec<CoverCandidate> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut push_if_valid = |source: String, url: String, label: String| {
        if out.len() >= 12 {
            return;
        }
        if validate_public_https_url(&url).is_ok() && seen.insert(url.clone()) {
            out.push(CoverCandidate { source, url, label });
        }
    };

    if let Some(clean_isbn) = normalize_isbn(isbn) {
        let url = format!("https://covers.openlibrary.org/b/isbn/{clean_isbn}-L.jpg?default=false");
        push_if_valid(
            MetadataSource::OpenLibrary.label().to_owned(),
            url,
            format!("Open Library (ISBN {clean_isbn})"),
        );
    }

    for cand in candidates {
        if let Some(cover_url) = &cand.cover_url {
            let label = if cand.pub_date.is_empty() {
                cand.title.clone()
            } else {
                format!("{} ({})", cand.title, cand.pub_date)
            };
            push_if_valid(cand.source.clone(), cover_url.clone(), label);
        }
    }

    for cand in candidates {
        if let Some(cand_isbn) = normalize_isbn(&cand.isbn) {
            let url =
                format!("https://covers.openlibrary.org/b/isbn/{cand_isbn}-L.jpg?default=false");
            push_if_valid(
                MetadataSource::OpenLibrary.label().to_owned(),
                url,
                format!("{} (ISBN {cand_isbn})", cand.title),
            );
        }
    }

    out
}

/// Gather up to 12 unique public HTTPS cover candidates across Open Library, Google Books,
/// AniList, and MangaDex (plus an Open Library ISBN cover URL when `isbn` is valid).
pub fn fetch_cover_candidates(
    title: &str,
    author: &str,
    isbn: &str,
    is_comic: bool,
) -> Vec<CoverCandidate> {
    let query = MetadataSearchQuery {
        title: title.to_owned(),
        author: author.to_owned(),
        isbn: isbn.to_owned(),
        is_comic,
    };
    let candidates = search_metadata_candidates(&query);
    collect_cover_candidates(&candidates, isbn)
}

/// Safely download a cover image from a public `https://` URL, capping the response at
/// 16 MiB and verifying the bytes sniff as JPEG, PNG, WebP, or GIF.
pub fn download_cover_image(url: &str) -> Result<Vec<u8>> {
    let mut current = validate_public_https_url(url)?;
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(12)))
        .timeout_connect(Some(Duration::from_secs(5)))
        .https_only(true)
        .max_redirects(0)
        .user_agent(USER_AGENT)
        .build();
    let agent = ureq::Agent::with_parts(
        config,
        ureq::unversioned::transport::DefaultConnector::default(),
        PublicIpResolver,
    );

    for hop in 0..=MAX_COVER_REDIRECTS {
        let mut response = agent
            .get(current.as_str())
            .call()
            .with_context(|| format!("Couldn't download cover from {current}"))?;

        if response.status().is_redirection() {
            if hop == MAX_COVER_REDIRECTS {
                bail!("Too many redirects while downloading cover image.");
            }
            let loc = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| anyhow::anyhow!("Redirect response missing Location header."))?;
            let next = current
                .join(loc)
                .context("Invalid redirect URL while downloading cover image.")?;
            current = validate_public_https_url(next.as_str())?;
            continue;
        }

        let mut bytes = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(MAX_COVER_DOWNLOAD_BYTES + 1)
            .read_to_end(&mut bytes)
            .context("Failed reading cover image response.")?;
        validate_downloaded_cover_bytes(&bytes)?;
        return Ok(bytes);
    }

    bail!("Too many redirects while downloading cover image.")
}
