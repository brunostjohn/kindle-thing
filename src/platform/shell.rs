use std::{path::Path, process::Command};

use super::clean_path;

pub use kt_core::fs_util::open_url;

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
        let mut cmd = Command::new("xdg-open");
        kt_core::fs_util::restore_host_library_env(&mut cmd);
        let _ = cmd.arg(&target).spawn();
    }
}

/// Reveal a file or folder in the platform's file manager.
pub fn reveal_path(path: &Path) {
    let target = clean_path(path.to_path_buf());
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("/usr/bin/open").arg("-R").arg(&target).spawn();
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
        let mut cmd = Command::new("xdg-open");
        kt_core::fs_util::restore_host_library_env(&mut cmd);
        let _ = cmd.arg(dir).spawn();
    }
}
