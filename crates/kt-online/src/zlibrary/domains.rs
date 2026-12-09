//! Z-Library domain normalization and concurrent EAPI health probing.

use super::{
    http::is_bot_protection,
    types::{EAPI_SOURCE_HEADER, KNOWN_ZLIB_DOMAINS, ZlibDomainProbe, ZlibError},
};
use reqwest::{
    Client,
    header::{ACCEPT, CONTENT_TYPE},
};
use std::{collections::HashSet, time::Duration};
use url::Url;

/// Normalize a user-supplied Z-Library domain into a bare origin (`https://host`), rejecting
/// invalid schemes, paths, or credentials.
pub fn normalize_domain(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = Url::parse(&candidate).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let host = parsed.host_str()?.trim().to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    let port_part = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
    Some(format!("{}://{host}{port_part}", parsed.scheme()))
}

/// Probe a single Z-Library domain's unauthenticated `/eapi/info/domains` endpoint.
pub async fn probe_domain(client: &Client, domain: &str) -> ZlibDomainProbe {
    let Some(norm) = normalize_domain(domain) else {
        return ZlibDomainProbe {
            domain: domain.to_owned(),
            healthy: false,
            detail: "Invalid domain URL".to_owned(),
        };
    };
    let url = format!("{norm}/eapi/info/domains");
    let resp = client
        .get(&url)
        .header(ACCEPT, "application/json")
        .header("source", EAPI_SOURCE_HEADER)
        .timeout(Duration::from_secs(6))
        .send()
        .await;
    match resp {
        Ok(r) => {
            let status = r.status();
            let ctype = r
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            let body = r.bytes().await.unwrap_or_default();
            if is_bot_protection(status, &ctype, &body) {
                return ZlibDomainProbe {
                    domain: norm,
                    healthy: false,
                    detail: format!("Browser verification required (HTTP {})", status.as_u16()),
                };
            }
            if !status.is_success() {
                return ZlibDomainProbe {
                    domain: norm,
                    healthy: false,
                    detail: format!("HTTP {}", status.as_u16()),
                };
            }
            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&body)
                && v.get("success").and_then(serde_json::Value::as_i64) == Some(1)
            {
                return ZlibDomainProbe {
                    domain: norm,
                    healthy: true,
                    detail: "EAPI reachable".to_owned(),
                };
            }
            ZlibDomainProbe {
                domain: norm,
                healthy: false,
                detail: "Unexpected non-EAPI response".to_owned(),
            }
        }
        Err(err) => ZlibDomainProbe {
            domain: norm,
            healthy: false,
            detail: if err.is_timeout() {
                "Timed out".to_owned()
            } else {
                "Unreachable".to_owned()
            },
        },
    }
}

/// Probe candidate Z-Library domains concurrently and return the first healthy EAPI domain.
pub async fn find_healthy_domain(
    client: &Client,
    preferred: Option<&str>,
    personal_domains: &[String],
) -> std::result::Result<String, ZlibError> {
    let mut candidates: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut push_candidate = |raw: &str| {
        if let Some(norm) = normalize_domain(raw)
            && seen.insert(norm.clone())
        {
            candidates.push(norm);
        }
    };

    if let Some(pref) = preferred {
        push_candidate(pref);
    }
    for d in personal_domains {
        push_candidate(d);
    }
    for &d in KNOWN_ZLIB_DOMAINS {
        push_candidate(d);
    }

    // Try the user's preferred domain first if explicitly supplied.
    if let Some(pref) = preferred.and_then(normalize_domain) {
        let check = probe_domain(client, &pref).await;
        if check.healthy {
            return Ok(check.domain);
        }
    }

    // Race top official EAPI candidates concurrently and return immediately on the FIRST healthy
    // mirror instead of waiting for slow/unreachable mirrors to time out.
    let probe_list: Vec<String> = candidates.into_iter().take(10).collect();
    let mut set = tokio::task::JoinSet::new();
    for domain in probe_list {
        let client_clone = client.clone();
        set.spawn(async move { probe_domain(&client_clone, &domain).await });
    }
    while let Some(joined) = set.join_next().await {
        if let Ok(probe) = joined
            && probe.healthy
        {
            set.abort_all();
            return Ok(probe.domain);
        }
    }

    Err(ZlibError::NoWorkingDomain {
        message: "Couldn't reach any Z-Library EAPI domain right now. Check your network or set a custom personal domain in Settings → Z-Library.".to_owned(),
    })
}
