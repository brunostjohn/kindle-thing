//! `kt device` primary commands: `status`, `books`, and `send`
//! (delegates `delete`/`meta`/`auto-group`/`pull` to `device_manage`, and `clippings`/`vocab`/`backup`/`fonts`/`eject` to `device_extra`).

use super::{device_extra, device_manage};
use crate::{
    args::{
        DeviceArgs, DeviceCommand, GlobalArgs,
        config::folder_layout_key,
        device::{DeviceBooksArgs, DeviceSendArgs},
    },
    convert_ops::{
        ConvertedItemReport, collect_input_paths, convert_single_source, load_settings,
        resolve_data_dir, send_conversion_to_device, sha256_file,
    },
    error::{CliError, CliResult},
    output::{CommandOutput, NextStep},
    progress::{ProgressMetrics, ProgressReporter},
};
use kt_core::fs_util::human_bytes;
use kt_device::device::{
    CopyOptions, KindleDevice, scan_connected_kindles, scan_mounted_kindle_volumes,
};
use serde_json::{Value, json};
use std::time::Instant;

pub fn run(args: &DeviceArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    match &args.command {
        DeviceCommand::Status => run_status(),
        DeviceCommand::Books(a) => run_books(a, global),
        DeviceCommand::Send(a) => run_send(a, global),
        DeviceCommand::Delete(a) => device_manage::run_delete(a, global),
        DeviceCommand::Meta(a) => device_manage::run_meta(a, global),
        DeviceCommand::AutoGroup(a) => device_manage::run_auto_group(a, global),
        DeviceCommand::PdocUpgrade(a) => device_manage::run_pdoc_upgrade(a, global),
        DeviceCommand::PruneEmpty => device_manage::run_prune_empty(global),
        DeviceCommand::Pull(a) => device_manage::run_pull(a, global),
        DeviceCommand::Clippings(a) => device_extra::run_clippings(a, global),
        DeviceCommand::Vocab(a) => device_extra::run_vocab(a, global),
        DeviceCommand::Backup(a) => device_extra::run_backup(a, global),
        DeviceCommand::Fonts(a) => device_extra::run_fonts(a, global),
        DeviceCommand::Eject => device_extra::run_eject(global),
    }
}

fn run_status() -> CliResult<CommandOutput> {
    let usb_devices: Vec<Value> = scan_connected_kindles()
        .into_iter()
        .map(
            |(id, name, serial)| json!({ "id": format!("{id:?}"), "name": name, "serial": serial }),
        )
        .collect();
    let mounted_volumes: Vec<Value> = scan_mounted_kindle_volumes()
        .into_iter()
        .map(|(path, name)| json!({ "path": path.display().to_string(), "name": name }))
        .collect();

    let mut device = KindleDevice::new();
    let session = match device.connect() {
        Ok(info) => {
            let _ = device.disconnect();
            Some(info)
        }
        Err(_) => None,
    };

    let connected = session.is_some();
    let text = if let Some(info) = &session {
        let storage = match (info.free_bytes, info.total_bytes) {
            (Some(f), Some(t)) => format!(" ({} free / {})", human_bytes(f), human_bytes(t)),
            _ => String::new(),
        };
        let model = info
            .detected_model
            .map(|m| format!(" · {}", m.label()))
            .unwrap_or_default();
        format!("Connected: {}{model}{storage}", info.name)
    } else {
        "No Kindle connected.".to_owned()
    };

    let mut next_steps = Vec::new();
    if connected {
        next_steps.push(NextStep::new(
            "List books on Kindle",
            "kt device books --json",
        ));
        next_steps.push(NextStep::new(
            "Read Kindle highlights",
            "kt device clippings --json",
        ));
    } else {
        next_steps.push(NextStep::new(
            "Run full diagnostics",
            "kt config doctor --json",
        ));
    }

    let data = json!({
        "connected": connected,
        "device": session,
        "usb_devices": usb_devices,
        "mounted_volumes": mounted_volumes,
    });
    Ok(CommandOutput::new(data, text).with_next_steps(next_steps))
}

fn run_books(args: &DeviceBooksArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    let prog = ProgressReporter::new(global, "device.books", 1);
    prog.start(None);
    prog.update(
        "scan",
        "Connecting & scanning Kindle documents/…",
        0.25,
        ProgressMetrics::default(),
    );

    let mut device = KindleDevice::new();
    let mut books = device
        .list_books()
        .map_err(|e| CliError::from_anyhow(e, "listing Kindle books"))?;
    let info = device.info();
    let _ = device.disconnect();
    prog.finish(true, 1, 0);

    if args.only_kindle_thing {
        books.retain(|b| b.in_kindle_thing);
    }
    if let Some(q) = args
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let needle = q.to_ascii_lowercase();
        books.retain(|b| {
            b.title.to_ascii_lowercase().contains(&needle)
                || b.author.to_ascii_lowercase().contains(&needle)
                || b.series.to_ascii_lowercase().contains(&needle)
                || b.documents_path.to_ascii_lowercase().contains(&needle)
        });
    }
    if let Some(s) = args
        .series
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let needle = s.to_ascii_lowercase();
        books.retain(|b| b.series.to_ascii_lowercase().contains(&needle));
    }
    if let Some(f) = args
        .format_filter
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        books.retain(|b| b.format.eq_ignore_ascii_case(f));
    }

    let total = books.len();
    let slice: Vec<_> = books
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
        "{}: showing {} of {total} book(s)",
        info.name,
        slice.len()
    )];
    for b in &slice {
        let pct = b
            .reading_progress_pct
            .map(|p| format!(" · {p}%"))
            .unwrap_or_default();
        let ser = if b.series.is_empty() {
            String::new()
        } else if b.series_index.is_empty() {
            format!(" [{}]", b.series)
        } else {
            format!(" [{} #{}]", b.series, b.series_index)
        };
        lines.push(format!(
            "  [{:<4}] {}{} — {} ({}{pct})  <{}>",
            b.format,
            b.title,
            ser,
            if b.author.is_empty() {
                "Unknown"
            } else {
                &b.author
            },
            human_bytes(b.size),
            b.documents_path
        ));
    }
    if has_more {
        let next_off = args.offset + slice.len();
        lines.push(format!(
            "Next page: kt device books --offset {next_off} --limit {}",
            args.limit
        ));
    }

    let mut next_steps = Vec::new();
    if has_more {
        next_steps.push(NextStep::new(
            "Fetch next page",
            format!(
                "kt device books --offset {} --limit {} --json",
                args.offset + slice.len(),
                args.limit
            ),
        ));
    }
    next_steps.push(NextStep::new(
        "Preview series auto-grouping",
        "kt device auto-group --dry-run",
    ));

    let data = json!({
        "device": info,
        "total": total,
        "offset": args.offset,
        "count": slice.len(),
        "has_more": has_more,
        "books": slice,
    });
    Ok(CommandOutput::new(data, lines.join("\n")).with_next_steps(next_steps))
}

fn run_send(args: &DeviceSendArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    let inputs = collect_input_paths(&args.paths, args.stdin)?;
    let root = resolve_data_dir(global)?;
    let settings = load_settings(&root)?;
    let work_root = args
        .work_dir
        .clone()
        .unwrap_or_else(|| root.join("cli-work"));
    let layout = args
        .folder_layout
        .map(Into::into)
        .unwrap_or(settings.device_folder_layout);
    let layout_key = folder_layout_key(layout);

    if global.dry_run {
        let planned: Vec<Value> = inputs
            .iter()
            .map(|p| {
                let is_kfx = p
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("kfx"));
                json!({
                    "source": p.display().to_string(),
                    "action": if is_kfx && !args.reconvert { "copy_direct_kfx" } else { "convert_and_copy" },
                    "folder_layout": layout_key,
                    "replace_documents_path": args.replace,
                })
            })
            .collect();
        return Ok(CommandOutput::new(
            json!({ "dry_run": true, "count": planned.len(), "items": planned }),
            format!(
                "Dry run: would send {} book(s) to Kindle ({layout_key}).",
                planned.len()
            ),
        ));
    }

    let mut device = KindleDevice::new();
    let info = device
        .connect()
        .map_err(|e| CliError::from_anyhow(e, "connecting to Kindle"))?;

    let prog = ProgressReporter::new(global, "device.send", inputs.len());
    prog.start(Some(json!({ "device": info.name, "layout": layout_key })));

    let single = inputs.len() == 1;
    let mut items = Vec::with_capacity(inputs.len());
    let mut warnings = Vec::new();
    let mut lines = Vec::with_capacity(inputs.len());

    for (idx, path) in inputs.iter().enumerate() {
        let is_kfx = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("kfx"));
        if is_kfx && !args.reconvert {
            let label = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Book")
                .to_owned();
            prog.item_start(idx + 1, inputs.len(), &label, "copying");
            let (sha, bytes) = sha256_file(path)?;
            let started = Instant::now();
            let p_clone = prog.clone();
            let receipt = device
                .copy_with_options(
                    path,
                    &sha,
                    bytes,
                    args.opts.title.as_deref().unwrap_or(&label),
                    CopyOptions {
                        folder_layout: layout,
                        author: args.opts.author.as_deref().unwrap_or(""),
                        series: args.opts.series.as_deref().unwrap_or(""),
                        cancel: None,
                        replace_documents_path: if single {
                            args.replace.as_deref()
                        } else {
                            None
                        },
                        sidecars_dir: None,
                    },
                    move |stage, msg, frac| {
                        let secs = started.elapsed().as_secs_f64();
                        let done_b = ((frac as f64) * (bytes as f64)) as u64;
                        let rate = (secs > 0.05 && done_b > 0)
                            .then(|| (done_b as f64 / 1_048_576.0) / secs);
                        p_clone.update(
                            stage,
                            msg,
                            frac,
                            ProgressMetrics {
                                current: Some(done_b),
                                total: Some(bytes),
                                rate,
                                rate_unit: Some("MB/s".to_owned()),
                                detail: None,
                            },
                        );
                    },
                )
                .map_err(|e| CliError::from_anyhow(e, format!("copying {}", path.display())))?;
            prog.item_done(
                idx + 1,
                inputs.len(),
                &label,
                true,
                Some(json!({ "bytes": bytes })),
            );
            lines.push(format!(
                "Sent \"{label}\" -> {} ({})",
                receipt.path.join("/"),
                human_bytes(bytes)
            ));
            items.push(ConvertedItemReport {
                source: path.display().to_string(),
                title: label,
                author: args.opts.author.clone().unwrap_or_default(),
                series: args.opts.series.clone().unwrap_or_default(),
                kind: "kfx".to_owned(),
                output: path.display().to_string(),
                bytes,
                total_bytes: bytes,
                pages: 0,
                volume_count: 1,
                cached: true,
                elapsed_seconds: started.elapsed().as_secs_f64(),
                exported_path: None,
                split_notice: None,
                transfers: vec![receipt],
            });
            continue;
        }

        let (job, res, _) = convert_single_source(
            path,
            &work_root,
            &settings,
            &args.opts,
            info.detected_model,
            None,
            single,
            idx + 1,
            inputs.len(),
            &prog,
        )?;
        if let Some(n) = &res.split_notice {
            warnings.push(n.clone());
        }
        let receipts = send_conversion_to_device(
            &mut device,
            &job,
            &res,
            layout,
            if single {
                args.replace.as_deref()
            } else {
                None
            },
            &prog,
        )?;
        let remote_paths: Vec<String> = receipts.iter().map(|r| r.path.join("/")).collect();
        lines.push(format!(
            "Sent \"{}\" -> {} ({})",
            res.title,
            remote_paths.join(", "),
            human_bytes(res.total_bytes())
        ));
        items.push(ConvertedItemReport::from_conversion(
            path, &job, res, None, receipts,
        ));
    }

    let _ = device.disconnect();
    prog.finish(true, items.len(), 0);

    Ok(CommandOutput::new(
        json!({ "device": info.name, "count": items.len(), "items": items }),
        lines.join("\n"),
    )
    .with_warnings(warnings)
    .with_next_steps(vec![
        NextStep::new(
            "Verify books on Kindle",
            "kt device books --only-kindle-thing --json",
        ),
        NextStep::new("Safely eject Kindle", "kt device eject"),
    ]))
}
