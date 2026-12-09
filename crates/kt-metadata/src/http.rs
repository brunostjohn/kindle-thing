//! Shared HTTP client constructors, JSON fetch/POST helpers, and SSRF URL/IP validation.

use crate::USER_AGENT;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::{net::IpAddr, time::Duration};
use url::{Host, Url};

pub(crate) fn build_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(8)))
        .timeout_connect(Some(Duration::from_secs(4)))
        .user_agent(USER_AGENT)
        .build();
    config.into()
}

pub(crate) fn build_search_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(6)))
        .timeout_connect(Some(Duration::from_secs(4)))
        .user_agent(USER_AGENT)
        .build();
    config.into()
}

pub(crate) fn fetch_json<T: for<'de> Deserialize<'de>>(
    agent: &ureq::Agent,
    url: &str,
) -> Option<T> {
    let mut response = agent.get(url).call().ok()?;
    let body = response.body_mut().read_to_string().ok()?;
    serde_json::from_str(&body).ok()
}

pub(crate) fn post_json<T: for<'de> Deserialize<'de>>(
    agent: &ureq::Agent,
    url: &str,
    payload: &serde_json::Value,
) -> Option<T> {
    let serialized = serde_json::to_string(payload).ok()?;
    let mut response = agent
        .post(url)
        .content_type("application/json")
        .header("Accept", "application/json")
        .send(serialized.as_str())
        .ok()?;
    let body = response.body_mut().read_to_string().ok()?;
    serde_json::from_str(&body).ok()
}

/// Returns `true` if `ip` belongs to a private, loopback, link-local, NAT64-local, or reserved range.
pub fn is_forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            let is_this_network = octets[0] == 0;
            let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
            let is_benchmark = octets[0] == 198 && (octets[1] == 18 || octets[1] == 19);
            let is_reserved = octets[0] >= 240;
            is_this_network
                || v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || is_cgnat
                || is_benchmark
                || is_reserved
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_forbidden_ip(IpAddr::V4(v4));
            }
            let segs = v6.segments();
            // Deprecated IPv4-compatible IPv6 (::a.b.c.d)
            if segs[0..6] == [0, 0, 0, 0, 0, 0] && !(segs[6] == 0 && segs[7] <= 1) {
                let v4 = std::net::Ipv4Addr::new(
                    (segs[6] >> 8) as u8,
                    (segs[6] & 0xff) as u8,
                    (segs[7] >> 8) as u8,
                    (segs[7] & 0xff) as u8,
                );
                return is_forbidden_ip(IpAddr::V4(v4));
            }
            // NAT64 well-known prefix 64:ff9b::/96 (RFC 6052) and local-use 64:ff9b:1::/48
            if segs[0] == 0x0064 && segs[1] == 0xff9b {
                if segs[2..6] == [0, 0, 0, 0] {
                    let v4 = std::net::Ipv4Addr::new(
                        (segs[6] >> 8) as u8,
                        (segs[6] & 0xff) as u8,
                        (segs[7] >> 8) as u8,
                        (segs[7] & 0xff) as u8,
                    );
                    if is_forbidden_ip(IpAddr::V4(v4)) {
                        return true;
                    }
                } else if segs[2] == 0x0001 {
                    return true;
                }
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (segs[0] & 0xfe00) == 0xfc00
                || (segs[0] & 0xffc0) == 0xfe80
        }
    }
}

/// Custom DNS resolver for cover image fetches that blocks any resolved private, loopback,
/// link-local, or reserved IP address (defeating wildcard DNS and DNS rebinding SSRF).
#[derive(Debug, Default)]
pub(crate) struct PublicIpResolver;

impl ureq::unversioned::resolver::Resolver for PublicIpResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> std::result::Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let addrs = ureq::unversioned::resolver::DefaultResolver::default()
            .resolve(uri, config, timeout)?;
        if addrs.is_empty() {
            return Err(ureq::Error::HostNotFound);
        }
        for addr in addrs.iter() {
            if is_forbidden_ip(addr.ip()) {
                return Err(ureq::Error::Io(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "Resolved IP address is private or loopback",
                )));
            }
        }
        Ok(addrs)
    }
}

/// Validate that `raw` is a public `https://` URL targeting neither a local hostname nor a forbidden IP.
pub fn validate_public_https_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw.trim()).context("Invalid cover image URL.")?;
    if url.scheme() != "https" {
        bail!("Cover image URLs must use https://.");
    }
    let Some(host) = url.host() else {
        bail!("Cover image URL is missing a host name.");
    };
    match host {
        Host::Ipv4(v4) => {
            if is_forbidden_ip(IpAddr::V4(v4)) {
                bail!("Private or loopback cover image URLs are not allowed.");
            }
        }
        Host::Ipv6(v6) => {
            if is_forbidden_ip(IpAddr::V6(v6)) {
                bail!("Private or loopback cover image URLs are not allowed.");
            }
        }
        Host::Domain(domain) => {
            let lower = domain.trim_end_matches('.').to_ascii_lowercase();
            if lower.is_empty()
                || lower == "localhost"
                || lower.ends_with(".localhost")
                || lower.ends_with(".local")
                || lower.ends_with(".internal")
                || lower.ends_with(".home.arpa")
            {
                bail!("Private or local cover image hostnames are not allowed.");
            }
            if let Ok(ip) = lower.parse::<IpAddr>()
                && is_forbidden_ip(ip)
            {
                bail!("Private or loopback cover image URLs are not allowed.");
            }
        }
    }
    Ok(url)
}

/// Returns `true` if `raw` is a valid public `https://` URL.
pub fn is_safe_public_http_url(raw: &str) -> bool {
    validate_public_https_url(raw).is_ok()
}
