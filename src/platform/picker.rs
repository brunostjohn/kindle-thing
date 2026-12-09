use std::{fs, path::Path};

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub const SUPPORTED_BOOK_SUFFIXES: &[&str] = &[
    ".epub",
    ".fb2",
    ".fb2.zip",
    ".docx",
    ".odt",
    ".md",
    ".markdown",
    ".html",
    ".htm",
    ".xhtml",
    ".rtf",
    ".txt",
    ".tex",
    ".org",
    ".adoc",
    ".asciidoc",
    ".pdf",
    ".mobi",
    ".azw3",
    ".azw",
    ".prc",
    ".kfx",
    ".cbz",
    ".cbr",
    ".cb7",
    ".cbt",
];

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub const SUPPORTED_COVER_SUFFIXES: &[&str] = &[".jpg", ".jpeg", ".png", ".webp", ".gif"];

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub const SUPPORTED_FONT_SUFFIXES: &[&str] = &[".ttf", ".otf"];

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderFilterKind {
    ComicFolder,
    CalibreLibrary,
}

/// Validate a user-selected directory for a specialized folder picker (`Comic folder` or `Calibre`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn validate_folder_selection(path: &Path, kind: FolderFilterKind) -> Result<(), &'static str> {
    if !path.is_dir() {
        return Err("Please choose a folder.");
    }
    #[cfg(feature = "fake-ui")]
    {
        let _ = kind;
        Ok(())
    }
    #[cfg(not(feature = "fake-ui"))]
    match kind {
        FolderFilterKind::ComicFolder => {
            if crate::engine::images::image_paths(path).is_ok() {
                Ok(())
            } else {
                Err(
                    "That folder doesn't contain any supported comic images (JPG, PNG, WebP, or GIF).",
                )
            }
        }
        FolderFilterKind::CalibreLibrary => {
            if crate::engine::calibre::is_calibre_library_root(path)
                || crate::engine::calibre::is_calibre_book_folder(path)
            {
                Ok(())
            } else {
                Err(
                    "Select a Calibre library folder (containing metadata.db or Calibre book folders).",
                )
            }
        }
    }
}

/// Returns `true` when `path`'s filename matches any allowed lowercase suffix (including compound
/// suffixes such as `.fb2.zip`, without allowing arbitrary `.zip` files).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn path_matches_allowed_suffixes(path: &Path, allowed_suffixes: &[&str]) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    allowed_suffixes
        .iter()
        .any(|suffix| lower.ends_with(suffix))
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn folder_contains_supported_books(path: &Path, allowed_suffixes: &[&str]) -> bool {
    let Ok(entries) = fs::read_dir(path) else {
        return false;
    };
    entries.flatten().take(512).any(|entry| {
        let p = entry.path();
        p.is_file() && path_matches_allowed_suffixes(&p, allowed_suffixes)
    })
}
