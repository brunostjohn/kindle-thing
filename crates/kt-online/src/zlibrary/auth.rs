//! Z-Library authentication (EAPI password login, `/rpc.php` fallback, cookie-key login)
//! and profile/quota retrieval.

use super::{
    domains::normalize_domain,
    http::eapi_request,
    parse::{json_scalar_string, json_u32},
    types::{ZlibError, ZlibSession},
};
use reqwest::Client;

/// Sign in to Z-Library using email + password. Tries `/eapi/user/login` first and falls back to
/// `/rpc.php` if `/eapi/user/login` rejects the account with upstream's separate login control.
pub async fn login_with_password(
    client: &Client,
    domain: &str,
    email: &str,
    password: &str,
) -> std::result::Result<ZlibSession, ZlibError> {
    let email = email.trim();
    if email.is_empty() || password.is_empty() {
        return Err(ZlibError::LoginFailed {
            message: "Enter both your Z-Library email and password.".to_owned(),
        });
    }

    let params = vec![
        ("email".to_owned(), email.to_owned()),
        ("password".to_owned(), password.to_owned()),
    ];
    let eapi_res = eapi_request(
        client,
        domain,
        reqwest::Method::POST,
        "/eapi/user/login",
        Some(&params),
        None,
    )
    .await;

    let mut session_opt: Option<ZlibSession> = None;
    let mut eapi_err_msg: Option<String> = None;

    match eapi_res {
        Ok(json) => {
            if json.get("success").and_then(serde_json::Value::as_i64) == Some(1) {
                let user = json.get("user").unwrap_or(&serde_json::Value::Null);
                let uid = json_scalar_string(user.get("id"));
                let ukey = json_scalar_string(user.get("remix_userkey"))
                    .or_else(|| json_scalar_string(user.get("remix_user_key")));
                if let (Some(user_id), Some(user_key)) = (uid, ukey)
                    && !user_id.is_empty()
                    && !user_key.is_empty()
                {
                    session_opt = Some(ZlibSession {
                        domain: domain.to_owned(),
                        email: json_scalar_string(user.get("email"))
                            .unwrap_or_else(|| email.to_owned()),
                        name: json_scalar_string(user.get("name")).unwrap_or_default(),
                        user_id,
                        user_key,
                        ..Default::default()
                    });
                }
            } else {
                eapi_err_msg = json
                    .get("error")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
            }
        }
        Err(err) => {
            eapi_err_msg = Some(err.to_string());
        }
    }

    // Fallback to `/rpc.php` login when EAPI password login is gated
    // (don't fall back on explicit wrong credentials).
    let wrong_creds = eapi_err_msg.as_deref().is_some_and(|m| {
        let l = m.to_ascii_lowercase();
        l.contains("incorrect email") || l.contains("wrong password")
    });
    if session_opt.is_none()
        && !wrong_creds
        && let Ok(rpc_sess) = login_via_rpc(client, domain, email, password).await
    {
        session_opt = Some(rpc_sess);
    }

    let Some(mut session) = session_opt else {
        let base_msg = eapi_err_msg.unwrap_or_else(|| "Login was rejected.".to_owned());
        let hint = if base_msg
            .to_ascii_lowercase()
            .contains("authorization failed")
        {
            " (Z-Library sometimes restricts mobile password login on certain accounts — you can sign in using your browser's remix_userid & remix_userkey cookies right below.)"
        } else {
            ""
        };
        return Err(ZlibError::LoginFailed {
            message: format!("Z-Library login failed: {base_msg}{hint}"),
        });
    };

    // Enrich with live profile & daily download quota.
    if let Ok(profile) = fetch_profile(client, domain, &session).await {
        session = profile;
    }
    Ok(session)
}

/// Fallback login via `POST /rpc.php`.
async fn login_via_rpc(
    client: &Client,
    domain: &str,
    email: &str,
    password: &str,
) -> std::result::Result<ZlibSession, ZlibError> {
    let url = format!("{}/rpc.php", domain.trim_end_matches('/'));
    let params = [
        ("isModal", "true"),
        ("email", email),
        ("password", password),
        ("site_mode", "books"),
        ("action", "login"),
        ("isSingleLogin", "1"),
        ("redirectUrl", ""),
        ("gg_json_mode", "1"),
    ];
    let resp = client
        .post(&url)
        .form(&params)
        .send()
        .await
        .map_err(|e| ZlibError::Network(e.to_string()))?;

    let mut user_id = String::new();
    let mut user_key = String::new();
    for val in resp.headers().get_all(reqwest::header::SET_COOKIE) {
        if let Ok(raw) = val.to_str()
            && let Some((name, rest)) = raw.split_once('=')
        {
            let value = rest.split(';').next().unwrap_or("").trim();
            match name.trim() {
                "remix_userid" if !value.is_empty() => user_id = value.to_owned(),
                "remix_userkey" if !value.is_empty() => user_key = value.to_owned(),
                _ => {}
            }
        }
    }

    let body = resp
        .bytes()
        .await
        .map_err(|e| ZlibError::Network(e.to_string()))?;
    if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&body) {
        let inner = json.get("response").unwrap_or(&json);
        if inner
            .get("validationError")
            .is_some_and(|v| !v.is_null() && v.as_bool() != Some(false))
        {
            return Err(ZlibError::LoginFailed {
                message: "Incorrect email or password.".to_owned(),
            });
        }
        if user_id.is_empty()
            && let Some(uid) = json_scalar_string(inner.get("user_id"))
        {
            user_id = uid;
        }
        if user_key.is_empty()
            && let Some(ukey) = json_scalar_string(inner.get("user_key"))
        {
            user_key = ukey;
        }
    }

    if user_id.is_empty() || user_key.is_empty() {
        return Err(ZlibError::LoginFailed {
            message: "RPC login did not return remix_userid / remix_userkey.".to_owned(),
        });
    }

    Ok(ZlibSession {
        domain: domain.to_owned(),
        email: email.to_owned(),
        user_id,
        user_key,
        ..Default::default()
    })
}

/// Validate manually supplied `remix_userid` and `remix_userkey` cookies against `/eapi/user/profile`.
pub async fn login_with_session_keys(
    client: &Client,
    domain: &str,
    user_id: &str,
    user_key: &str,
) -> std::result::Result<ZlibSession, ZlibError> {
    let uid = user_id.trim();
    let ukey = user_key.trim();
    if uid.is_empty() || ukey.is_empty() {
        return Err(ZlibError::LoginFailed {
            message: "Enter both remix_userid and remix_userkey.".to_owned(),
        });
    }
    let seed = ZlibSession {
        domain: domain.to_owned(),
        user_id: uid.to_owned(),
        user_key: ukey.to_owned(),
        ..Default::default()
    };
    fetch_profile(client, domain, &seed).await
}

/// Fetch the authenticated user's profile and current daily download limits.
pub async fn fetch_profile(
    client: &Client,
    domain: &str,
    session: &ZlibSession,
) -> std::result::Result<ZlibSession, ZlibError> {
    if !session.is_authenticated() {
        return Err(ZlibError::AuthRequired {
            message: "Not signed in to Z-Library.".to_owned(),
        });
    }
    let json = eapi_request(
        client,
        domain,
        reqwest::Method::GET,
        "/eapi/user/profile",
        None,
        Some(session),
    )
    .await?;

    let user = json.get("user").ok_or_else(|| ZlibError::SessionExpired {
        message: "Z-Library profile response did not contain user data.".to_owned(),
    })?;

    let daily_used =
        json_u32(user.get("downloads_today")).or_else(|| json_u32(user.get("dailyDownloadsCount")));
    let daily_limit =
        json_u32(user.get("downloads_limit")).or_else(|| json_u32(user.get("dailyDownloadLimit")));
    let personal_domains = user
        .get("personalDomains")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .filter_map(normalize_domain)
                .collect()
        })
        .unwrap_or_default();

    Ok(ZlibSession {
        domain: domain.to_owned(),
        email: json_scalar_string(user.get("email")).unwrap_or_else(|| session.email.clone()),
        name: json_scalar_string(user.get("name")).unwrap_or_else(|| session.name.clone()),
        user_id: json_scalar_string(user.get("id")).unwrap_or_else(|| session.user_id.clone()),
        user_key: session.user_key.clone(),
        daily_used,
        daily_limit,
        personal_domains,
    })
}
