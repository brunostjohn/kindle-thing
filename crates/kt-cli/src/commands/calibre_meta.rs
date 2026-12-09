//! `kt calibre` (`scan`, `send`) and `kt metadata` (`search`, `covers`) commands.

use crate::{
    args::{
        CalibreArgs, CalibreCommand, GlobalArgs, MetadataArgs, MetadataCommand,
        online::{CalibreScanArgs, CalibreSendArgs, MetadataCoversArgs, MetadataSearchArgs},
    },
    convert_ops::{
        ConvertedItemReport, convert_single_source, load_settings, resolve_data_dir,
        send_conversion_to_device,
    },
    error::{CliError, CliResult},
    output::{CommandOutput, NextStep},
    progress::{ProgressMetrics, ProgressReporter},
};
use kt_core::image_sniff::detect_image_ext;
use kt_device::device::KindleDevice;
use kt_metadata::{
    MetadataSearchQuery, download_cover_image, fetch_cover_candidates, search_metadata_candidates,
};
use kt_online::calibre::{CalibreBookEntry, scan_calibre_library, search_calibre_books};
use serde_json::{Value, json};
use std::{fs, path::PathBuf};

pub fn run_calibre(args: &CalibreArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    match &args.command {
        CalibreCommand::Scan(a) => run_calibre_scan(a, global),
        CalibreCommand::Send(a) => run_calibre_send(a, global),
    }
}

pub fn run_metadata(args: &MetadataArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    match &args.command {
        MetadataCommand::Search(a) => run_metadata_search(a, global),
        MetadataCommand::Covers(a) => run_metadata_covers(a, global),
    }
}

fn calibre_entry_json(b: &CalibreBookEntry) -> Value {
    json!({
        "book_dir": b.book_dir.display().to_string(),
        "primary_file": b.primary_file.display().to_string(),
        "primary_format": b.primary_format,
        "title": b.title,
        "authors": b.authors,
        "author": b.author_display(),
        "series": b.series,
        "series_index": b.series_index,
        "isbn": b.isbn,
        "asin": b.asin,
        "tags": b.tags,
        "publisher": b.publisher,
        "language": b.language,
        "cover_path": b.cover_path.as_ref().map(|p| p.display().to_string()),
    })
}

fn resolve_calibre_root(
    explicit: Option<&PathBuf>,
    settings: &kt_core::settings::Settings,
) -> CliResult<PathBuf> {
    explicit
        .cloned()
        .or_else(|| settings.calibre_library_path.clone())
        .ok_or_else(|| {
            CliError::config(
                "No Calibre library path configured.",
                "Pass `--library <DIR>` or persist one via `kt config set calibre_library_path=/path/to/Calibre`.",
            )
        })
}

fn run_calibre_scan(args: &CalibreScanArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    let root = resolve_data_dir(global)?;
    let settings = load_settings(&root)?;
    let lib_dir = resolve_calibre_root(args.library.as_ref(), &settings)?;

    let prog = ProgressReporter::new(global, "calibre.scan", 1);
    prog.start(Some(json!({ "library": lib_dir.display().to_string() })));
    let all = scan_calibre_library(&lib_dir, |done, total| {
        let frac = if total > 0 {
            done as f32 / total as f32
        } else {
            0.0
        };
        prog.update(
            "scanning",
            &format!("Scanning Calibre library ({done}/{total})…"),
            frac,
            ProgressMetrics {
                current: Some(done as u64),
                total: Some(total as u64),
                ..Default::default()
            },
        );
    })
    .map_err(|e| CliError::from_anyhow(e, format!("scanning Calibre {}", lib_dir.display())))?;
    prog.finish(true, all.len(), 0);

    let matched: Vec<CalibreBookEntry> = if let Some(q) = &args.query {
        search_calibre_books(&all, q).into_iter().cloned().collect()
    } else {
        all
    };
    let total = matched.len();
    let slice: Vec<CalibreBookEntry> = matched
        .into_iter()
        .skip(args.offset)
        .take(if args.limit == 0 {
            usize::MAX
        } else {
            args.limit
        })
        .collect();
    let has_more = args.offset + slice.len() < total;

    let mut lines = vec![format!(
        "Calibre ({}): showing {} of {total} book(s)",
        lib_dir.display(),
        slice.len()
    )];
    for b in &slice {
        let ser = b
            .series
            .as_deref()
            .map(|s| {
                let idx = b
                    .series_index
                    .as_deref()
                    .map(|i| format!(" #{i}"))
                    .unwrap_or_default();
                format!(" [{s}{idx}]")
            })
            .unwrap_or_default();
        lines.push(format!(
            "  [{:<4}] {}{} — {}",
            b.primary_format,
            b.title,
            ser,
            b.author_display()
        ));
    }

    let items: Vec<Value> = slice.iter().map(calibre_entry_json).collect();
    Ok(CommandOutput::new(
        json!({
            "library": lib_dir.display().to_string(),
            "total": total,
            "offset": args.offset,
            "count": items.len(),
            "has_more": has_more,
            "books": items,
        }),
        lines.join("\n"),
    )
    .with_next_steps(vec![NextStep::new(
        "Convert & send matching Calibre books",
        "kt calibre send --query \"<TITLE>\" --dry-run",
    )]))
}

fn run_calibre_send(args: &CalibreSendArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    let root = resolve_data_dir(global)?;
    let settings = load_settings(&root)?;
    let lib_dir = resolve_calibre_root(args.library.as_ref(), &settings)?;

    let all = scan_calibre_library(&lib_dir, |_, _| {})
        .map_err(|e| CliError::from_anyhow(e, format!("scanning Calibre {}", lib_dir.display())))?;
    let mut matched = search_calibre_books(&all, &args.query);
    if args.limit > 0 {
        matched.truncate(args.limit);
    }
    if matched.is_empty() {
        return Err(CliError::not_found(
            format!("No Calibre books matched query \"{}\".", args.query),
            "Run `kt calibre scan --json` to browse available books.",
        ));
    }

    if global.dry_run {
        let items: Vec<Value> = matched.iter().copied().map(calibre_entry_json).collect();
        return Ok(CommandOutput::new(
            json!({ "dry_run": true, "count": items.len(), "send": !args.no_send, "books": items }),
            format!(
                "Dry run: would convert {} Calibre book(s){}.",
                items.len(),
                if args.no_send {
                    ""
                } else {
                    " and send to Kindle"
                }
            ),
        ));
    }

    let work_root = root.join("cli-work");
    let layout = args
        .folder_layout
        .map(Into::into)
        .unwrap_or(settings.device_folder_layout);
    let mut dev = KindleDevice::new();
    let model = if !args.no_send {
        dev.connect()
            .map_err(|e| CliError::from_anyhow(e, "connecting to Kindle"))?
            .detected_model
    } else {
        None
    };

    let prog = ProgressReporter::new(global, "calibre.send", matched.len());
    prog.start(None);
    let mut reports = Vec::with_capacity(matched.len());
    for (idx, entry) in matched.iter().enumerate() {
        let (job, res, exported) = convert_single_source(
            &entry.book_dir,
            &work_root,
            &settings,
            &args.opts,
            model,
            args.export_to.as_deref(),
            matched.len() == 1,
            idx + 1,
            matched.len(),
            &prog,
        )?;
        let transfers = if !args.no_send {
            send_conversion_to_device(&mut dev, &job, &res, layout, None, &prog)?
        } else {
            Vec::new()
        };
        reports.push(ConvertedItemReport::from_conversion(
            &entry.book_dir,
            &job,
            res,
            exported,
            transfers,
        ));
    }
    let _ = dev.disconnect();
    prog.finish(true, reports.len(), 0);

    Ok(CommandOutput::new(
        json!({ "count": reports.len(), "items": reports }),
        format!("Processed {} Calibre book(s).", reports.len()),
    ))
}

fn run_metadata_search(args: &MetadataSearchArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    let prog = ProgressReporter::new(global, "metadata.search", 1);
    prog.start(None);
    prog.update(
        "search",
        "Querying Apple Books, Google Books, OpenLibrary & manga catalogs…",
        0.3,
        ProgressMetrics::default(),
    );

    let query = MetadataSearchQuery {
        title: args.title.clone(),
        author: args.author.clone(),
        isbn: args.isbn.clone(),
        is_comic: args.kind.eq_ignore_ascii_case("comic"),
    };
    let mut candidates = search_metadata_candidates(&query);
    if args.limit > 0 {
        candidates.truncate(args.limit);
    }
    prog.finish(true, candidates.len(), 0);

    let mut lines = vec![format!(
        "Metadata matches for \"{}\": {}",
        args.title,
        candidates.len()
    )];
    for (i, c) in candidates.iter().enumerate() {
        lines.push(format!(
            "  [{:>2}] [{}] {} — {} (ISBN: {}, ASIN: {})",
            i + 1,
            c.source,
            c.title,
            c.author,
            if c.isbn.is_empty() { "-" } else { &c.isbn },
            if c.asin.is_empty() { "-" } else { &c.asin },
        ));
    }
    Ok(CommandOutput::new(
        json!({ "count": candidates.len(), "candidates": candidates }),
        lines.join("\n"),
    ))
}

fn run_metadata_covers(args: &MetadataCoversArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    let prog = ProgressReporter::new(global, "metadata.covers", 1);
    prog.start(None);
    prog.update(
        "search",
        "Searching cover art candidates…",
        0.3,
        ProgressMetrics::default(),
    );

    let is_comic = args.kind.eq_ignore_ascii_case("comic");
    let mut candidates = fetch_cover_candidates(&args.title, &args.author, &args.isbn, is_comic);
    if args.limit > 0 {
        candidates.truncate(args.limit);
    }

    let mut downloaded = Vec::new();
    if let Some(dir) = &args.download_dir
        && !global.dry_run
    {
        fs::create_dir_all(dir)
            .map_err(|e| CliError::from_anyhow(e.into(), "creating cover download dir"))?;
        for (i, c) in candidates.iter().enumerate() {
            prog.update(
                "download",
                &format!(
                    "Downloading cover {}/{} ({})",
                    i + 1,
                    candidates.len(),
                    c.source
                ),
                0.4 + 0.6 * ((i + 1) as f32 / candidates.len().max(1) as f32),
                ProgressMetrics {
                    current: Some((i + 1) as u64),
                    total: Some(candidates.len() as u64),
                    ..Default::default()
                },
            );
            if let Ok(bytes) = download_cover_image(&c.url) {
                let ext = detect_image_ext(&bytes);
                let path = dir.join(format!("cover-{:02}.{ext}", i + 1));
                if fs::write(&path, &bytes).is_ok() {
                    downloaded.push(json!({ "source": c.source, "url": c.url, "path": path.display().to_string(), "bytes": bytes.len() }));
                }
            }
        }
    }
    prog.finish(true, candidates.len(), 0);

    let lines: Vec<String> = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| format!("  [{:>2}] [{}] {} — {}", i + 1, c.source, c.label, c.url))
        .collect();
    Ok(CommandOutput::new(
        json!({
            "count": candidates.len(),
            "dry_run": global.dry_run,
            "candidates": candidates,
            "downloaded": downloaded,
        }),
        if lines.is_empty() {
            "No cover candidates found.".to_owned()
        } else {
            lines.join("\n")
        },
    ))
}
