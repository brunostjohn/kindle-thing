//! Live Amazon Kindle cover CDN verification for `B0…` ASINs.
//!
//! On modern USB MTP Kindles (Scribe Colorsoft, Colorsoft, Paperwhite 12th Gen) where
//! `system/thumbnails/` is hidden, the Kindle ignores embedded KFX covers for `EBOK` files and
//! fetches grid covers from Amazon's cover servers by ASIN. Dead, synthetic, or JP-only ASINs
//! return Amazon's 43-byte 1×1 transparent GIF placeholder (`GIF89a`), leaving a blank cover on
//! the device. Verifying that an ASIN resolves to a real JPEG/PNG cover (`>= 1 KB`) catches dead
//! and regional placeholder ASINs before writing `EBOK` metadata.

use crate::{http::build_search_agent, identifiers::normalize_asin};
use serde::{Deserialize, Serialize};
use std::io::Read as _;

pub const AMAZON_COVER_CDN_BASE: &str = "https://images-na.ssl-images-amazon.com/images/P";

const MIN_LIVE_COVER_BYTES: usize = 1024;
const MAX_VERIFY_READ_BYTES: u64 = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AsinCoverStatus {
    /// Amazon's cover CDN returned a real JPEG/PNG/WebP image (`>= 1 KB`).
    LiveCover { bytes: usize },
    /// Amazon returned a 43-byte placeholder GIF, tiny stub, or HTTP 404 — this ASIN will render
    /// as a blank cover for `EBOK` books on MTP Kindles.
    NoCoverPlaceholder,
    /// Network timeout, offline, or transient 5xx — status is unknown (do not falsely reject).
    Unavailable,
}

impl AsinCoverStatus {
    pub const fn is_live(self) -> bool {
        matches!(self, Self::LiveCover { .. })
    }

    pub const fn is_placeholder(self) -> bool {
        matches!(self, Self::NoCoverPlaceholder)
    }
}

fn is_real_image_magic(bytes: &[u8]) -> bool {
    if bytes.len() < 12 {
        return false;
    }
    let is_jpeg = bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF;
    let is_png = &bytes[0..8] == b"\x89PNG\r\n\x1a\n";
    let is_webp = &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP";
    is_jpeg || is_png || is_webp
}

fn is_gif_magic(bytes: &[u8]) -> bool {
    bytes.len() >= 6 && (&bytes[0..6] == b"GIF89a" || &bytes[0..6] == b"GIF87a")
}

/// Verify whether `asin` returns a real live cover from Amazon's cover CDN.
pub fn verify_amazon_cover_asin(asin: &str) -> AsinCoverStatus {
    let agent = build_search_agent();
    verify_amazon_cover_asin_with_base(&agent, AMAZON_COVER_CDN_BASE, asin)
}

/// Testable variant accepting a shared `ureq::Agent` and custom cover CDN base URL.
pub fn verify_amazon_cover_asin_with_base(
    agent: &ureq::Agent,
    base_url: &str,
    asin: &str,
) -> AsinCoverStatus {
    let Some(clean_asin) = normalize_asin(asin) else {
        return AsinCoverStatus::NoCoverPlaceholder;
    };
    let url = format!(
        "{}/{clean_asin}.01.LZZZZZZZ.jpg",
        base_url.trim_end_matches('/')
    );
    let response = match agent.get(&url).call() {
        Ok(r) => r,
        Err(ureq::Error::StatusCode(404 | 410)) => return AsinCoverStatus::NoCoverPlaceholder,
        Err(_) => return AsinCoverStatus::Unavailable,
    };

    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let content_len = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<usize>().ok());

    let mut buf = Vec::with_capacity(2048);
    let _ = response
        .into_body()
        .into_reader()
        .take(MAX_VERIFY_READ_BYTES)
        .read_to_end(&mut buf);

    if is_gif_magic(&buf) || content_type.contains("image/gif") {
        return AsinCoverStatus::NoCoverPlaceholder;
    }
    let observed_bytes = content_len.unwrap_or(buf.len()).max(buf.len());
    if observed_bytes >= MIN_LIVE_COVER_BYTES && is_real_image_magic(&buf) {
        AsinCoverStatus::LiveCover {
            bytes: observed_bytes,
        }
    } else {
        AsinCoverStatus::NoCoverPlaceholder
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn spawn_cover_mock(content_type: &'static str, body: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req = [0u8; 1024];
                let _ = stream.read(&mut req);
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(hdr.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        format!("http://{addr}")
    }

    #[test]
    fn classifies_43b_gif_as_placeholder_and_jpeg_as_live_cover() {
        let agent = build_search_agent();

        // Amazon's real 43-byte transparent 1x1 GIF placeholder
        let mut gif = b"GIF89a".to_vec();
        gif.resize(43, 0);
        let gif_base = spawn_cover_mock("image/gif", gif);
        assert_eq!(
            verify_amazon_cover_asin_with_base(&agent, &gif_base, "B0HNMDFFGN"),
            AsinCoverStatus::NoCoverPlaceholder
        );

        // Real JPEG cover >= 1 KB
        let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xE0];
        jpg.resize(2048, 0x11);
        let jpg_base = spawn_cover_mock("image/jpeg", jpg);
        assert_eq!(
            verify_amazon_cover_asin_with_base(&agent, &jpg_base, "B003WEAI4E"),
            AsinCoverStatus::LiveCover { bytes: 2048 }
        );

        // Synthetic B9KT ASIN is rejected immediately before hitting the network
        assert_eq!(
            verify_amazon_cover_asin_with_base(&agent, &jpg_base, "B9KT6F1AAD"),
            AsinCoverStatus::NoCoverPlaceholder
        );
    }
}
