//! `kt book` primary commands: `inspect` and `convert` (delegates `merge`/`split`/`fetch-url` to `book_ops`).

use super::book_ops;
use crate::{
    args::{
        BookArgs, BookCommand, GlobalArgs,
        book::{BookConvertArgs, BookInspectArgs},
    },
    convert_ops::{
        ConvertedItemReport, collect_input_paths, convert_single_source, load_settings,
        resolve_data_dir, send_conversion_to_device, work_folder_for_source,
    },
    error::{CliError, CliResult},
    output::{CommandOutput, NextStep},
    progress::ProgressReporter,
};
use kt_books::books::inspect_source;
use kt_core::fs_util::human_bytes;
use kt_device::device::KindleDevice;
use serde_json::{Value, json};

pub fn run(args: &BookArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    match &args.command {
        BookCommand::Inspect(a) => run_inspect(a, global),
        BookCommand::Convert(a) => run_convert(a, global),
        BookCommand::Merge(a) => book_ops::run_merge(a, global),
        BookCommand::Split(a) => book_ops::run_split(a, global),
        BookCommand::FetchUrl(a) => book_ops::run_fetch_url(a, global),
    }
}

fn run_inspect(args: &BookInspectArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    let inputs = collect_input_paths(&args.paths, args.stdin)?;
    let root = resolve_data_dir(global)?;
    let inspect_dir = root.join("cli-inspect");
    let prog = ProgressReporter::new(global, "book.inspect", inputs.len());
    prog.start(None);

    let mut items = Vec::with_capacity(inputs.len());
    let mut lines = Vec::with_capacity(inputs.len());
    for (idx, path) in inputs.iter().enumerate() {
        let label = path.display().to_string();
        prog.item_start(idx + 1, inputs.len(), &label, "inspect");
        let work = work_folder_for_source(&inspect_dir, path);
        let info = inspect_source(path, &work)
            .map_err(|e| CliError::from_anyhow(e, format!("inspecting {}", path.display())))?;
        let mut entry = serde_json::to_value(&info)
            .map_err(|e| CliError::from_anyhow(e.into(), "serializing inspected book"))?;
        if let Some(map) = entry.as_object_mut() {
            map.insert("source".into(), Value::String(label.clone()));
        }
        let pages_str = if info.pages > 0 {
            format!("{}p · ", info.pages)
        } else {
            String::new()
        };
        let series_str = if info.series.is_empty() {
            String::new()
        } else if info.series_index.is_empty() {
            format!(" [{}]", info.series)
        } else {
            format!(" [{} #{}]", info.series, info.series_index)
        };
        lines.push(format!(
            "[{}] {}{} — {} ({}{})",
            info.kind,
            info.title,
            series_str,
            if info.author.is_empty() {
                "Unknown Author"
            } else {
                &info.author
            },
            pages_str,
            human_bytes(info.source_bytes)
        ));
        items.push(entry);
        prog.item_done(idx + 1, inputs.len(), &info.title, true, None);
    }
    prog.finish(true, items.len(), 0);

    let first_path = inputs[0].display().to_string();
    let data = json!({ "count": items.len(), "items": items });
    Ok(
        CommandOutput::new(data, lines.join("\n")).with_next_steps(vec![
            NextStep::new(
                "Convert to Kindle KFX",
                format!("kt book convert \"{first_path}\""),
            ),
            NextStep::new(
                "Convert & send to Kindle",
                format!("kt device send \"{first_path}\""),
            ),
        ]),
    )
}

fn run_convert(args: &BookConvertArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    let inputs = collect_input_paths(&args.paths, args.stdin)?;
    let root = resolve_data_dir(global)?;
    let settings = load_settings(&root)?;
    let work_root = args
        .work_dir
        .clone()
        .unwrap_or_else(|| root.join("cli-work"));

    if global.dry_run {
        let planned: Vec<Value> = inputs
            .iter()
            .map(|p| {
                json!({
                    "source": p.display().to_string(),
                    "work_folder": work_folder_for_source(&work_root, p).display().to_string(),
                    "export_to": args.export_to.as_ref().map(|d| d.display().to_string()),
                    "send_to_kindle": args.send,
                    "model": args.opts.model.map(|m| kt_core::settings::KindleModel::from(m).as_str()).unwrap_or(settings.kindle_model.as_str()),
                    "profile": args.opts.profile.map(|p| kt_core::settings::SmartCompressionProfile::from(p).as_str()).unwrap_or(settings.smart_compression_profile.as_str()),
                })
            })
            .collect();
        let text = format!(
            "Dry run: would convert {} item(s) into {}{}.",
            planned.len(),
            work_root.display(),
            if args.send { " and send to Kindle" } else { "" }
        );
        return Ok(CommandOutput::new(
            json!({ "dry_run": true, "count": planned.len(), "items": planned }),
            text,
        ));
    }

    let mut device = KindleDevice::new();
    let detected_model = if args.send {
        let info = device
            .connect()
            .map_err(|e| CliError::from_anyhow(e, "connecting to Kindle"))?;
        info.detected_model
    } else {
        None
    };

    let prog = ProgressReporter::new(global, "book.convert", inputs.len());
    prog.start(Some(json!({
        "send": args.send,
        "export_to": args.export_to.as_ref().map(|p| p.display().to_string()),
    })));

    let single = inputs.len() == 1;
    let layout = args
        .folder_layout
        .map(Into::into)
        .unwrap_or(settings.device_folder_layout);
    let mut reports = Vec::with_capacity(inputs.len());
    let mut warnings = Vec::new();
    let mut lines = Vec::with_capacity(inputs.len());

    for (idx, path) in inputs.iter().enumerate() {
        let (job, res, exported) = convert_single_source(
            path,
            &work_root,
            &settings,
            &args.opts,
            detected_model,
            args.export_to.as_deref(),
            single,
            idx + 1,
            inputs.len(),
            &prog,
        )?;
        if let Some(notice) = &res.split_notice {
            warnings.push(notice.clone());
        }
        let transfers = if args.send {
            send_conversion_to_device(&mut device, &job, &res, layout, None, &prog)?
        } else {
            Vec::new()
        };
        let speed = if res.elapsed_seconds > 0.01 && res.pages > 0 {
            format!(" · {:.1} p/s", res.pages as f64 / res.elapsed_seconds)
        } else {
            String::new()
        };
        let cache_tag = if res.cached { " [cached]" } else { "" };
        lines.push(format!(
            "Converted \"{}\" -> {} ({}, {}p, {:.2}s{speed}{cache_tag})",
            res.title,
            exported
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| res.output.clone()),
            human_bytes(res.total_bytes()),
            res.pages,
            res.elapsed_seconds
        ));
        reports.push(ConvertedItemReport::from_conversion(
            path, &job, res, exported, transfers,
        ));
    }
    prog.finish(true, reports.len(), 0);

    let mut next_steps = Vec::new();
    if !args.send
        && let Some(first) = reports.first()
    {
        next_steps.push(NextStep::new(
            "Send to connected Kindle",
            format!("kt device send \"{}\"", first.source),
        ));
    }
    let data = json!({ "count": reports.len(), "items": reports });
    Ok(CommandOutput::new(data, lines.join("\n"))
        .with_warnings(warnings)
        .with_next_steps(next_steps))
}
