//! Converted book + `.sdr/` + lockscreen thumbnail bundle export.

use anyhow::{Context, Result, bail};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// Export a converted `.kfx` (or `.mobi`/`.azw3`) book along with its matching `.sdr/`
/// (X-Ray & Word Wise sidecars) and lockscreen `thumbnail_*.jpg` into a user-chosen folder.
pub fn export_book_bundle(output_kfx: &Path, dest_dir: &Path, title: &str) -> Result<PathBuf> {
    if !output_kfx.is_file() {
        bail!("Convert this book first before exporting.");
    }
    fs::create_dir_all(dest_dir)
        .with_context(|| format!("Couldn't create export folder {}", dest_dir.display()))?;
    let slug = sanitize_export_stem(title);
    let ext = output_kfx
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("kfx");
    let dest_book = dest_dir.join(format!("{slug}.{ext}"));
    fs::copy(output_kfx, &dest_book)
        .with_context(|| format!("Couldn't export {}", dest_book.display()))?;

    if let Some(sidecars_dir) = output_kfx.parent().map(|p| p.join("sidecars"))
        && sidecars_dir.is_dir()
    {
        let sdr_dir = dest_dir.join(format!("{slug}.sdr"));
        let mut created_sdr = false;
        if let Ok(entries) = fs::read_dir(&sidecars_dir) {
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
