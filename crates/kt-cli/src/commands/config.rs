//! `kt config` (`path`, `show`, `set`, `profiles`, `doctor`, `install-skill`).

use super::config_extra;
use crate::{
    args::{ConfigArgs, ConfigCommand, GlobalArgs, config::ConfigSetArgs},
    convert_ops::{load_settings, resolve_data_dir},
    error::{CliError, CliResult},
    output::{CommandOutput, NextStep},
};
use kt_core::{
    agent_skill::inspect_agent_skills,
    settings::{
        ColorProfile, ComicAiModel, ComicPanelMode, ComicSharpen, ComicUpscale, DeviceFolderLayout,
        InkWeight, KindleModel, SeriesTitleFormat, Settings, SmartCompressionProfile, SpreadMode,
    },
};
use kt_device::device::{KindleDevice, scan_connected_kindles, scan_mounted_kindle_volumes};
use kt_media::neural::{is_neural_model_cached, neural_model_cache_path};
use kt_online::{calibre::is_calibre_library_root, zlibrary::ZlibSession};
use serde_json::{Value, json};
use std::path::PathBuf;

pub fn run_config(args: &ConfigArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    match &args.command {
        ConfigCommand::Path => run_path(global),
        ConfigCommand::Show => run_show(global),
        ConfigCommand::Set(a) => run_set(a, global),
        ConfigCommand::Profiles => run_profiles(global),
        ConfigCommand::Doctor => run_doctor(global),
        ConfigCommand::InstallSkill(a) => config_extra::run_install_skill(a, global),
    }
}

fn run_path(global: &GlobalArgs) -> CliResult<CommandOutput> {
    let root = resolve_data_dir(global)?;
    let settings_file = root.join("settings.json");
    let data = json!({
        "data_dir": root.display().to_string(),
        "settings_file": settings_file.display().to_string(),
        "settings_exists": settings_file.is_file(),
        "work_dir": root.join("cli-work").display().to_string(),
        "backups_dir": root.join("sdr-backups").display().to_string(),
        "neural_model_cache": neural_model_cache_path().display().to_string(),
    });
    let text = format!(
        "Data dir:      {}\nSettings file: {} ({})",
        root.display(),
        settings_file.display(),
        if settings_file.is_file() {
            "exists"
        } else {
            "default"
        }
    );
    Ok(CommandOutput::new(data, text))
}

fn run_show(global: &GlobalArgs) -> CliResult<CommandOutput> {
    let root = resolve_data_dir(global)?;
    let settings = load_settings(&root)?;
    let val = serde_json::to_value(&settings)
        .map_err(|e| CliError::from_anyhow(e.into(), "serializing settings"))?;
    let text = format!(
        "Kindle model:         {}\nCompression profile:  {}\nColor profile:        {}\nComic upscale:        {}\nComic AI model:       {}\nFolder layout:        {}\nSeries format:        {}\nCalibre library:      {}\nZ-Library domain:     {}\nMax parallel DL:      {}",
        settings.kindle_model.as_str(),
        settings.smart_compression_profile.as_str(),
        settings.color_profile.as_str(),
        settings.comic_upscale.as_str(),
        settings.comic_ai_model.as_str(),
        crate::args::config::folder_layout_key(settings.device_folder_layout),
        settings.series_title_format.as_str(),
        settings
            .calibre_library_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "(unset)".into()),
        if settings.zlib_domain.is_empty() {
            "auto"
        } else {
            &settings.zlib_domain
        },
        settings.max_parallel_downloads,
    );
    Ok(
        CommandOutput::new(val, text).with_next_steps(vec![NextStep::new(
            "Update a setting",
            "kt config set kindle_model=colorsoft smart_compression_profile=crisp",
        )]),
    )
}

fn parse_bool(raw: &str, key: &str) -> CliResult<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        _ => Err(CliError::config(
            format!("Invalid boolean '{raw}' for '{key}'."),
            format!("Use `{key}=true` or `{key}=false`."),
        )),
    }
}

fn apply_setting_pair(settings: &mut Settings, key: &str, val: &str) -> CliResult<()> {
    let k = key.trim().to_ascii_lowercase();
    let v = val.trim();
    let vl = v.to_ascii_lowercase();
    match k.as_str() {
        "kindle_model" => {
            settings.kindle_model = match vl.as_str() {
                "auto" => KindleModel::Auto,
                "paperwhite11" | "paperwhite_11" => KindleModel::Paperwhite11,
                "paperwhite12" | "paperwhite_12" => KindleModel::Paperwhite12,
                "colorsoft" => KindleModel::Colorsoft,
                "scribe" => KindleModel::Scribe,
                "scribe_11" | "scribe11" => KindleModel::Scribe11,
                "scribe_colorsoft" | "scribecolorsoft" => KindleModel::ScribeColorsoft,
                "basic" => KindleModel::Basic,
                "oasis" => KindleModel::Oasis,
                _ => {
                    return Err(CliError::config(
                        format!("Invalid kindle_model '{v}'."),
                        "Valid: auto, paperwhite_11, paperwhite_12, colorsoft, scribe, scribe_11, scribe_colorsoft, basic, oasis.",
                    ));
                }
            };
        }
        "smart_compression_profile" | "compression_profile" => {
            settings.smart_compression_profile = match vl.as_str() {
                "default" => SmartCompressionProfile::Default,
                "crisp" => SmartCompressionProfile::Crisp,
                "compact" => SmartCompressionProfile::Compact,
                _ => {
                    return Err(CliError::config(
                        format!("Invalid profile '{v}'."),
                        "Valid: default, crisp, compact.",
                    ));
                }
            };
        }
        "color_profile" => {
            settings.color_profile = match vl.as_str() {
                "auto" => ColorProfile::Auto,
                "standard" => ColorProfile::Standard,
                "vivid" => ColorProfile::Vivid,
                "hyper" => ColorProfile::Hyper,
                _ => {
                    return Err(CliError::config(
                        format!("Invalid color_profile '{v}'."),
                        "Valid: auto, standard, vivid, hyper.",
                    ));
                }
            };
        }
        "comic_upscale" => {
            settings.comic_upscale = match vl.as_str() {
                "auto" => ComicUpscale::Auto,
                "off" => ComicUpscale::Off,
                "fast" => ComicUpscale::Fast,
                "ai" => ComicUpscale::Ai,
                _ => {
                    return Err(CliError::config(
                        format!("Invalid comic_upscale '{v}'."),
                        "Valid: auto, off, fast, ai.",
                    ));
                }
            };
        }
        "comic_ai_model" | "ai_model" => {
            settings.comic_ai_model = match vl.as_str() {
                "hybrid" => ComicAiModel::Hybrid,
                "artcnn" | "fast" => ComicAiModel::Artcnn,
                "waifu2x" | "cunet" | "quality" => ComicAiModel::Waifu2x,
                _ => {
                    return Err(CliError::config(
                        format!("Invalid comic_ai_model '{v}'."),
                        "Valid: hybrid, artcnn, waifu2x.",
                    ));
                }
            };
        }
        "spread_mode" => {
            settings.spread_mode = match vl.as_str() {
                "keep" => SpreadMode::Keep,
                "split" => SpreadMode::Split,
                "rotate" => SpreadMode::Rotate,
                "both" => SpreadMode::Both,
                _ => {
                    return Err(CliError::config(
                        format!("Invalid spread_mode '{v}'."),
                        "Valid: keep, split, rotate, both.",
                    ));
                }
            };
        }
        "panel_mode" => {
            settings.panel_mode = match vl.as_str() {
                "virtual_panels" | "virtual" => ComicPanelMode::VirtualPanels,
                "guided_view" | "guided" => ComicPanelMode::GuidedView,
                "off" => ComicPanelMode::Off,
                _ => {
                    return Err(CliError::config(
                        format!("Invalid panel_mode '{v}'."),
                        "Valid: virtual_panels, guided_view, off.",
                    ));
                }
            };
        }
        "ink_weight" => {
            settings.ink_weight = match vl.as_str() {
                "off" => InkWeight::Off,
                "subtle" => InkWeight::Subtle,
                "bold" => InkWeight::Bold,
                _ => {
                    return Err(CliError::config(
                        format!("Invalid ink_weight '{v}'."),
                        "Valid: off, subtle, bold.",
                    ));
                }
            };
        }
        "comic_sharpen" => {
            settings.comic_sharpen = match vl.as_str() {
                "off" => ComicSharpen::Off,
                "subtle" => ComicSharpen::Subtle,
                "medium" => ComicSharpen::Medium,
                "crisp" => ComicSharpen::Crisp,
                _ => {
                    return Err(CliError::config(
                        format!("Invalid comic_sharpen '{v}'."),
                        "Valid: off, subtle, medium, crisp.",
                    ));
                }
            };
        }
        "device_folder_layout" => {
            settings.device_folder_layout = match vl.as_str() {
                "flat" => DeviceFolderLayout::Flat,
                "author" | "by_author" | "by-author" => DeviceFolderLayout::ByAuthor,
                "author_series" | "author-series" | "by_author_series" | "by-author-series" => {
                    DeviceFolderLayout::ByAuthorSeries
                }
                "series" | "by_series" | "by-series" => DeviceFolderLayout::BySeries,
                _ => {
                    return Err(CliError::config(
                        format!("Invalid device_folder_layout '{v}'."),
                        "Valid: flat, by_author, by_series, by_author_series.",
                    ));
                }
            };
        }
        "series_title_format" => {
            settings.series_title_format = match vl.as_str() {
                "sort_only" | "sort-only" => SeriesTitleFormat::SortOnly,
                "prefix_series" | "prefix-series" | "title_prefix" => {
                    SeriesTitleFormat::PrefixSeries
                }
                "suffix_series" | "suffix-series" | "series_colon" => {
                    SeriesTitleFormat::SuffixSeries
                }
                "off" => SeriesTitleFormat::Off,
                _ => {
                    return Err(CliError::config(
                        format!("Invalid series_title_format '{v}'."),
                        "Valid: sort_only, prefix_series, suffix_series, off.",
                    ));
                }
            };
        }
        "crop_margins" => settings.crop_margins = parse_bool(v, &k)?,
        "clean_scans" => settings.clean_scans = parse_bool(v, &k)?,
        "auto_deskew" => settings.auto_deskew = parse_bool(v, &k)?,
        "hdv_tiles" => settings.hdv_tiles = parse_bool(v, &k)?,
        "smart_bw_compression" => settings.smart_bw_compression = parse_bool(v, &k)?,
        "one_bit_bw" => settings.one_bit_bw = parse_bool(v, &k)?,
        "four_bit_png" => settings.four_bit_png = parse_bool(v, &k)?,
        "generate_xray" => settings.generate_xray = parse_bool(v, &k)?,
        "generate_wordwise" => settings.generate_wordwise = parse_bool(v, &k)?,
        "calibre_library_path" => {
            settings.calibre_library_path = (!v.is_empty()).then(|| PathBuf::from(v));
        }
        "zlib_domain" => settings.zlib_domain = v.to_owned(),
        "max_parallel_downloads" => {
            let n: usize = v.parse().map_err(|_| {
                CliError::config(
                    format!("Invalid integer '{v}' for max_parallel_downloads."),
                    "Use 1..=8.",
                )
            })?;
            settings.max_parallel_downloads = n.clamp(1, 8);
        }
        _ => {
            return Err(CliError::config(
                format!("Unknown setting key '{key}'."),
                "Run `kt config show --json` to inspect valid setting keys.",
            ));
        }
    }
    Ok(())
}

fn run_set(args: &ConfigSetArgs, global: &GlobalArgs) -> CliResult<CommandOutput> {
    let root = resolve_data_dir(global)?;
    let mut settings = load_settings(&root)?;
    let mut applied: Vec<Value> = Vec::with_capacity(args.pairs.len());
    for pair in &args.pairs {
        let Some((k, v)) = pair.split_once('=') else {
            return Err(CliError::usage(
                format!("Invalid setting assignment '{pair}' (expected `key=value`)."),
                "Example: `kt config set kindle_model=colorsoft`",
            ));
        };
        apply_setting_pair(&mut settings, k, v)?;
        applied.push(json!({ "key": k.trim(), "value": v.trim() }));
    }
    if !global.dry_run {
        settings
            .save(&root)
            .map_err(|e| CliError::from_anyhow(e, "saving settings.json"))?;
    }
    Ok(CommandOutput::new(
        json!({
            "dry_run": global.dry_run,
            "updated": applied,
            "settings_file": root.join("settings.json").display().to_string(),
        }),
        if global.dry_run {
            format!("Dry run: would update {} setting(s).", args.pairs.len())
        } else {
            format!(
                "Updated {} setting(s) in {}.",
                args.pairs.len(),
                root.join("settings.json").display()
            )
        },
    ))
}

fn run_profiles(global: &GlobalArgs) -> CliResult<CommandOutput> {
    let root = resolve_data_dir(global)?;
    let settings = load_settings(&root)?;
    let lines: Vec<String> = settings
        .device_profiles
        .iter()
        .map(|p| {
            format!(
                "  • {} [{}] — {} · layout {}",
                p.display_name,
                p.serial,
                p.kindle_model.label(),
                crate::args::config::folder_layout_key(p.folder_layout)
            )
        })
        .collect();
    Ok(CommandOutput::new(
        json!({ "count": settings.device_profiles.len(), "profiles": settings.device_profiles }),
        if lines.is_empty() {
            "No saved Kindle device profiles.".to_owned()
        } else {
            lines.join("\n")
        },
    ))
}

fn run_doctor(global: &GlobalArgs) -> CliResult<CommandOutput> {
    let root = resolve_data_dir(global)?;
    let settings = load_settings(&root)?;
    let gpu_ok = kt_media::gpu::is_gpu_compute_available();
    let neural_ok = is_neural_model_cached();
    let usb_kindles = scan_connected_kindles();
    let volumes = scan_mounted_kindle_volumes();
    let mut dev = KindleDevice::new();
    let device_info = dev.connect().ok();
    let _ = dev.disconnect();
    let zlib = ZlibSession::load(&root);
    let calibre_ok = settings
        .calibre_library_path
        .as_deref()
        .is_some_and(is_calibre_library_root);
    let skill_status = inspect_agent_skills().ok();
    let skill_installed = skill_status.as_ref().is_some_and(|s| s.all_current());

    let data = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "data_dir": root.display().to_string(),
        "gpu_available": gpu_ok,
        "neural_model_ready": neural_ok,
        "neural_model_path": neural_model_cache_path().display().to_string(),
        "kindle_connected": device_info.is_some(),
        "kindle": device_info,
        "usb_kindle_count": usb_kindles.len(),
        "mounted_kindle_volumes": volumes.len(),
        "zlib_authenticated": zlib.is_authenticated(),
        "zlib_quota": zlib.quota_summary(),
        "calibre_configured": settings.calibre_library_path.is_some(),
        "calibre_valid": calibre_ok,
        "agent_skill_installed": skill_installed,
        "agent_skill": skill_status,
    });
    let text = format!(
        "Kindle Thing CLI v{}\n  Data dir:       {}\n  Hardware GPU:   {}\n  Neural model:   {}\n  Kindle USB:     {}\n  Z-Library:      {}\n  Calibre lib:    {}\n  Agent skill:    {}",
        env!("CARGO_PKG_VERSION"),
        root.display(),
        if gpu_ok {
            "available (Metal/Vulkan/DX12)"
        } else {
            "unavailable (CPU SIMD fallback)"
        },
        if neural_ok {
            "ready (Waifu2x 2x ONNX)"
        } else {
            "not cached (run `kt models ensure`)"
        },
        if device_info.is_some() {
            "connected"
        } else {
            "not connected"
        },
        if zlib.is_authenticated() {
            zlib.quota_summary()
                .unwrap_or_else(|| "authenticated".into())
        } else {
            "guest mode (unauthenticated)".into()
        },
        if calibre_ok {
            "ready"
        } else if settings.calibre_library_path.is_some() {
            "configured path invalid"
        } else {
            "not configured"
        },
        if skill_installed {
            "installed (~/.agents & ~/.claude)"
        } else {
            "not installed (run `kt config install-skill`)"
        }
    );
    let mut next_steps = Vec::new();
    if !skill_installed {
        next_steps.push(NextStep::new(
            "Install global AI agent skill",
            "kt config install-skill",
        ));
    }
    if !neural_ok {
        next_steps.push(NextStep::new(
            "Download Waifu2x AI upscaler",
            "kt models ensure",
        ));
    }
    if device_info.is_some() {
        next_steps.push(NextStep::new(
            "Inspect books on Kindle",
            "kt device books --json",
        ));
    }
    Ok(CommandOutput::new(data, text).with_next_steps(next_steps))
}
