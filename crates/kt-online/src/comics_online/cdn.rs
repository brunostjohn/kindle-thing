//! Per-CDN HTTP header overrides, thumbnail URL optimization, and image container sniffing.

use super::types::API_APP_USER_AGENT;
use kt_core::image_sniff::sniff_image_mime_and_ext;
use url::Url;

/// Return the proper `Referer` header for any known comic/book image CDN so cover & page requests
/// don't fail with hotlink HTTP 403s.
pub fn referer_for_image_url(url: &str) -> Option<&'static str> {
    let host = Url::parse(url).ok()?.host_str()?.to_ascii_lowercase();
    if host.contains("readdetectiveconan.com") || host.contains("mangapill.com") {
        Some("https://mangapill.com/")
    } else if host.contains("compsci88.com")
        || host.contains("weebcentral.com")
        || host.contains("planeptune.us")
        || host.contains("lowee.us")
        || host.contains("leanbox.us")
        || host.contains("ongoing.moe")
    {
        Some("https://weebcentral.com/")
    } else if host.contains("mangadex.org") || host.contains("mangadex.network") {
        Some("https://mangadex.org/")
    } else if host.contains("mangakatana.com") {
        Some("https://mangakatana.com/")
    } else if host.contains("pstatic.net") || host.contains("webtoons.com") {
        Some("https://www.webtoons.com/")
    } else if host.contains("onepiecechapters.com") || host.contains("tcbscans") {
        Some("https://tcbonepiecechapters.com/")
    } else if host.contains("dynasty-scans.com") {
        Some("https://dynasty-scans.com/")
    } else if host.contains("mangaread.org") {
        Some("https://www.mangaread.org/")
    } else if host.contains("manhuaplus.com") {
        Some("https://manhuaplus.com/")
    } else {
        None
    }
}

/// Return a required `User-Agent` override for image CDNs that reject spoofed browser User-Agents.
pub fn user_agent_for_image_url(url: &str) -> Option<&'static str> {
    let host = Url::parse(url).ok()?.host_str()?.to_ascii_lowercase();
    if host.contains("mangadex.org") || host.contains("mangadex.network") {
        Some(API_APP_USER_AGENT)
    } else {
        None
    }
}

/// Convert a `.512.jpg` cover URL to its faster `.256.jpg` variant for UI list thumbnails while
/// keeping `.512.jpg` available for full-resolution CBZ covers.
pub fn mangadex_thumb_256_url(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host == "uploads.mangadex.org"
        && parsed.path().starts_with("/covers/")
        && let Some(stem) = url.strip_suffix(".512.jpg")
    {
        return Some(format!("{stem}.256.jpg"));
    }
    None
}

/// Sniff supported comic page image extensions (JPEG, PNG, WebP, GIF, BMP) from magic bytes.
pub fn sniff_image_ext(bytes: &[u8]) -> Option<&'static str> {
    sniff_image_mime_and_ext(bytes)
        .map(|(_, ext)| ext)
        .or_else(|| (bytes.len() >= 2 && &bytes[0..2] == b"BM").then_some("bmp"))
}
