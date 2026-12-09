//! `kt device` library-management commands: `delete`, `meta`, `auto-group`, and `pull`.

use crate::{
    args::{
        GlobalArgs,
        device::{DeviceAutoGroupArgs, DeviceDeleteArgs, DeviceMetaArgs, DevicePullArgs},
    },
    convert_ops::{load_settings, require_confirmation, resolve_data_dir},
    error::{CliError, CliResult},
    output::{CommandOutput, NextStep},
    progress::{ProgressMetrics, ProgressReporter},
};
use kt_device::{
    auto_group::build_auto_group_plan,
    device::{DeviceMetadataUpdateOptions, KindleDevice},
};
use kt_kfx::kfx::KfxMetadataPatch;
use serde_json::json;

pub fn run_delete(args: &DeviceDeleteArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    if global.dry_run {
        return Ok(CommandOutput::new(
            json!({ "dry_run": true, "targets": args.targets }),
            format!(
                "Dry run: would delete {} target(s) from Kindle (plus unshared .sdr folders).",
                args.targets.len()
            ),
        ));
    }
    require_confirmation(
        global,
        &format!("deleting {} book(s) from Kindle", args.targets.len()),
        &format!("kt device delete \"{}\"", args.targets[0]),
    )?;
    let mut device = KindleDevice::new();
    let deleted = device
        .delete_books(&args.targets)
        .map_err(|e| CliError::from_anyhow(e, "deleting books from Kindle"))?;
    let _ = device.disconnect();
    Ok(CommandOutput::new(
        json!({ "deleted": deleted, "requested": args.targets.len(), "targets": args.targets }),
        format!("Deleted {deleted} book(s) (and unshared .sdr sidecars) from Kindle."),
    )
    .with_next_steps(vec![NextStep::new(
        "List remaining books",
        "kt device books --json",
    )]))
}

pub fn run_meta(args: &DeviceMetaArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    let tags = args.tags.as_ref().map(|raw| {
        raw.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    });
    let patch = KfxMetadataPatch {
        title: args.title.clone(),
        author: args.author.clone(),
        series: args.series.clone(),
        series_index: args.series_index.clone(),
        tags,
        publisher: args.publisher.clone(),
        language: args.language.clone(),
        asin: args.asin.clone(),
        ..Default::default()
    };
    let opts = DeviceMetadataUpdateOptions {
        targets: args.targets.clone(),
        patch,
        auto_number_series: args.auto_number,
        start_index: args.start_index,
        organize_folder_layout: args.organize_layout.map(Into::into),
    };
    if global.dry_run {
        return Ok(CommandOutput::new(
            json!({ "dry_run": true, "options": opts }),
            format!(
                "Dry run: would patch KFX metadata in-place on {} target(s).",
                opts.targets.len()
            ),
        ));
    }

    let prog = ProgressReporter::new(global, "device.meta", opts.targets.len());
    prog.start(None);
    let mut device = KindleDevice::new();
    let report = device
        .update_books_metadata_in_place(&opts, |cur, tot, fname| {
            let frac = cur as f32 / tot.max(1) as f32;
            prog.update(
                "patching",
                &format!("Patching {fname} ({cur}/{tot})"),
                frac,
                ProgressMetrics {
                    current: Some(cur as u64),
                    total: Some(tot as u64),
                    ..Default::default()
                },
            );
        })
        .map_err(|e| CliError::from_anyhow(e, "patching Kindle KFX metadata"))?;
    let _ = device.disconnect();
    prog.finish(report.errors.is_empty(), report.updated, report.skipped);

    let text = format!(
        "Updated {} KFX book(s), skipped {} ({} error(s)).",
        report.updated,
        report.skipped,
        report.errors.len()
    );
    Ok(
        CommandOutput::new(serde_json::to_value(&report).unwrap_or_default(), text)
            .with_warnings(report.errors),
    )
}

pub fn run_auto_group(args: &DeviceAutoGroupArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    let root = resolve_data_dir(global)?;
    let settings = load_settings(&root)?;
    let fmt = args
        .series_format
        .map(Into::into)
        .unwrap_or(settings.series_title_format);

    let prog = ProgressReporter::new(global, "device.auto_group", 1);
    prog.start(None);
    prog.update(
        "scan",
        "Scanning Kindle books for series clusters…",
        0.2,
        ProgressMetrics::default(),
    );

    let mut device = KindleDevice::new();
    let books = device
        .list_books()
        .map_err(|e| CliError::from_anyhow(e, "listing Kindle books for auto-group"))?;
    let plan = build_auto_group_plan(&books, fmt);

    if !args.apply || global.dry_run {
        let _ = device.disconnect();
        prog.finish(true, 1, 0);
        let mut lines = vec![format!(
            "Detected {} series cluster(s) ({} already grouped, {} non-KFX skipped, {} DRM skipped).",
            plan.proposals.len(),
            plan.already_grouped,
            plan.skipped_non_kfx,
            plan.skipped_drm
        )];
        for p in &plan.proposals {
            lines.push(format!(
                "  • {} ({} books) — {}",
                p.series_name,
                p.members.len(),
                p.reason
            ));
        }
        return Ok(
            CommandOutput::new(json!({ "dry_run": true, "plan": plan }), lines.join("\n"))
                .with_next_steps(vec![NextStep::new(
                    "Apply series grouping in-place",
                    "kt device auto-group --apply --yes",
                )]),
        );
    }

    require_confirmation(
        global,
        "patching series metadata in-place on Kindle",
        "kt device auto-group --apply",
    )?;
    let mut updated = 0usize;
    let mut skipped = 0usize;
    let mut errors = Vec::new();
    let total_members: usize = plan.proposals.iter().map(|p| p.members.len()).sum();
    let mut done = 0usize;
    for proposal in &plan.proposals {
        for member in &proposal.members {
            done += 1;
            prog.update(
                "applying",
                &format!(
                    "Grouping {} -> {} #{}",
                    member.current_title, proposal.series_name, member.proposed_index
                ),
                done as f32 / total_members.max(1) as f32,
                ProgressMetrics {
                    current: Some(done as u64),
                    total: Some(total_members as u64),
                    ..Default::default()
                },
            );
            let opts = DeviceMetadataUpdateOptions {
                targets: vec![member.documents_path.clone()],
                patch: member.patch.clone(),
                auto_number_series: false,
                start_index: 1,
                organize_folder_layout: args.organize_layout.map(Into::into),
            };
            let rep = device
                .update_books_metadata_in_place(&opts, |_, _, _| {})
                .map_err(|e| CliError::from_anyhow(e, "applying series auto-group"))?;
            updated += rep.updated;
            skipped += rep.skipped;
            errors.extend(rep.errors);
        }
    }
    let _ = device.disconnect();
    prog.finish(errors.is_empty(), updated, skipped);

    Ok(CommandOutput::new(
        json!({ "applied": true, "clusters": plan.proposals.len(), "updated": updated, "skipped": skipped, "errors": errors }),
        format!(
            "Applied {} series cluster(s): updated {updated} book(s), skipped {skipped}.",
            plan.proposals.len()
        ),
    ))
}

pub fn run_pull(args: &DevicePullArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    if global.dry_run {
        return Ok(CommandOutput::new(
            json!({ "dry_run": true, "targets": args.targets, "output_dir": args.output_dir.display().to_string() }),
            format!(
                "Dry run: would pull {} book(s) into {}",
                args.targets.len(),
                args.output_dir.display()
            ),
        ));
    }
    let prog = ProgressReporter::new(global, "device.pull", args.targets.len());
    prog.start(None);
    let mut device = KindleDevice::new();
    let (pulled, errors) = device
        .download_books_for_reprocess(&args.targets, &args.output_dir, |cur, tot, name| {
            prog.update(
                "pulling",
                &format!("Pulling {name} ({cur}/{tot})"),
                cur as f32 / tot.max(1) as f32,
                ProgressMetrics {
                    current: Some(cur as u64),
                    total: Some(tot as u64),
                    ..Default::default()
                },
            );
        })
        .map_err(|e| CliError::from_anyhow(e, "pulling books from Kindle"))?;
    let _ = device.disconnect();
    prog.finish(errors.is_empty(), pulled.len(), errors.len());

    let lines: Vec<String> = pulled
        .iter()
        .map(|p| {
            format!(
                "Pulled {} -> {}",
                p.origin_documents_path,
                p.local_path.display()
            )
        })
        .collect();
    Ok(CommandOutput::new(
        json!({ "count": pulled.len(), "items": pulled, "errors": errors }),
        if lines.is_empty() {
            "No books pulled.".into()
        } else {
            lines.join("\n")
        },
    )
    .with_warnings(errors))
}
