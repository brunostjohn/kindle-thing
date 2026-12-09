//! `kt book` transformation & web-capture commands: `merge`, `split`, and `fetch-url`.

use crate::{
    args::{
        GlobalArgs,
        book::{BookFetchUrlArgs, BookMergeArgs, BookSplitArgs, MergeMode},
    },
    convert_ops::{
        ConvertedItemReport, convert_single_source, load_settings, resolve_data_dir,
        send_conversion_to_device,
    },
    error::{CliError, CliResult},
    output::{CommandOutput, NextStep},
    progress::{ProgressMetrics, ProgressReporter},
};
use kt_books::{
    merger::{merge_comic_chapters_to_cbz, merge_documents_to_epub},
    splitter::{SplitMode, split_comic_into_cbz_volumes},
};
use kt_core::{doc_format::detect_doc_format, fs_util::human_bytes};
use kt_device::device::KindleDevice;
use kt_media::images::{is_comic_source, is_pdf_path};
use kt_online::web_article::fetch_web_article_as_book;
use serde_json::{Value, json};
use std::{fs, path::PathBuf, time::Instant};
use uuid::Uuid;

pub fn run_merge(args: &BookMergeArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    let resolved_mode = match args.mode {
        MergeMode::Comic => MergeMode::Comic,
        MergeMode::Epub => MergeMode::Epub,
        MergeMode::Auto => {
            let all_comics = args
                .inputs
                .iter()
                .all(|p| is_comic_source(p) || is_pdf_path(p));
            let all_docs = args.inputs.iter().all(|p| detect_doc_format(p).is_some());
            if all_comics {
                MergeMode::Comic
            } else if all_docs {
                MergeMode::Epub
            } else {
                return Err(CliError::usage(
                    "Couldn't auto-detect merge mode (inputs are mixed or unsupported).",
                    "Pass `--mode comic` for CBZ/CBR/CB7/CBT/image-folders/PDFs or `--mode epub` for rich documents.",
                ));
            }
        }
    };

    if global.dry_run {
        let mode_str = if resolved_mode == MergeMode::Comic {
            "comic_cbz"
        } else {
            "epub_anthology"
        };
        let data = json!({
            "dry_run": true,
            "mode": mode_str,
            "inputs": args.inputs.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            "output": args.output.display().to_string(),
            "title": args.title,
        });
        return Ok(CommandOutput::new(
            data,
            format!(
                "Dry run: would merge {} input(s) ({mode_str}) -> {}",
                args.inputs.len(),
                args.output.display()
            ),
        ));
    }

    let prog = ProgressReporter::new(global, "book.merge", 1);
    prog.start(None);
    prog.item_start(1, 1, &args.title, "merging");

    let count = match resolved_mode {
        MergeMode::Comic => merge_comic_chapters_to_cbz(
            &args.inputs,
            &args.output,
            &args.title,
            &args.author,
            args.series.as_deref(),
            args.volume.as_deref(),
            &args.direction,
            |msg, frac| prog.update("merging", msg, frac, ProgressMetrics::default()),
        )
        .map_err(|e| CliError::from_anyhow(e, "merging comic chapters"))?,
        MergeMode::Epub | MergeMode::Auto => merge_documents_to_epub(
            &args.inputs,
            &args.output,
            &args.title,
            &args.author,
            |msg, frac| prog.update("merging", msg, frac, ProgressMetrics::default()),
        )
        .map_err(|e| CliError::from_anyhow(e, "merging documents to EPUB"))?,
    };

    let bytes = fs::metadata(&args.output).map(|m| m.len()).unwrap_or(0);
    let unit = if resolved_mode == MergeMode::Comic {
        "pages"
    } else {
        "chapters"
    };
    prog.item_done(
        1,
        1,
        &args.title,
        true,
        Some(json!({ "bytes": bytes, unit: count })),
    );
    prog.finish(true, 1, 0);

    let out_str = args.output.display().to_string();
    let data = json!({
        "output": out_str,
        "title": args.title,
        "bytes": bytes,
        "count": count,
        "unit": unit,
        "inputs": args.inputs.len(),
    });
    Ok(CommandOutput::new(
        data,
        format!(
            "Merged {} inputs into \"{}\" ({count} {unit}, {})",
            args.inputs.len(),
            args.output.display(),
            human_bytes(bytes)
        ),
    )
    .with_next_steps(vec![NextStep::new(
        "Convert merged volume to KFX",
        format!("kt book convert \"{}\"", args.output.display()),
    )]))
}

pub fn run_split(args: &BookSplitArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    let mode = if let Some(mb) = args.max_mb {
        SplitMode::MaxSizeMb(mb)
    } else if let Some(pages) = args.max_pages {
        SplitMode::MaxPages(pages)
    } else if let Some(parts) = args.parts {
        SplitMode::Parts(parts)
    } else {
        SplitMode::MaxSizeMb(1800)
    };
    let base_name = args.base_name.clone().unwrap_or_else(|| {
        args.source
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Volume")
            .to_owned()
    });

    if global.dry_run {
        let data = json!({
            "dry_run": true,
            "source": args.source.display().to_string(),
            "output_dir": args.output_dir.display().to_string(),
            "base_name": base_name,
            "mode": mode,
            "trim_start": args.trim_start,
            "trim_end": args.trim_end,
        });
        return Ok(CommandOutput::new(
            data,
            format!(
                "Dry run: would split {} into {} ({mode:?})",
                args.source.display(),
                args.output_dir.display()
            ),
        ));
    }

    let prog = ProgressReporter::new(global, "book.split", 1);
    prog.start(None);
    prog.item_start(1, 1, &base_name, "splitting");
    let started = Instant::now();
    let res = split_comic_into_cbz_volumes(
        &args.source,
        &args.output_dir,
        &base_name,
        mode,
        args.trim_start,
        args.trim_end,
        None,
        |done, total| {
            let frac = if total > 0 {
                done as f32 / total as f32
            } else {
                0.0
            };
            let secs = started.elapsed().as_secs_f64();
            let rate = (secs > 0.05 && done > 0).then(|| done as f64 / secs);
            prog.update(
                "splitting",
                &format!("Writing page {done} of {total}"),
                frac,
                ProgressMetrics {
                    current: Some(done as u64),
                    total: Some(total as u64),
                    rate,
                    rate_unit: Some("pages/s".to_owned()),
                    detail: None,
                },
            );
        },
    )
    .map_err(|e| CliError::from_anyhow(e, format!("splitting {}", args.source.display())))?;

    let parts: Vec<Value> = res
        .output_paths
        .iter()
        .zip(res.part_page_counts.iter())
        .enumerate()
        .map(|(i, (p, &pages))| {
            let bytes = fs::metadata(p).map(|m| m.len()).unwrap_or(0);
            json!({ "part": i + 1, "path": p.display().to_string(), "pages": pages, "bytes": bytes })
        })
        .collect();
    prog.item_done(
        1,
        1,
        &base_name,
        true,
        Some(json!({ "parts": parts.len() })),
    );
    prog.finish(true, 1, 0);

    let text = format!(
        "Split {} into {} CBZ volume(s) in {}",
        args.source.display(),
        parts.len(),
        args.output_dir.display()
    );
    Ok(CommandOutput::new(
        json!({ "count": parts.len(), "items": parts }),
        text,
    ))
}

pub fn run_fetch_url(args: &BookFetchUrlArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    let root = resolve_data_dir(global)?;
    let out_dir = args
        .output_dir
        .clone()
        .unwrap_or_else(|| root.join("staged"));
    if global.dry_run {
        let data = json!({
            "dry_run": true,
            "url": args.url,
            "output_dir": out_dir.display().to_string(),
            "convert": args.convert || args.send,
            "send": args.send,
        });
        return Ok(CommandOutput::new(
            data,
            format!(
                "Dry run: would fetch {} into {}",
                args.url,
                out_dir.display()
            ),
        ));
    }

    let prog = ProgressReporter::new(global, "book.fetch_url", 1);
    prog.start(Some(json!({ "url": args.url })));
    prog.item_start(1, 1, &args.url, "fetch");
    let book = fetch_web_article_as_book(&args.url, |msg, frac| {
        prog.update("fetch", msg, frac * 0.9, ProgressMetrics::default());
    })
    .map_err(|e| CliError::from_anyhow(e, format!("fetching {}", args.url)))?;

    fs::create_dir_all(&out_dir)
        .map_err(|e| CliError::from_anyhow(e.into(), "creating output dir"))?;
    let slug: String = book
        .title
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .chars()
        .take(64)
        .collect();
    let stem = if slug.is_empty() { "Article" } else { &slug };
    let dest: PathBuf = out_dir.join(format!(
        "{stem}-{}.epub",
        &Uuid::new_v4().simple().to_string()[..6]
    ));
    prog.update(
        "package",
        "Writing clean EPUB 3…",
        0.95,
        ProgressMetrics::default(),
    );
    kt_doc_formats::doc_formats::write_normalized_book_as_epub(&book, &dest, "", "")
        .map_err(|e| CliError::from_anyhow(e, "packaging web article as EPUB"))?;
    prog.item_done(
        1,
        1,
        &book.title,
        true,
        Some(json!({ "epub": dest.display().to_string() })),
    );
    prog.finish(true, 1, 0);

    let mut conv_report: Option<ConvertedItemReport> = None;
    if args.convert || args.send {
        let settings = load_settings(&root)?;
        let work_root = root.join("cli-work");
        let mut dev = KindleDevice::new();
        let model = if args.send {
            dev.connect()
                .map_err(|e| CliError::from_anyhow(e, "connecting to Kindle"))?
                .detected_model
        } else {
            None
        };
        let cprog = ProgressReporter::new(global, "book.convert", 1);
        cprog.start(None);
        let (job, res, _) = convert_single_source(
            &dest, &work_root, &settings, &args.opts, model, None, true, 1, 1, &cprog,
        )?;
        let transfers = if args.send {
            send_conversion_to_device(
                &mut dev,
                &job,
                &res,
                settings.device_folder_layout,
                None,
                &cprog,
            )?
        } else {
            Vec::new()
        };
        cprog.finish(true, 1, 0);
        conv_report = Some(ConvertedItemReport::from_conversion(
            &dest, &job, res, None, transfers,
        ));
    }

    let data = json!({
        "url": args.url,
        "title": book.title,
        "authors": book.authors,
        "epub": dest.display().to_string(),
        "conversion": conv_report,
    });
    Ok(CommandOutput::new(
        data,
        format!("Fetched \"{}\" -> {}", book.title, dest.display()),
    )
    .with_next_steps(vec![NextStep::new(
        "Send to Kindle",
        format!("kt device send \"{}\"", dest.display()),
    )]))
}
