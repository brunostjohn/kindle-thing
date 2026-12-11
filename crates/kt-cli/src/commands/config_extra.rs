//! `kt config install-skill` and `kt models` (`status`, `ensure`) implementations.

use crate::{
    args::{GlobalArgs, ModelsArgs, ModelsCommand, config::ConfigInstallSkillArgs},
    error::{CliError, CliResult},
    output::{CommandOutput, NextStep},
    progress::{ProgressMetrics, ProgressReporter},
};
use kt_core::{
    agent_skill::{
        inspect_agent_skills_in, install_agent_skills_in, uninstall_agent_skills_in, user_home_dir,
    },
    fs_util::human_bytes,
};
use kt_media::neural::{
    ALL_MODEL_SPECS, MODEL_FILENAME, MODEL_SHA256, MODEL_URL, ensure_model_path, is_model_cached,
    model_cache_path, neural_model_cache_path,
};
use serde_json::json;
use std::fs;

pub fn run_install_skill(
    args: &ConfigInstallSkillArgs,
    global: &GlobalArgs,
) -> CliResult<CommandOutput> {
    let home = match &args.home {
        Some(dir) => dir.clone(),
        None => {
            user_home_dir().map_err(|e| CliError::from_anyhow(e, "resolving home directory"))?
        }
    };
    let before = inspect_agent_skills_in(&home);

    if global.dry_run {
        let targets: Vec<String> = before
            .targets
            .iter()
            .map(|t| t.skill_file.display().to_string())
            .collect();
        let action = if args.uninstall {
            "remove"
        } else {
            "install/update"
        };
        return Ok(CommandOutput::new(
            json!({
                "dry_run": true,
                "action": action,
                "home": home.display().to_string(),
                "targets": targets,
            }),
            format!(
                "Dry run: would {action} kindle-thing-cli agent skill in {} target(s).",
                targets.len()
            ),
        ));
    }

    if args.uninstall {
        let removed = uninstall_agent_skills_in(&home)
            .map_err(|e| CliError::from_anyhow(e, "uninstalling agent skill"))?;
        let after = inspect_agent_skills_in(&home);
        let removed_paths: Vec<String> = removed.iter().map(|p| p.display().to_string()).collect();
        return Ok(CommandOutput::new(
            json!({
                "uninstalled": true,
                "removed": removed_paths,
                "status": after,
            }),
            if removed.is_empty() {
                "Agent skill was not installed in ~/.agents or ~/.claude.".to_owned()
            } else {
                format!(
                    "Removed kindle-thing-cli skill from {} location(s).",
                    removed.len()
                )
            },
        ));
    }

    let written = install_agent_skills_in(&home)
        .map_err(|e| CliError::from_anyhow(e, "installing agent skill"))?;
    let after = inspect_agent_skills_in(&home);
    let written_paths: Vec<String> = written.iter().map(|p| p.display().to_string()).collect();
    Ok(CommandOutput::new(
        json!({
            "installed": true,
            "paths": written_paths,
            "status": after,
        }),
        format!(
            "Installed kindle-thing-cli agent skill to:\n  • {}",
            written_paths.join("\n  • ")
        ),
    )
    .with_next_steps(vec![NextStep::new(
        "Check full environment health",
        "kt config doctor --json",
    )]))
}

pub fn run_models(args: &ModelsArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    match &args.command {
        ModelsCommand::Status => run_models_status(),
        ModelsCommand::Ensure => run_models_ensure(global),
    }
}

fn run_models_status() -> CliResult<CommandOutput> {
    let mut models_json = Vec::with_capacity(ALL_MODEL_SPECS.len());
    let mut lines = Vec::with_capacity(ALL_MODEL_SPECS.len());
    let mut all_ready = true;
    for spec in ALL_MODEL_SPECS {
        let ready = is_model_cached(spec);
        all_ready &= ready;
        let path = model_cache_path(spec);
        let bytes = fs::metadata(&path).ok().map(|m| m.len());
        models_json.push(json!({
            "id": spec.id,
            "filename": spec.filename,
            "sha256": spec.sha256,
            "url": spec.url,
            "ready": ready,
            "cache_path": path.display().to_string(),
            "bytes": bytes,
        }));
        lines.push(format!(
            "Model {}: {} ({}{})",
            spec.filename,
            if ready { "ready" } else { "not installed" },
            path.display(),
            bytes
                .map(|b| format!(", {}", human_bytes(b)))
                .unwrap_or_default()
        ));
    }
    let cache_path = neural_model_cache_path();
    let bytes = fs::metadata(&cache_path).ok().map(|m| m.len());
    let data = json!({
        "filename": MODEL_FILENAME,
        "sha256": MODEL_SHA256,
        "url": MODEL_URL,
        "ready": all_ready,
        "cache_path": cache_path.display().to_string(),
        "bytes": bytes,
        "models": models_json,
    });
    Ok(CommandOutput::new(data, lines.join("\n")))
}

fn run_models_ensure(global: &GlobalArgs) -> CliResult<CommandOutput> {
    if global.dry_run {
        return Ok(CommandOutput::new(
            json!({
                "dry_run": true,
                "cache_path": neural_model_cache_path().display().to_string(),
                "already_ready": ALL_MODEL_SPECS.iter().all(|&s| is_model_cached(s)),
            }),
            "Dry run: would verify or download Waifu2x & ArtCNN 2x ONNX models.",
        ));
    }
    let prog = ProgressReporter::new(global, "models.ensure", ALL_MODEL_SPECS.len());
    prog.start(None);
    let mut models_json = Vec::with_capacity(ALL_MODEL_SPECS.len());
    let mut lines = Vec::with_capacity(ALL_MODEL_SPECS.len());
    for (idx, spec) in ALL_MODEL_SPECS.iter().enumerate() {
        prog.update(
            "ensure",
            &format!("Checking / downloading {} ONNX model…", spec.display_name),
            (idx as f32 + 0.3) / ALL_MODEL_SPECS.len() as f32,
            ProgressMetrics {
                current: Some(idx as u64),
                total: Some(ALL_MODEL_SPECS.len() as u64),
                ..Default::default()
            },
        );
        let path = ensure_model_path(*spec)
            .map_err(|e| CliError::from_anyhow(e, "ensuring ONNX neural model"))?;
        let bytes = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        models_json.push(json!({
            "id": spec.id,
            "filename": spec.filename,
            "ready": true,
            "path": path.display().to_string(),
            "bytes": bytes,
            "sha256": spec.sha256,
        }));
        lines.push(format!(
            "{} ready: {} ({})",
            spec.display_name,
            path.display(),
            human_bytes(bytes)
        ));
    }
    prog.finish(true, ALL_MODEL_SPECS.len(), 0);
    let primary = neural_model_cache_path();
    let primary_bytes = fs::metadata(&primary).map(|m| m.len()).unwrap_or(0);
    Ok(CommandOutput::new(
        json!({
            "ready": true,
            "path": primary.display().to_string(),
            "bytes": primary_bytes,
            "sha256": MODEL_SHA256,
            "models": models_json,
        }),
        lines.join("\n"),
    ))
}
