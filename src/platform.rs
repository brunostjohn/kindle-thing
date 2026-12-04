use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

/// Strip Windows verbatim path prefixes (`\\?\C:\...`, `\\?\UNC\server\share`) so paths
/// display cleanly in the UI and work reliably with `explorer.exe`.
#[allow(dead_code)]
fn strip_windows_verbatim_str(s: &str) -> String {
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        // Only strip when it's a normal drive-letter path within legacy MAX_PATH bounds.
        if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/')
            && rest.len() < 248
        {
            return rest.to_owned();
        }
    }
    s.to_owned()
}

pub fn clean_path(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = path.to_str() {
            return PathBuf::from(strip_windows_verbatim_str(s));
        }
    }
    path
}

/// Normalize a relative path to forward slashes so natural ordering and cache fingerprints
/// are identical across macOS, Windows, and Linux.
pub fn normalize_rel_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if raw.contains('\\') {
        raw.replace('\\', "/")
    } else {
        raw.into_owned()
    }
}

/// Replace `dst` with `tmp` safely across POSIX and Windows.
pub fn replace_file(tmp: &Path, dst: &Path) -> io::Result<()> {
    match fs::rename(tmp, dst) {
        Ok(()) => Ok(()),
        #[cfg(windows)]
        Err(err) => {
            // On Windows, replacing an existing file can fail if the target was briefly locked
            // or marked read-only; try removing the destination once and renaming again.
            if dst.exists() {
                if let Ok(meta) = fs::metadata(dst) {
                    let mut perms = meta.permissions();
                    if perms.readonly() {
                        perms.set_readonly(false);
                        let _ = fs::set_permissions(dst, perms);
                    }
                }
                if fs::remove_file(dst).is_ok() {
                    return fs::rename(tmp, dst);
                }
            }
            Err(err)
        }
        #[cfg(not(windows))]
        Err(err) => Err(err),
    }
}

pub const fn quit_keybinding() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "cmd-q"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "ctrl-q"
    }
}

pub const fn open_keybinding() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "cmd-o"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "ctrl-o"
    }
}

pub const fn usb_busy_hint() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "Close Calibre or another app using it, then reconnect."
    }
    #[cfg(target_os = "windows")]
    {
        "Close File Explorer windows or Calibre accessing the Kindle, then reconnect."
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        "Close your file manager (unmount gvfs-mtp / Calibre) and ensure Kindle udev USB rules are installed, then reconnect."
    }
}

/// Open a directory in the platform's file manager.
pub fn open_folder(path: &Path) {
    let target = clean_path(path.to_path_buf());
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("/usr/bin/open").arg(&target).spawn();
    }
    #[cfg(target_os = "windows")]
    {
        let _ = Command::new("explorer.exe").arg(&target).spawn();
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = Command::new("xdg-open").arg(&target).spawn();
    }
}

/// Reveal a file or folder in the platform's file manager.
pub fn reveal_path(path: &Path) {
    let target = clean_path(path.to_path_buf());
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("/usr/bin/open")
            .arg("-R")
            .arg(&target)
            .spawn();
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        if target.is_dir() {
            let _ = Command::new("explorer.exe").arg(&target).spawn();
        } else {
            let escaped = target.display().to_string().replace('"', "");
            let _ = Command::new("explorer.exe")
                .raw_arg(format!("/select,\"{escaped}\""))
                .spawn();
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let dir = if target.is_dir() {
            target.as_path()
        } else {
            target.parent().unwrap_or(target.as_path())
        };
        let _ = Command::new("xdg-open").arg(dir).spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_windows_verbatim_prefixes_safely() {
        assert_eq!(
            strip_windows_verbatim_str(r"\\?\C:\Users\Reader\Books\comic"),
            r"C:\Users\Reader\Books\comic"
        );
        assert_eq!(
            strip_windows_verbatim_str(r"\\?\UNC\nas\library\book.epub"),
            r"\\nas\library\book.epub"
        );
        // Very long paths keep the verbatim prefix so Windows APIs stay happy
        let long_path = format!(r"\\?\C:\{}\book.epub", "a".repeat(260));
        assert_eq!(strip_windows_verbatim_str(&long_path), long_path);
        // Non-verbatim paths pass through unchanged
        assert_eq!(
            strip_windows_verbatim_str("/home/reader/books"),
            "/home/reader/books"
        );
    }

    #[test]
    fn normalizes_relative_paths_to_forward_slashes() {
        assert_eq!(
            normalize_rel_path(Path::new(r"ch01\page-1.jpg")),
            "ch01/page-1.jpg"
        );
        assert_eq!(
            normalize_rel_path(Path::new("ch01/page-1.jpg")),
            "ch01/page-1.jpg"
        );
    }

    #[test]
    fn replace_file_overwrites_existing_destination() {
        let dir = std::env::temp_dir().join(format!("kt-replace-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let tmp = dir.join("data.tmp");
        let dst = dir.join("data.json");
        fs::write(&dst, b"old").unwrap();
        fs::write(&tmp, b"new").unwrap();
        replace_file(&tmp, &dst).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"new");
        assert!(!tmp.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
