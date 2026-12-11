//! `kt device` library-management commands: `delete`, `meta`, `auto-group`, `pdoc-upgrade`, `prune-empty`, and `pull`.

use crate::{
    args::{
        GlobalArgs,
        device::{
            DeviceAutoGroupArgs, DeviceDeleteArgs, DeviceMetaArgs, DevicePdocUpgradeArgs,
            DevicePullArgs,
        },
    },
    convert_ops::{load_settings, require_confirmation, resolve_data_dir},
    error::{CliError, CliResult},
    output::{CommandOutput, NextStep},
    progress::{ProgressMetrics, ProgressReporter},
};
use kt_device::{
    auto_group::build_auto_group_plan,
    device::{DeviceMetadataUpdateOptions, KindleDevice},
    pdoc_upgrade::{build_pdoc_upgrade_plan_with_options, collect_selected_pdoc_patches},
};
use kt_kfx::kfx::{KfxMetadataPatch, is_valid_pdoc_id};
use kt_metadata::{AsinLookupEndpoints, normalize_asin};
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
        series_title_format: args.series_format.map(Into::into),
        tags,
        publisher: args.publisher.clone(),
        description: args.description.clone(),
        pub_date: args.pub_date.clone(),
        language: args.language.clone(),
        asin: args.asin.clone(),
    };
    let mut pre_warnings: Vec<String> = Vec::new();
    if let Some(ref raw_asin) = args.asin {
        let trimmed = raw_asin.trim();
        if !trimmed.is_empty() && normalize_asin(trimmed).is_none() && !is_valid_pdoc_id(trimmed) {
            pre_warnings.push(format!(
                "'{trimmed}' is not a real Amazon B0… Kindle ASIN (or 32-char PDOC ID) — saving as PDOC so MTP Kindles keep displaying the embedded KFX cover."
            ));
        }
    }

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
        )
        .with_warnings(pre_warnings));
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
    let mut all_warnings = pre_warnings;
    all_warnings.extend(report.errors.clone());
    Ok(
        CommandOutput::new(serde_json::to_value(&report).unwrap_or_default(), text)
            .with_warnings(all_warnings),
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
    let total_members: usize = plan.proposals.iter().map(|p| p.members.len()).sum();
    let (updated, skipped, errors) = if args.organize_layout.is_none() {
        // Single-scan batch update: avoids re-scanning the entire Kindle per book!
        let patches: Vec<(String, KfxMetadataPatch)> = plan
            .proposals
            .iter()
            .flat_map(|p| {
                p.members
                    .iter()
                    .map(|m| (m.documents_path.clone(), m.patch.clone()))
            })
            .collect();
        let rep = device
            .update_books_metadata_batch(&patches, |cur, tot, fname| {
                prog.update(
                    "applying",
                    &format!("Grouping {fname} ({cur}/{tot})"),
                    cur as f32 / tot.max(1) as f32,
                    ProgressMetrics {
                        current: Some(cur as u64),
                        total: Some(tot as u64),
                        ..Default::default()
                    },
                );
            })
            .map_err(|e| CliError::from_anyhow(e, "applying series auto-group"))?;
        (rep.updated, rep.skipped, rep.errors)
    } else {
        let mut updated = 0usize;
        let mut skipped = 0usize;
        let mut errors = Vec::new();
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
        (updated, skipped, errors)
    };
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

pub fn run_pdoc_upgrade(
    args: &DevicePdocUpgradeArgs,
    global: &GlobalArgs,
) -> CliResult<CommandOutput> {
    if args.to_pdoc {
        if args.targets.is_empty() {
            return Err(CliError::usage(
                "`--to-pdoc` requires at least one `--targets <PATH>` book to downgrade.",
                "Example: `kt device pdoc-upgrade --to-pdoc --targets \"Kindle Thing/Unlisted.kfx\" --apply --yes`",
            ));
        }
        let patches: Vec<(String, KfxMetadataPatch)> = args
            .targets
            .iter()
            .map(|t| {
                let pdoc_id = uuid::Uuid::new_v4().simple().to_string().to_uppercase();
                (
                    t.clone(),
                    KfxMetadataPatch {
                        asin: Some(pdoc_id),
                        ..KfxMetadataPatch::default()
                    },
                )
            })
            .collect();
        if !args.apply || global.dry_run {
            return Ok(CommandOutput::new(
                json!({
                    "dry_run": true,
                    "mode": "to_pdoc",
                    "targets": args.targets,
                }),
                format!(
                    "Dry run: would switch {} book(s) to PDOC so MTP Kindles render embedded KFX covers.",
                    args.targets.len()
                ),
            )
            .with_next_steps(vec![NextStep::new(
                "Apply PDOC downgrade in-place",
                "kt device pdoc-upgrade --to-pdoc --targets <PATH> --apply --yes",
            )]));
        }
        require_confirmation(
            global,
            &format!(
                "switching {} book(s) to PDOC in-place on Kindle",
                patches.len()
            ),
            "kt device pdoc-upgrade --to-pdoc --targets <PATH> --apply",
        )?;
        let prog = ProgressReporter::new(global, "device.pdoc_upgrade", patches.len());
        prog.start(None);
        let mut device = KindleDevice::new();
        let rep = device
            .update_books_metadata_batch(&patches, |cur, tot, fname| {
                prog.update(
                    "patching",
                    &format!("Switching {fname} to PDOC ({cur}/{tot})"),
                    cur as f32 / tot.max(1) as f32,
                    ProgressMetrics {
                        current: Some(cur as u64),
                        total: Some(tot as u64),
                        ..Default::default()
                    },
                );
            })
            .map_err(|e| CliError::from_anyhow(e, "switching books to PDOC"))?;
        let _ = device.disconnect();
        prog.finish(rep.errors.is_empty(), rep.updated, rep.skipped);
        return Ok(CommandOutput::new(
            json!({ "applied": true, "mode": "to_pdoc", "report": rep }),
            format!(
                "Switched {} book(s) to PDOC (skipped {}, {} error(s)).",
                rep.updated,
                rep.skipped,
                rep.errors.len()
            ),
        )
        .with_warnings(rep.errors));
    }

    let prog = ProgressReporter::new(global, "device.pdoc_upgrade", 1);
    prog.start(None);
    prog.update(
        "scan",
        "Scanning Kindle for PDOC / synthetic-ASIN KFX books…",
        0.1,
        ProgressMetrics::default(),
    );

    let mut device = KindleDevice::new();
    let books = device
        .list_books()
        .map_err(|e| CliError::from_anyhow(e, "listing Kindle books for PDOC upgrade"))?;
    let supports_thumbs = device.info().supports_system_thumbnails;

    let endpoints = (!args.offline).then_some(&AsinLookupEndpoints::PROD);
    let target_slice = (!args.targets.is_empty()).then_some(args.targets.as_slice());
    let mut plan = build_pdoc_upgrade_plan_with_options(
        &books,
        target_slice,
        &[],
        endpoints,
        supports_thumbs,
        None,
        |done, total, title| {
            prog.update(
                "matching",
                &format!("Verifying ASIN ({done}/{total}): {title}"),
                0.15 + 0.55 * (done as f32 / total.max(1) as f32),
                ProgressMetrics {
                    current: Some(done as u64),
                    total: Some(total as u64),
                    ..Default::default()
                },
            );
        },
    );
    plan.fill_missing_metadata = args.fill_metadata;

    if !args.apply || global.dry_run {
        let _ = device.disconnect();
        prog.finish(true, plan.ready_count(), plan.no_match_count());
        let mut lines = vec![format!(
            "PDOC upgrade plan: {} ready, {} needs review, {} no match ({} already EBOK, {} non-KFX, {} DRM).",
            plan.ready_count(),
            plan.review_count(),
            plan.no_match_count(),
            plan.skipped_already_ebok,
            plan.skipped_non_kfx,
            plan.skipped_drm
        )];
        if supports_thumbs == Some(false) {
            lines.push("  Note: MTP Kindle detected (no system/thumbnails/) — only verified live-cover B0… ASINs are auto-selected.".into());
        }
        for it in &plan.items {
            let asin_s = it.proposed_asin.as_deref().unwrap_or("-");
            let cov = match it.cover_verified {
                Some(true) => " [live cover]",
                Some(false) => " [NO COVER]",
                None => "",
            };
            lines.push(format!(
                "  [{}] {} -> {} ({}{cov}) — {}",
                if it.enabled { "x" } else { " " },
                it.title,
                asin_s,
                it.confidence.badge_label(),
                it.warning.as_deref().unwrap_or(&it.reason)
            ));
        }
        return Ok(
            CommandOutput::new(json!({ "dry_run": true, "plan": plan }), lines.join("\n"))
                .with_next_steps(vec![NextStep::new(
                    "Apply verified PDOC -> EBOK upgrades in-place",
                    "kt device pdoc-upgrade --apply --yes",
                )]),
        );
    }

    let patches = collect_selected_pdoc_patches(&plan);
    if patches.is_empty() {
        let _ = device.disconnect();
        prog.finish(true, 0, plan.items.len());
        return Ok(CommandOutput::new(
            json!({ "applied": false, "updated": 0, "plan": plan }),
            "No verified PDOC books were auto-selected for EBOK upgrade.",
        ));
    }

    require_confirmation(
        global,
        &format!("upgrading {} PDOC book(s) to EBOK on Kindle", patches.len()),
        "kt device pdoc-upgrade --apply",
    )?;
    let rep = device
        .update_books_metadata_batch(&patches, |cur, tot, fname| {
            prog.update(
                "applying",
                &format!("Upgrading {fname} ({cur}/{tot})"),
                0.70 + 0.30 * (cur as f32 / tot.max(1) as f32),
                ProgressMetrics {
                    current: Some(cur as u64),
                    total: Some(tot as u64),
                    ..Default::default()
                },
            );
        })
        .map_err(|e| CliError::from_anyhow(e, "applying PDOC -> EBOK upgrades"))?;
    let _ = device.disconnect();
    prog.finish(rep.errors.is_empty(), rep.updated, rep.skipped);

    Ok(CommandOutput::new(
        json!({ "applied": true, "report": rep, "plan_summary": {
            "ready": plan.ready_count(),
            "needs_review": plan.review_count(),
            "no_match": plan.no_match_count(),
        }}),
        format!(
            "Upgraded {} book(s) to EBOK (skipped {}, {} error(s)).",
            rep.updated,
            rep.skipped,
            rep.errors.len()
        ),
    )
    .with_warnings(rep.errors))
}

pub fn run_prune_empty(global: &GlobalArgs) -> CliResult<CommandOutput> {
    if global.dry_run {
        return Ok(CommandOutput::new(
            json!({ "dry_run": true }),
            "Dry run: would prune empty non-system subfolders under documents/ (leaving Downloads/ and Kindle Thing/ root untouched).",
        ));
    }
    require_confirmation(
        global,
        "pruning empty subfolders under documents/ on Kindle",
        "kt device prune-empty",
    )?;
    let mut device = KindleDevice::new();
    let pruned = device
        .prune_empty_folders()
        .map_err(|e| CliError::from_anyhow(e, "pruning empty folders on Kindle"))?;
    let _ = device.disconnect();
    Ok(CommandOutput::new(
        json!({ "pruned_count": pruned.len(), "pruned": pruned }),
        if pruned.is_empty() {
            "No empty subfolders found under documents/.".into()
        } else {
            format!(
                "Pruned {} empty subfolder(s) under documents/.",
                pruned.len()
            )
        },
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
