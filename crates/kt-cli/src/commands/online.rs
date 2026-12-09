//! `kt online` commands: unified `search`, `comic-info`, and queued `download` (+ optional convert/send).

use super::{
    online_auth::{parse_volume_filter, run_auth, start_online, wait_for_unified_search},
    online_queue::{fetch_comic_details, volume_matches_filter, wait_for_download_queue},
};
use crate::{
    args::{
        GlobalArgs, OnlineArgs, OnlineCommand,
        online::{
            DownloadKind, OnlineComicInfoArgs, OnlineDownloadArgs, OnlineSearchArgs, SearchKind,
        },
    },
    convert_ops::{
        ConvertedItemReport, convert_single_source, load_json_arg, load_settings, resolve_data_dir,
        send_conversion_to_device,
    },
    error::{CliError, CliResult, ErrorCode},
    output::{CommandOutput, NextStep},
    progress::ProgressReporter,
};
use kt_device::device::KindleDevice;
use kt_online::{
    comics_online::ComicSeriesResult,
    downloads::DownloadTaskStatus,
    zlibrary::{BookSeriesGroup, ZlibBook},
};
use serde_json::json;
use std::time::Duration;

pub fn run(args: &OnlineArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    match &args.command {
        OnlineCommand::Search(a) => run_search(a, global),
        OnlineCommand::ComicInfo(a) => run_comic_info(a, global),
        OnlineCommand::Download(a) => run_download(a, global),
        OnlineCommand::Auth(sub) => run_auth(sub, global),
    }
}

fn run_search(args: &OnlineSearchArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    let root = resolve_data_dir(global)?;
    let settings = load_settings(&root)?;
    let prog = ProgressReporter::new(global, "online.search", 1);
    prog.start(Some(json!({ "query": args.query })));

    let (mgr, rx) = start_online(&root, settings.zlib_domain, settings.max_parallel_downloads)?;
    let mut results = wait_for_unified_search(
        &mgr,
        &rx,
        &args.query,
        Duration::from_secs(args.timeout_secs),
        &prog,
    )?;
    mgr.shutdown();
    prog.finish(true, 1, 0);

    if args.kind == SearchKind::Comics {
        results.books.clear();
        results.book_series.clear();
    } else if args.kind == SearchKind::Books {
        results.comics.clear();
    }
    let lim = if args.limit == 0 {
        usize::MAX
    } else {
        args.limit
    };
    let total_books = results.books.len();
    let total_series = results.book_series.len();
    let total_comics = results.comics.len();
    results.books.truncate(lim);
    results.book_series.truncate(lim);
    results.comics.truncate(lim);

    let mut lines = vec![format!(
        "Search \"{}\": {} book(s), {} book series, {} comic/manga series",
        results.query,
        results.books.len(),
        results.book_series.len(),
        results.comics.len()
    )];
    if !results.books.is_empty() {
        lines.push("Books:".into());
        for (i, b) in results.books.iter().enumerate() {
            lines.push(format!(
                "  [{:>2}] {} — {} ({}, {})",
                i + 1,
                b.title,
                if b.author.is_empty() {
                    "Unknown"
                } else {
                    &b.author
                },
                b.display_extension(),
                b.filesize_label
            ));
        }
    }
    if !results.comics.is_empty() {
        lines.push("Comics / Manga:".into());
        for (i, c) in results.comics.iter().enumerate() {
            lines.push(format!("  [{:>2}] {}", i + 1, c.title));
        }
    }
    let warnings: Vec<String> = results.zlib_notice.clone().into_iter().collect();

    let mut next_steps = Vec::new();
    if !results.books.is_empty() {
        next_steps.push(NextStep::new(
            "Download top book & convert",
            format!(
                "kt online download --query \"{}\" --kind book --pick 1 --convert",
                args.query
            ),
        ));
    }
    if !results.comics.is_empty() {
        next_steps.push(NextStep::new(
            "Inspect comic volumes",
            format!(
                "kt online comic-info --query \"{}\" --pick 1 --json",
                args.query
            ),
        ));
    }

    let data = json!({
        "query": results.query,
        "zlib_domain": results.zlib_domain,
        "total_books": total_books,
        "total_book_series": total_series,
        "total_comics": total_comics,
        "books": results.books,
        "book_series": results.book_series,
        "comics": results.comics,
    });
    Ok(CommandOutput::new(data, lines.join("\n"))
        .with_warnings(warnings)
        .with_next_steps(next_steps))
}

fn run_comic_info(args: &OnlineComicInfoArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    let root = resolve_data_dir(global)?;
    let settings = load_settings(&root)?;
    let prog = ProgressReporter::new(global, "online.comic_info", 1);
    prog.start(None);
    let (mgr, rx) = start_online(&root, settings.zlib_domain, settings.max_parallel_downloads)?;

    let series: ComicSeriesResult = if let Some(raw) = &args.series_json {
        let val = load_json_arg(raw, "--series-json")?;
        serde_json::from_value(val).map_err(|e| {
            CliError::usage(
                format!("Invalid ComicSeriesResult JSON: {e}"),
                "Pass a single object from `kt online search --json`'s `.data.comics[i]`.",
            )
        })?
    } else if let Some(q) = &args.query {
        let res = wait_for_unified_search(&mgr, &rx, q, Duration::from_secs(30), &prog)?;
        let idx = args.pick.saturating_sub(1);
        res.comics.into_iter().nth(idx).ok_or_else(|| {
            CliError::not_found(
                format!("No comic result #{} for query \"{q}\".", args.pick),
                format!(
                    "Run `kt online search \"{q}\" --kind comics --json` to view valid matches."
                ),
            )
        })?
    } else {
        mgr.shutdown();
        return Err(CliError::usage(
            "Provide `--query <TITLE>` or `--series-json <JSON>`.",
            "Example: `kt online comic-info --query \"Death Note\" --pick 1 --json`",
        ));
    };

    let details = fetch_comic_details(&mgr, &rx, series, &prog)?;
    mgr.shutdown();
    prog.finish(true, 1, 0);

    let mut lines = vec![format!(
        "{} — {} volume(s), {} total chapter(s)",
        details.series.title,
        details.volumes.len(),
        details.total_chapters
    )];
    for v in &details.volumes {
        lines.push(format!(
            "  Vol. {:>3}: {} ({})",
            v.volume_number, v.title, v.chapter_range_label
        ));
    }
    let q_hint = args.query.as_deref().unwrap_or(&details.series.title);
    Ok(CommandOutput::new(
        serde_json::to_value(&details).unwrap_or_default(),
        lines.join("\n"),
    )
    .with_next_steps(vec![NextStep::new(
        "Download volume 1 & convert",
        format!(
            "kt online download --query \"{q_hint}\" --kind comic --pick {} --volumes 1 --convert",
            args.pick
        ),
    )]))
}

fn run_download(args: &OnlineDownloadArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    let root = resolve_data_dir(global)?;
    let settings = load_settings(&root)?;
    let vol_filter = parse_volume_filter(&args.volumes)?;
    let max_par = args.max_parallel.unwrap_or(settings.max_parallel_downloads);

    let prog = ProgressReporter::new(global, "online.download", 1);
    prog.start(Some(
        json!({ "kind": format!("{:?}", args.kind).to_lowercase() }),
    ));
    let (mgr, rx) = start_online(&root, settings.zlib_domain.clone(), max_par)?;

    let mut planned_desc = Vec::new();
    match args.kind {
        DownloadKind::Book => {
            let book: ZlibBook = if let Some(raw) = &args.item_json {
                serde_json::from_value(load_json_arg(raw, "--item-json")?).map_err(|e| {
                    CliError::usage(
                        format!("Invalid ZlibBook JSON: {e}"),
                        "Pass an entry from `.data.books[i]`.",
                    )
                })?
            } else {
                let q = args.query.as_deref().ok_or_else(|| {
                    CliError::usage(
                        "Provide `--query <TITLE>` or `--item-json <JSON>`.",
                        "Example: `kt online download --query \"Dune\" --kind book --pick 1`",
                    )
                })?;
                let res = wait_for_unified_search(&mgr, &rx, q, Duration::from_secs(30), &prog)?;
                res.books
                    .into_iter()
                    .nth(args.pick.saturating_sub(1))
                    .ok_or_else(|| {
                        CliError::not_found(
                            format!("No book result #{} for \"{q}\".", args.pick),
                            format!("Run `kt online search \"{q}\" --kind books --json`."),
                        )
                    })?
            };
            planned_desc.push(json!({ "kind": "book", "title": book.title, "author": book.author, "ext": book.display_extension() }));
            if !global.dry_run {
                mgr.enqueue_book(book);
            }
        }
        DownloadKind::BookSeries => {
            let group: BookSeriesGroup = if let Some(raw) = &args.item_json {
                serde_json::from_value(load_json_arg(raw, "--item-json")?).map_err(|e| {
                    CliError::usage(
                        format!("Invalid BookSeriesGroup JSON: {e}"),
                        "Pass an entry from `.data.book_series[i]`.",
                    )
                })?
            } else {
                let q = args.query.as_deref().ok_or_else(|| {
                    CliError::usage(
                        "Provide `--query <SERIES>` or `--item-json <JSON>`.",
                        "Example: `kt online download --query \"Dune\" --kind book-series --pick 1`",
                    )
                })?;
                let res = wait_for_unified_search(&mgr, &rx, q, Duration::from_secs(30), &prog)?;
                res.book_series
                    .into_iter()
                    .nth(args.pick.saturating_sub(1))
                    .ok_or_else(|| {
                        CliError::not_found(
                            format!("No book series #{} for \"{q}\".", args.pick),
                            format!("Run `kt online search \"{q}\" --kind books --json`."),
                        )
                    })?
            };
            planned_desc.push(json!({ "kind": "book_series", "series": group.series_name, "author": group.author, "sample_count": group.sample_count }));
            if !global.dry_run {
                mgr.enqueue_book_series(
                    group.series_name,
                    group.author,
                    group.language,
                    group.books,
                );
            }
        }
        DownloadKind::Comic => {
            let series: ComicSeriesResult = if let Some(raw) = &args.item_json {
                serde_json::from_value(load_json_arg(raw, "--item-json")?).map_err(|e| {
                    CliError::usage(
                        format!("Invalid ComicSeriesResult JSON: {e}"),
                        "Pass an entry from `.data.comics[i]`.",
                    )
                })?
            } else {
                let q = args.query.as_deref().ok_or_else(|| {
                    CliError::usage(
                        "Provide `--query <SERIES>` or `--item-json <JSON>`.",
                        "Example: `kt online download --query \"Death Note\" --kind comic --pick 1 --volumes 1`",
                    )
                })?;
                let res = wait_for_unified_search(&mgr, &rx, q, Duration::from_secs(30), &prog)?;
                res.comics
                    .into_iter()
                    .nth(args.pick.saturating_sub(1))
                    .ok_or_else(|| {
                        CliError::not_found(
                            format!("No comic result #{} for \"{q}\".", args.pick),
                            format!("Run `kt online search \"{q}\" --kind comics --json`."),
                        )
                    })?
            };
            let details = fetch_comic_details(&mgr, &rx, series, &prog)?;
            let selected: Vec<_> = details
                .volumes
                .into_iter()
                .enumerate()
                .filter(|(i, v)| {
                    vol_filter
                        .as_ref()
                        .is_none_or(|wanted| volume_matches_filter(v, (i + 1) as u32, wanted))
                })
                .map(|(_, v)| v)
                .collect();
            if selected.is_empty() {
                mgr.shutdown();
                return Err(CliError::not_found(
                    format!(
                        "No volumes matched filter '{}' for {}.",
                        args.volumes, details.series.title
                    ),
                    "Run `kt online comic-info` to inspect available volume numbers.",
                ));
            }
            for v in &selected {
                planned_desc.push(json!({ "kind": "comic_volume", "series": details.series.title, "volume": v.volume_number, "title": v.title, "chapters": v.chapter_range_label }));
            }
            if !global.dry_run {
                for v in selected {
                    mgr.enqueue_comic_volume(details.series.clone(), v);
                }
            }
        }
    }

    if global.dry_run {
        mgr.shutdown();
        prog.finish(true, planned_desc.len(), 0);
        return Ok(CommandOutput::new(
            json!({ "dry_run": true, "count": planned_desc.len(), "items": planned_desc, "convert": args.convert || args.send || args.export_to.is_some(), "send": args.send }),
            format!("Dry run: would download {} item(s).", planned_desc.len()),
        ));
    }

    let (downloaded_paths, final_snap, notices) = wait_for_download_queue(&rx, &prog);
    mgr.shutdown();

    let rate_limited = final_snap.tasks.iter().any(|t| t.rate_limited);
    let auth_required = final_snap.tasks.iter().any(|t| t.auth_required);
    if downloaded_paths.is_empty() {
        if rate_limited {
            return Err(CliError::new(
                ErrorCode::RateLimited,
                "Z-Library daily download limit reached.",
            )
            .with_fix(
                "Sign in via `kt online auth login` or wait until your daily quota resets.",
            ));
        }
        if auth_required {
            return Err(CliError::new(
                ErrorCode::AuthRequired,
                "Z-Library account authentication required for this download.",
            )
            .with_fix("Run `ZLIB_PASSWORD=... kt online auth login --email <EMAIL> --password-env ZLIB_PASSWORD`."));
        }
        let reason = final_snap
            .tasks
            .iter()
            .find(|t| t.status == DownloadTaskStatus::Failed)
            .map(|t| t.detail.clone())
            .or_else(|| notices.first().cloned())
            .unwrap_or_else(|| "Download failed with no completed files.".to_owned());
        return Err(CliError::new(ErrorCode::RuntimeError, reason));
    }

    let mut conversions: Vec<ConvertedItemReport> = Vec::new();
    if args.convert || args.send || args.export_to.is_some() {
        let work_root = root.join("cli-work");
        let mut dev = KindleDevice::new();
        let model = if args.send {
            dev.connect()
                .map_err(|e| CliError::from_anyhow(e, "connecting to Kindle"))?
                .detected_model
        } else {
            None
        };
        let layout = args
            .folder_layout
            .map(Into::into)
            .unwrap_or(settings.device_folder_layout);
        let cprog = ProgressReporter::new(global, "online.convert", downloaded_paths.len());
        cprog.start(None);
        for (i, path) in downloaded_paths.iter().enumerate() {
            let (job, res, exported) = convert_single_source(
                path,
                &work_root,
                &settings,
                &args.opts,
                model,
                args.export_to.as_deref(),
                downloaded_paths.len() == 1,
                i + 1,
                downloaded_paths.len(),
                &cprog,
            )?;
            let transfers = if args.send {
                send_conversion_to_device(&mut dev, &job, &res, layout, None, &cprog)?
            } else {
                Vec::new()
            };
            conversions.push(ConvertedItemReport::from_conversion(
                path, &job, res, exported, transfers,
            ));
        }
        let _ = dev.disconnect();
        cprog.finish(true, conversions.len(), 0);
    }

    let files_str: Vec<String> = downloaded_paths
        .iter()
        .map(|p| p.display().to_string())
        .collect();
    let text = format!(
        "Downloaded {} file(s) ({} failed){}.",
        downloaded_paths.len(),
        final_snap.failed_count,
        if conversions.is_empty() {
            String::new()
        } else {
            format!(", converted {}", conversions.len())
        }
    );
    let mut next_steps = Vec::new();
    if conversions.is_empty()
        && let Some(first) = files_str.first()
    {
        next_steps.push(NextStep::new(
            "Convert & send to Kindle",
            format!("kt device send \"{first}\""),
        ));
    }
    Ok(CommandOutput::new(
        json!({
            "completed": downloaded_paths.len(),
            "failed": final_snap.failed_count,
            "files": files_str,
            "tasks": final_snap.tasks,
            "conversions": conversions,
        }),
        text,
    )
    .with_warnings(notices)
    .with_next_steps(next_steps))
}
