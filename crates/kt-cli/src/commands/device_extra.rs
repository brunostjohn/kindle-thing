//! Secondary `kt device` commands: `clippings`, `vocab`, `backup`, `fonts`, `eject`.

use crate::{
    args::{
        GlobalArgs,
        device::{
            ClippingsExportFormat, DeviceBackupArgs, DeviceClippingsArgs, DeviceFontsArgs,
            DeviceVocabArgs, VocabExportFormat,
        },
    },
    convert_ops::{require_confirmation, resolve_data_dir},
    error::{CliError, CliResult},
    output::CommandOutput,
    progress::{ProgressMetrics, ProgressReporter},
};
use kt_core::{fs_util::human_bytes, text::decode_text_bytes};
use kt_device::{
    clippings::{
        BookClippings, export_clippings_json, export_clippings_markdown,
        export_clippings_readwise_csv, parse_clippings,
    },
    device::KindleDevice,
    sdr_backup::{backup_device_sdrs, list_sdr_backups, restore_device_sdrs},
    vocab::{
        export_vocab_anki_tsv, export_vocab_csv, export_vocab_json, export_vocab_markdown,
        parse_vocab_db_bytes_with_wal, parse_vocab_db_file,
    },
};
use serde_json::json;
use std::fs;

pub fn run_clippings(args: &DeviceClippingsArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    let raw_text = if let Some(path) = &args.file {
        let bytes = fs::read(path).map_err(|e| {
            CliError::not_found(
                format!("Couldn't read clippings file {}: {e}", path.display()),
                "Verify the path to My Clippings.txt.",
            )
        })?;
        Some(decode_text_bytes(&bytes))
    } else {
        let mut device = KindleDevice::new();
        let txt = device
            .read_clippings_text()
            .map_err(|e| CliError::from_anyhow(e, "reading Kindle My Clippings.txt"))?;
        let _ = device.disconnect();
        txt
    };

    let mut books: Vec<BookClippings> =
        raw_text.as_deref().map(parse_clippings).unwrap_or_default();

    if let Some(book_filter) = args
        .book
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let needle = book_filter.to_ascii_lowercase();
        books.retain(|b| b.title.to_ascii_lowercase().contains(&needle));
    }
    if let Some(q) = args
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let needle = q.to_ascii_lowercase();
        books.retain_mut(|b| {
            let meta_match = b.title.to_ascii_lowercase().contains(&needle)
                || b.author.to_ascii_lowercase().contains(&needle);
            if !meta_match {
                b.entries
                    .retain(|e| e.body.to_ascii_lowercase().contains(&needle));
            }
            !b.entries.is_empty()
        });
    }

    let mut exported_to = None;
    if let Some(fmt) = args.export {
        let out_path = args.output.as_ref().ok_or_else(|| {
            CliError::usage(
                "`--export` requires `--output <PATH>`.",
                "Example: `kt device clippings --export markdown --output ./highlights.md`",
            )
        })?;
        if !global.dry_run {
            let content = match fmt {
                ClippingsExportFormat::Json => export_clippings_json(&books)
                    .map_err(|e| CliError::from_anyhow(e, "exporting clippings JSON"))?,
                ClippingsExportFormat::Markdown => export_clippings_markdown(&books),
                ClippingsExportFormat::ReadwiseCsv => export_clippings_readwise_csv(&books),
            };
            if let Some(parent) = out_path.parent()
                && !parent.as_os_str().is_empty()
            {
                let _ = fs::create_dir_all(parent);
            }
            fs::write(out_path, content)
                .map_err(|e| CliError::from_anyhow(e.into(), "writing clippings export"))?;
        }
        exported_to = Some(out_path.display().to_string());
    }

    let total_books = books.len();
    let total_entries: usize = books.iter().map(|b| b.entries.len()).sum();
    let shown: Vec<BookClippings> = if args.limit == 0 {
        books
    } else {
        books.into_iter().take(args.limit).collect()
    };

    let mut lines = vec![format!(
        "Clippings: {total_entries} highlight(s)/note(s) across {total_books} book(s){}",
        exported_to
            .as_deref()
            .map(|p| format!(" -> exported to {p}"))
            .unwrap_or_default()
    )];
    for b in &shown {
        lines.push(format!(
            "  • {} ({}) — {} entries",
            b.title,
            b.author,
            b.entries.len()
        ));
    }
    Ok(CommandOutput::new(
        json!({
            "total_books": total_books,
            "total_entries": total_entries,
            "exported_to": exported_to,
            "dry_run": global.dry_run,
            "books": shown,
        }),
        lines.join("\n"),
    ))
}

pub fn run_vocab(args: &DeviceVocabArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    let mut entries = if let Some(path) = &args.file {
        parse_vocab_db_file(path)
            .map_err(|e| CliError::from_anyhow(e, format!("reading {}", path.display())))?
    } else {
        let mut device = KindleDevice::new();
        let raw = device
            .read_vocab_db_with_wal()
            .map_err(|e| CliError::from_anyhow(e, "reading Kindle vocab.db"))?;
        let _ = device.disconnect();
        match raw {
            Some((db, wal)) => parse_vocab_db_bytes_with_wal(&db, wal.as_deref())
                .map_err(|e| CliError::from_anyhow(e, "parsing Kindle vocab.db"))?,
            None => Vec::new(),
        }
    };

    if let Some(lang) = args
        .lang
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        entries.retain(|e| e.lang.eq_ignore_ascii_case(lang));
    }
    if let Some(m) = args.mastered {
        entries.retain(|e| e.mastered == m);
    }
    if let Some(q) = args
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let needle = q.to_ascii_lowercase();
        entries.retain(|e| {
            e.word.to_ascii_lowercase().contains(&needle)
                || e.stem.to_ascii_lowercase().contains(&needle)
                || e.usage.to_ascii_lowercase().contains(&needle)
                || e.book_title.to_ascii_lowercase().contains(&needle)
        });
    }

    let mut exported_to = None;
    if let Some(fmt) = args.export {
        let out_path = args.output.as_ref().ok_or_else(|| {
            CliError::usage(
                "`--export` requires `--output <PATH>`.",
                "Example: `kt device vocab --export anki-tsv --output ./vocab.tsv`",
            )
        })?;
        if !global.dry_run {
            let content = match fmt {
                VocabExportFormat::Json => export_vocab_json(&entries)
                    .map_err(|e| CliError::from_anyhow(e, "exporting vocab JSON"))?,
                VocabExportFormat::Markdown => export_vocab_markdown(&entries),
                VocabExportFormat::Csv => export_vocab_csv(&entries),
                VocabExportFormat::AnkiTsv => export_vocab_anki_tsv(&entries),
            };
            if let Some(parent) = out_path.parent()
                && !parent.as_os_str().is_empty()
            {
                let _ = fs::create_dir_all(parent);
            }
            fs::write(out_path, content)
                .map_err(|e| CliError::from_anyhow(e.into(), "writing vocab export"))?;
        }
        exported_to = Some(out_path.display().to_string());
    }

    let total = entries.len();
    let shown: Vec<_> = if args.limit == 0 {
        entries
    } else {
        entries.into_iter().take(args.limit).collect()
    };

    let mut lines = vec![format!(
        "Vocabulary: {total} word(s) (showing {}){}",
        shown.len(),
        exported_to
            .as_deref()
            .map(|p| format!(" -> exported to {p}"))
            .unwrap_or_default()
    )];
    for e in shown.iter().take(20) {
        lines.push(format!(
            "  • {} [{}] ({}) — {}",
            e.word,
            e.lang,
            if e.mastered { "mastered" } else { "learning" },
            e.book_title
        ));
    }
    Ok(CommandOutput::new(
        json!({
            "total": total,
            "count": shown.len(),
            "exported_to": exported_to,
            "dry_run": global.dry_run,
            "entries": shown,
        }),
        lines.join("\n"),
    ))
}

pub fn run_backup(args: &DeviceBackupArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    let root = resolve_data_dir(global)?;
    let backups_root = args
        .backups_dir
        .clone()
        .unwrap_or_else(|| root.join("sdr-backups"));

    if args.list {
        let backups = list_sdr_backups(&backups_root);
        let lines: Vec<String> = backups
            .iter()
            .map(|b| {
                format!(
                    "  • {} ({}) — {} books, {} files, {}  <{}>",
                    b.id,
                    b.device_name,
                    b.book_count,
                    b.file_count,
                    human_bytes(b.total_bytes),
                    b.path.display()
                )
            })
            .collect();
        return Ok(CommandOutput::new(
            json!({ "backups_dir": backups_root.display().to_string(), "count": backups.len(), "backups": backups }),
            if lines.is_empty() {
                "No .sdr backups found.".to_owned()
            } else {
                lines.join("\n")
            },
        ));
    }

    if let Some(restore_dir) = &args.restore {
        if global.dry_run {
            return Ok(CommandOutput::new(
                json!({ "dry_run": true, "restore": restore_dir.display().to_string() }),
                format!(
                    "Dry run: would restore .sdr backup from {} onto Kindle.",
                    restore_dir.display()
                ),
            ));
        }
        require_confirmation(
            global,
            "restoring .sdr reading progress onto Kindle",
            &format!("kt device backup --restore \"{}\"", restore_dir.display()),
        )?;
        let prog = ProgressReporter::new(global, "device.backup_restore", 1);
        prog.start(None);
        let mut device = KindleDevice::new();
        let (folders, files) = restore_device_sdrs(&mut device, restore_dir, |msg, frac| {
            prog.update("restoring", msg, frac, ProgressMetrics::default());
        })
        .map_err(|e| CliError::from_anyhow(e, "restoring .sdr backup"))?;
        let _ = device.disconnect();
        prog.finish(true, files, 0);
        return Ok(CommandOutput::new(
            json!({ "restored_folders": folders, "restored_files": files, "backup": restore_dir.display().to_string() }),
            format!("Restored {files} file(s) across {folders} .sdr folder(s) onto Kindle."),
        ));
    }

    if global.dry_run {
        return Ok(CommandOutput::new(
            json!({ "dry_run": true, "backups_dir": backups_root.display().to_string() }),
            format!(
                "Dry run: would back up Kindle .sdr folders into {}.",
                backups_root.display()
            ),
        ));
    }

    let prog = ProgressReporter::new(global, "device.backup", 1);
    prog.start(None);
    let mut device = KindleDevice::new();
    let summary = backup_device_sdrs(&mut device, &backups_root, |msg, frac| {
        prog.update("backup", msg, frac, ProgressMetrics::default());
    })
    .map_err(|e| CliError::from_anyhow(e, "backing up Kindle .sdr reading state"))?;
    let _ = device.disconnect();
    prog.finish(true, summary.file_count, 0);

    Ok(CommandOutput::new(
        serde_json::to_value(&summary).unwrap_or_default(),
        format!(
            "Saved backup {} ({} books, {} files, {}) -> {}",
            summary.id,
            summary.book_count,
            summary.file_count,
            human_bytes(summary.total_bytes),
            summary.path.display()
        ),
    ))
}

pub fn run_fonts(args: &DeviceFontsArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    if global.dry_run {
        return Ok(CommandOutput::new(
            json!({ "dry_run": true, "fonts": args.paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>() }),
            format!(
                "Dry run: would install {} font file(s) into Kindle fonts/.",
                args.paths.len()
            ),
        ));
    }
    let mut device = KindleDevice::new();
    let installed = device
        .install_fonts(&args.paths)
        .map_err(|e| CliError::from_anyhow(e, "installing custom fonts onto Kindle"))?;
    let _ = device.disconnect();
    Ok(CommandOutput::new(
        json!({ "installed": installed, "requested": args.paths.len() }),
        format!("Installed {installed} custom font(s) into Kindle fonts/."),
    ))
}

pub fn run_eject(global: &GlobalArgs) -> CliResult<CommandOutput> {
    if global.dry_run {
        return Ok(CommandOutput::new(
            json!({ "dry_run": true, "action": "eject" }),
            "Dry run: would disconnect and eject the connected Kindle.",
        ));
    }
    let mut device = KindleDevice::new();
    device
        .eject()
        .map_err(|e| CliError::from_anyhow(e, "ejecting Kindle"))?;
    Ok(CommandOutput::new(
        json!({ "ejected": true }),
        "Kindle ejected cleanly.",
    ))
}
