//! Windows MSI install-root discovery and post-upgrade staging cleanup helpers.
//!
//! Works hand-in-hand with `gpui-updater-core`'s native `.msi` install strategy:
//! - Resolves the installed `kindle-thing.exe` path from `HKCU\Software\Kindle Thing\InstallDir`
//!   (written by `KindleThing.wxs`), falling back to `%LOCALAPPDATA%\Programs\Kindle Thing\kindle-thing.exe`
//!   so even a portable copy migrates cleanly into the installed app on update.
//! - Cleans up staged `.msi` / `.apply.cmd` / `.log` artifacts in `updates/` once the running
//!   version is at or above the recorded `.applied-version` marker.

#[cfg(any(not(feature = "fake-ui"), test))]
use gpui_updater_core::Version;
#[cfg(any(not(feature = "fake-ui"), target_os = "windows", test))]
use std::path::Path;
use std::path::PathBuf;

#[cfg(target_os = "windows")]
const REG_KEY: &str = r"HKCU\Software\Kindle Thing";
#[cfg(any(target_os = "windows", test))]
const APP_EXE_NAME: &str = "kindle-thing.exe";
#[cfg(any(not(feature = "fake-ui"), test))]
pub const APPLIED_VERSION_FILE: &str = ".applied-version";

#[cfg(any(target_os = "windows", test))]
pub fn default_install_exe_from(local_app_data: &Path) -> PathBuf {
    local_app_data
        .join("Programs")
        .join("Kindle Thing")
        .join(APP_EXE_NAME)
}

#[cfg(any(target_os = "windows", test))]
pub fn parse_reg_install_dir(stdout: &str) -> Option<PathBuf> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("InstallDir") else {
            continue;
        };
        if !rest.starts_with(char::is_whitespace) {
            continue;
        }
        let rest = rest.trim_start();
        let mut parts = rest.splitn(2, char::is_whitespace);
        let _reg_type = parts.next()?;
        let val = parts.next()?.trim();
        if !val.is_empty() {
            return Some(PathBuf::from(val));
        }
    }
    None
}

/// Resolve the target `kindle-thing.exe` that `gpui-updater-core`'s staged MSI apply script
/// should relaunch after `msiexec` finishes installing/upgrading.
#[cfg(all(target_os = "windows", not(feature = "fake-ui")))]
pub fn windows_msi_relaunch_exe() -> Option<PathBuf> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    if let Ok(out) = std::process::Command::new("reg.exe")
        .args(["query", REG_KEY, "/v", "InstallDir"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        && out.status.success()
        && let Some(dir) = parse_reg_install_dir(&String::from_utf8_lossy(&out.stdout))
    {
        return Some(dir.join(APP_EXE_NAME));
    }

    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA")
        && !local_app_data.is_empty()
    {
        return Some(default_install_exe_from(Path::new(&local_app_data)));
    }

    None
}

#[cfg(not(all(target_os = "windows", not(feature = "fake-ui"))))]
#[allow(dead_code)]
pub fn windows_msi_relaunch_exe() -> Option<PathBuf> {
    None
}

/// Record the version of a staged MSI so startup cleanup knows when it has been applied.
#[cfg(all(target_os = "windows", not(feature = "fake-ui")))]
pub fn mark_applied_version(updates_dir: &Path, version: &str) {
    let _ = std::fs::write(updates_dir.join(APPLIED_VERSION_FILE), version);
}

/// Remove staged `.msi`, `.apply.cmd`, and `.log` artifacts from `updates_dir` once the running
/// app version has reached or exceeded the version recorded in `.applied-version`.
#[cfg(any(not(feature = "fake-ui"), test))]
pub fn cleanup_applied_msi_staging(updates_dir: &Path, current_version: &Version) {
    let marker = updates_dir.join(APPLIED_VERSION_FILE);
    let Ok(raw) = std::fs::read_to_string(&marker) else {
        return;
    };
    let Ok(applied) = Version::parse(raw.trim()) else {
        let _ = std::fs::remove_file(&marker);
        return;
    };
    if current_version < &applied {
        // Keep the log and cached MSI when the upgrade didn't finish so the user can inspect or retry.
        return;
    }
    if let Ok(entries) = std::fs::read_dir(updates_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            if lower.ends_with(".msi") || lower.ends_with(".apply.cmd") || lower.ends_with(".log") {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    let _ = std::fs::remove_file(&marker);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_install_dir_from_reg_query() {
        let out = "\r\nHKEY_CURRENT_USER\\Software\\Kindle Thing\r\n\
            \x20\x20\x20\x20InstallDir    REG_SZ    C:\\Users\\Ada Lovelace\\AppData\\Local\\Programs\\Kindle Thing\\\r\n";
        assert_eq!(
            parse_reg_install_dir(out),
            Some(PathBuf::from(
                r"C:\Users\Ada Lovelace\AppData\Local\Programs\Kindle Thing\"
            ))
        );
    }

    #[test]
    fn builds_default_per_user_install_exe_path() {
        let base = Path::new("/tmp/LocalAppData");
        assert_eq!(
            default_install_exe_from(base),
            PathBuf::from("/tmp/LocalAppData/Programs/Kindle Thing/kindle-thing.exe")
        );
    }

    #[test]
    fn cleans_staged_msi_only_after_running_version_reaches_applied() {
        let dir = std::env::temp_dir().join(format!("kt-msi-cleanup-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let msi = dir.join("Kindle-Thing-windows-amd64.msi");
        let cmd = dir.join("Kindle-Thing-windows-amd64.apply.cmd");
        let log = dir.join("Kindle-Thing-windows-amd64.log");
        let keep = dir.join("other.txt");
        std::fs::write(&msi, b"msi").unwrap();
        std::fs::write(&cmd, b"cmd").unwrap();
        std::fs::write(&log, b"log").unwrap();
        std::fs::write(&keep, b"keep").unwrap();
        std::fs::write(dir.join(APPLIED_VERSION_FILE), "0.5.0").unwrap();

        // Still on 0.4.0 (upgrade failed or cancelled): keep diagnostics & cached MSI.
        cleanup_applied_msi_staging(&dir, &Version::new(0, 4, 0));
        assert!(msi.exists());
        assert!(cmd.exists());
        assert!(log.exists());

        // Now running 0.5.0: clean up staged MSI artifacts, keep unrelated files.
        cleanup_applied_msi_staging(&dir, &Version::new(0, 5, 0));
        assert!(!msi.exists());
        assert!(!cmd.exists());
        assert!(!log.exists());
        assert!(!dir.join(APPLIED_VERSION_FILE).exists());
        assert!(keep.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
