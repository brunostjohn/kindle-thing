//! Converted book + `.sdr/` + lockscreen thumbnail bundle export.

use super::convert::ConversionResult;
use anyhow::{Context, Result, bail};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn export_single_volume(
    output_kfx: &Path,
    sidecars_dir: Option<&Path>,
    dest_dir: &Path,
    title: &str,
) -> Result<PathBuf> {
    let slug = sanitize_export_stem(title);
    let ext = output_kfx
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("kfx");
    let dest_book = dest_dir.join(format!("{slug}.{ext}"));
    fs::copy(output_kfx, &dest_book)
        .with_context(|| format!("Couldn't export {}", dest_book.display()))?;

    if let Some(sidecars_dir) = sidecars_dir
        && sidecars_dir.is_dir()
    {
        let sdr_dir = dest_dir.join(format!("{slug}.sdr"));
        let mut created_sdr = false;
        if let Ok(entries) = fs::read_dir(sidecars_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if fname.starts_with("XRAY.") || fname.starts_with("LanguageLayer.") {
                    if !created_sdr {
                        let _ = fs::create_dir_all(&sdr_dir);
                        created_sdr = true;
                    }
                    let _ = fs::copy(&path, sdr_dir.join(fname));
                } else if fname.starts_with("thumbnail_") && fname.ends_with(".jpg") {
                    let _ = fs::copy(&path, dest_dir.join(fname));
                }
            }
        }
    }
    Ok(dest_book)
}

/// Export a converted `.kfx` (or `.mobi`/`.azw3`) book — including all companion volumes when a
/// large comic was auto-split — along with its matching `.sdr/` and lockscreen `thumbnail_*.jpg`.
pub fn export_book_bundle(output_kfx: &Path, dest_dir: &Path, title: &str) -> Result<PathBuf> {
    if !output_kfx.is_file() {
        bail!("Convert this book first before exporting.");
    }
    fs::create_dir_all(dest_dir)
        .with_context(|| format!("Couldn't create export folder {}", dest_dir.display()))?;

    let manifest = output_kfx
        .parent()
        .map(|p| p.join("manifest.json"))
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|raw| serde_json::from_str::<ConversionResult>(&raw).ok());

    let primary_title = manifest
        .as_ref()
        .filter(|m| !m.extra_volumes.is_empty() && !m.title.trim().is_empty())
        .map_or(title, |m| m.title.as_str());
    let primary_sidecars = output_kfx.parent().map(|p| p.join("sidecars"));
    let dest_book = export_single_volume(
        output_kfx,
        primary_sidecars.as_deref(),
        dest_dir,
        primary_title,
    )?;

    if let Some(m) = manifest {
        for extra in &m.extra_volumes {
            let extra_path = Path::new(&extra.output);
            if extra_path.is_file() {
                let extra_sc = extra.sidecars_dir.as_deref().map(Path::new);
                let _ = export_single_volume(extra_path, extra_sc, dest_dir, &extra.title)?;
            }
        }
    }
    Ok(dest_book)
}

fn sanitize_export_stem(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim()
        .trim_matches('.')
        .to_owned();
    if cleaned.is_empty() {
        "Kindle Book".into()
    } else {
        cleaned.chars().take(120).collect()
    }
}
