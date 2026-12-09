//! Z-Library authentication commands (`kt online auth status|login|logout|probe`) and shared
//! `OnlineManager` event-loop helpers.

use crate::{
    args::{GlobalArgs, OnlineAuthCommand, online::OnlineLoginArgs},
    convert_ops::{load_settings, resolve_data_dir},
    error::{CliError, CliResult, ErrorCode},
    output::{CommandOutput, NextStep},
    progress::{ProgressMetrics, ProgressReporter},
};
use kt_online::{
    downloads::{OnlineEvent, OnlineManager, UnifiedSearchResults},
    zlibrary::ZlibSession,
};
use serde_json::json;
use std::{
    fs,
    io::{self, Read as _},
    path::Path,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

pub fn start_online(
    root: &Path,
    preferred_domain: String,
    max_parallel: usize,
) -> CliResult<(Arc<OnlineManager>, mpsc::Receiver<OnlineEvent>)> {
    let (tx, rx) = mpsc::channel();
    let mgr = OnlineManager::start(
        root.to_path_buf(),
        preferred_domain,
        max_parallel,
        move |ev| {
            let _ = tx.send(ev);
        },
    )
    .map_err(|e| CliError::from_anyhow(e, "starting online manager"))?;
    Ok((mgr, rx))
}

/// Run a unified search until all sources finish (or timeout), streaming source-by-source progress.
pub fn wait_for_unified_search(
    mgr: &Arc<OnlineManager>,
    rx: &mpsc::Receiver<OnlineEvent>,
    query: &str,
    timeout: Duration,
    prog: &ProgressReporter,
) -> CliResult<UnifiedSearchResults> {
    let deadline = Instant::now() + timeout;
    mgr.search_unified(1, query.to_owned());
    let mut latest = UnifiedSearchResults::default();
    loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Ok(latest);
        }
        match rx.recv_timeout(rem) {
            Ok(OnlineEvent::OnlineSearchReady { results }) if results.search_id == 1 => {
                let frac = if results.total_sources > 0 {
                    results.completed_sources as f32 / results.total_sources as f32
                } else {
                    0.5
                };
                prog.update(
                    "search",
                    if results.status_text.is_empty() {
                        "Finalizing search results…"
                    } else {
                        &results.status_text
                    },
                    frac,
                    ProgressMetrics {
                        current: Some(results.completed_sources as u64),
                        total: Some(results.total_sources as u64),
                        detail: Some(json!({
                            "books": results.books.len(),
                            "comics": results.comics.len(),
                        })),
                        ..Default::default()
                    },
                );
                let done = results.done;
                latest = results;
                if done {
                    return Ok(latest);
                }
            }
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => return Ok(latest),
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(latest),
        }
    }
}

/// Parse a volume range filter like `"all"`, `"1"`, `"1-3"`, `"1,2,5-7"`.
pub fn parse_volume_filter(raw: &str) -> CliResult<Option<Vec<u32>>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") {
        return Ok(None);
    }
    let mut out = Vec::new();
    for part in trimmed.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if let Some((a, b)) = p.split_once('-') {
            let start: u32 = a.trim().parse().map_err(|_| {
                CliError::usage(
                    format!("Invalid volume range '{p}'."),
                    "Use `--volumes all`, `--volumes 1`, or `--volumes 1-3,5`.",
                )
            })?;
            let end: u32 = b.trim().parse().map_err(|_| {
                CliError::usage(
                    format!("Invalid volume range '{p}'."),
                    "Use `--volumes all`, `--volumes 1`, or `--volumes 1-3,5`.",
                )
            })?;
            if start > end || end.saturating_sub(start) > 500 {
                return Err(CliError::usage(
                    format!("Invalid volume range '{p}'."),
                    "Ensure start <= end and range span <= 500.",
                ));
            }
            for v in start..=end {
                out.push(v);
            }
        } else {
            let v: u32 = p.parse().map_err(|_| {
                CliError::usage(
                    format!("Invalid volume number '{p}'."),
                    "Use `--volumes all`, `--volumes 1`, or `--volumes 1-3,5`.",
                )
            })?;
            out.push(v);
        }
    }
    out.sort_unstable();
    out.dedup();
    Ok(Some(out))
}

pub fn run_auth(cmd: &OnlineAuthCommand, global: &GlobalArgs) -> CliResult<CommandOutput> {
    let root = resolve_data_dir(global)?;
    let settings = load_settings(&root)?;
    match cmd {
        OnlineAuthCommand::Status => {
            let session = ZlibSession::load(&root);
            let authed = session.is_authenticated();
            let quota = session.quota_summary();
            let text = if authed {
                format!(
                    "Z-Library: authenticated as {} ({}){}",
                    if session.email.is_empty() {
                        &session.user_id
                    } else {
                        &session.email
                    },
                    session.domain,
                    quota
                        .as_deref()
                        .map(|q| format!(" · {q}"))
                        .unwrap_or_default()
                )
            } else {
                "Z-Library: unauthenticated (guest search/download mode, lower daily quota)."
                    .to_owned()
            };
            let mut next_steps = Vec::new();
            if !authed {
                next_steps.push(NextStep::new(
                    "Sign in securely via env var",
                    "ZLIB_PASSWORD=... kt online auth login --email you@example.com --password-env ZLIB_PASSWORD",
                ));
            }
            next_steps.push(NextStep::new(
                "Probe healthy mirrors",
                "kt online auth probe --json",
            ));
            Ok(CommandOutput::new(
                json!({
                    "authenticated": authed,
                    "domain": session.domain,
                    "preferred_domain": settings.zlib_domain,
                    "email": session.email,
                    "name": session.name,
                    "daily_used": session.daily_used,
                    "daily_limit": session.daily_limit,
                    "daily_remaining": session.daily_remaining(),
                    "quota_summary": quota,
                }),
                text,
            )
            .with_next_steps(next_steps))
        }
        OnlineAuthCommand::Login(args) => run_login(args, &root, &settings, global),
        OnlineAuthCommand::Logout => {
            if global.dry_run {
                return Ok(CommandOutput::new(
                    json!({ "dry_run": true, "action": "logout" }),
                    "Dry run: would clear saved Z-Library session.",
                ));
            }
            ZlibSession::clear_file(&root);
            Ok(CommandOutput::new(
                json!({ "authenticated": false }),
                "Signed out of Z-Library. Unauthenticated search still works.",
            ))
        }
        OnlineAuthCommand::Probe => {
            let prog = ProgressReporter::new(global, "online.auth.probe", 1);
            prog.start(None);
            prog.update(
                "probe",
                "Probing Z-Library EAPI mirrors…",
                0.2,
                ProgressMetrics::default(),
            );
            let (mgr, rx) = start_online(&root, settings.zlib_domain.clone(), 2)?;
            mgr.probe_domains(settings.zlib_domain.clone());
            let deadline = Instant::now() + Duration::from_secs(20);
            let mut probes = Vec::new();
            while Instant::now() < deadline {
                let rem = deadline.saturating_duration_since(Instant::now());
                match rx.recv_timeout(rem) {
                    Ok(OnlineEvent::ZlibDomainProbesReady { probes: p }) => {
                        probes = p;
                        break;
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            mgr.shutdown();
            prog.finish(true, probes.len(), 0);

            let healthy: Vec<_> = probes.iter().filter(|p| p.healthy).collect();
            let mut lines = vec![format!(
                "Probed {} Z-Library mirror(s): {} healthy.",
                probes.len(),
                healthy.len()
            )];
            for p in &probes {
                let state = if p.healthy { "OK" } else { "DOWN" };
                let detail = if p.detail.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", p.detail)
                };
                lines.push(format!("  [{state:<4}] {}{detail}", p.domain));
            }
            Ok(CommandOutput::new(
                json!({ "count": probes.len(), "healthy_count": healthy.len(), "items": probes }),
                lines.join("\n"),
            ))
        }
    }
}

fn read_secret_from_args(args: &OnlineLoginArgs) -> CliResult<String> {
    if let Some(env_name) = &args.password_env {
        let val = std::env::var(env_name).map_err(|_| {
            CliError::config(
                format!("Environment variable '{env_name}' is not set."),
                format!(
                    "Export {env_name} before running login, or pass `--password-file <PATH>`."
                ),
            )
        })?;
        let trimmed = val.trim_end_matches(['\r', '\n']).to_owned();
        if trimmed.is_empty() {
            return Err(CliError::config(
                format!("Environment variable '{env_name}' is empty."),
                "Provide a non-empty password.",
            ));
        }
        return Ok(trimmed);
    }
    if let Some(file_path) = &args.password_file {
        let raw = fs::read_to_string(file_path).map_err(|e| {
            CliError::not_found(
                format!("Couldn't read password file {}: {e}", file_path.display()),
                "Verify `--password-file` path and permissions.",
            )
        })?;
        return Ok(raw.trim_end_matches(['\r', '\n']).to_owned());
    }
    if args.password_stdin {
        let mut buf = String::new();
        io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| CliError::from_anyhow(e.into(), "reading password from stdin"))?;
        return Ok(buf.trim_end_matches(['\r', '\n']).to_owned());
    }
    Err(CliError::usage(
        "Missing password source (secrets are never accepted as plain CLI flags).",
        "Pass `--password-env ZLIB_PASSWORD`, `--password-file <PATH>`, or `--password-stdin`.",
    ))
}

fn run_login(
    args: &OnlineLoginArgs,
    root: &Path,
    settings: &kt_core::settings::Settings,
    global: &GlobalArgs,
) -> CliResult<CommandOutput> {
    let domain = args
        .domain
        .clone()
        .unwrap_or_else(|| settings.zlib_domain.clone());
    if global.dry_run {
        return Ok(CommandOutput::new(
            json!({ "dry_run": true, "domain": domain, "mode": if args.remix_userid.is_some() { "session_keys" } else { "email_password" } }),
            "Dry run: would authenticate with Z-Library and persist session tokens (never storing password).",
        ));
    }

    let (mgr, rx) = start_online(root, domain.clone(), 2)?;
    if let Some(uid) = &args.remix_userid {
        let key_env = args.remix_userkey_env.as_deref().unwrap_or("ZLIB_USERKEY");
        let ukey = std::env::var(key_env).map_err(|_| {
            CliError::config(
                format!("Environment variable '{key_env}' is not set for --remix-userid."),
                format!("Export {key_env}=<remix_userkey> and retry."),
            )
        })?;
        mgr.login_session_keys(uid.clone(), ukey, domain);
    } else if let Some(email) = &args.email {
        let password = read_secret_from_args(args)?;
        mgr.login_password(email.clone(), password, domain);
    } else {
        mgr.shutdown();
        return Err(CliError::usage(
            "Provide either `--email <EMAIL>` or `--remix-userid <ID>`.",
            "Example: `ZLIB_PASSWORD=... kt online auth login --email you@example.com --password-env ZLIB_PASSWORD`",
        ));
    }

    let deadline = Instant::now() + Duration::from_secs(25);
    let result = loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            break Err(
                CliError::new(ErrorCode::TransientNetwork, "Z-Library login timed out.")
                    .with_fix("Run `kt online auth probe` and retry."),
            );
        }
        match rx.recv_timeout(rem) {
            Ok(OnlineEvent::ZlibSessionUpdated { session, notice }) => {
                break Ok((session, notice));
            }
            Ok(OnlineEvent::ZlibAuthError { message }) => {
                break Err(CliError::new(ErrorCode::AuthRequired, message).with_fix(
                    "Verify your credentials or probe mirrors via `kt online auth probe`.",
                ));
            }
            Ok(_) => {}
            Err(_) => {
                break Err(CliError::new(
                    ErrorCode::TransientNetwork,
                    "Z-Library login timed out.",
                ));
            }
        }
    };
    mgr.shutdown();

    let (session, notice) = result?;
    let text = notice
        .clone()
        .unwrap_or_else(|| format!("Authenticated with Z-Library ({}).", session.domain));
    Ok(CommandOutput::new(
        json!({
            "authenticated": session.is_authenticated(),
            "domain": session.domain,
            "email": session.email,
            "daily_used": session.daily_used,
            "daily_limit": session.daily_limit,
            "daily_remaining": session.daily_remaining(),
            "notice": notice,
        }),
        text,
    )
    .with_next_steps(vec![NextStep::new(
        "Search Z-Library & comics",
        "kt online search \"Dune\" --json",
    )]))
}
