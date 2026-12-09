//! Bundled `kt` CLI binary discovery and per-user PATH symlink management.

use super::user_home_dir;
use anyhow::Result;
#[cfg(unix)]
use anyhow::{Context, bail};
use serde::Serialize;
use std::{
    fs,
    path::{Path, PathBuf},
};

#[cfg(windows)]
pub const CLI_BINARY_NAME: &str = "kt.exe";
#[cfg(not(windows))]
pub const CLI_BINARY_NAME: &str = "kt";

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize)]
pub struct CliInstallStatus {
    pub bundled_path: Option<PathBuf>,
    pub path_binary: Option<PathBuf>,
    pub linked_path: Option<PathBuf>,
    pub on_path: bool,
    pub points_to_bundled: bool,
    pub needs_shell_path_export: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CliLinkOutcome {
    pub target: PathBuf,
    pub link_path: PathBuf,
    pub in_path: bool,
}

/// Locate the bundled `kt` CLI entrypoint for the currently running binary:
/// - Linux AppImage: returns `$APPIMAGE` (persistent file; `AppRun` dispatches `ARGV0 == kt` to `usr/bin/kt`).
/// - macOS `.app`: `Contents/MacOS/kt` next to `Contents/MacOS/kindle-thing`.
/// - Windows install / dev builds: sibling `kt.exe` / `kt` next to the current executable.
pub fn find_bundled_cli_from(
    exe_path: &Path,
    appimage: Option<&Path>,
    appdir: Option<&Path>,
) -> Option<PathBuf> {
    if let (Some(img), Some(dir)) = (appimage, appdir)
        && img.is_file()
        && dir.is_absolute()
        && exe_path.starts_with(dir)
        && dir.join("usr/bin/kt").is_file()
    {
        return Some(img.to_path_buf());
    }
    let exe_dir = exe_path.parent()?;
    let sibling = exe_dir.join(CLI_BINARY_NAME);
    if sibling.is_file() {
        return Some(sibling);
    }
    None
}

pub fn find_bundled_cli_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let appimage = std::env::var_os("APPIMAGE").map(PathBuf::from);
    let appdir = std::env::var_os("APPDIR").map(PathBuf::from);
    find_bundled_cli_from(&exe, appimage.as_deref(), appdir.as_deref())
}

fn dir_in_path(dir: &Path) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    let want = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    std::env::split_paths(&path_var).any(|entry| {
        let canon = fs::canonicalize(&entry).unwrap_or(entry);
        #[cfg(windows)]
        {
            canon
                .to_string_lossy()
                .eq_ignore_ascii_case(&want.to_string_lossy())
        }
        #[cfg(not(windows))]
        {
            canon == want
        }
    })
}

pub fn find_cli_on_path() -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(CLI_BINARY_NAME);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn same_canonical_path(a: &Path, b: &Path) -> bool {
    let ca = fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf());
    let cb = fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    #[cfg(windows)]
    {
        ca.to_string_lossy()
            .eq_ignore_ascii_case(&cb.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        ca == cb
    }
}

#[cfg(unix)]
fn unix_link_candidates(home: &Path, include_usr_local: bool) -> Vec<PathBuf> {
    let mut out = Vec::with_capacity(2);
    if include_usr_local {
        out.push(PathBuf::from("/usr/local/bin").join(CLI_BINARY_NAME));
    }
    out.push(home.join(".local").join("bin").join(CLI_BINARY_NAME));
    out
}

pub fn inspect_cli_status_in(home: &Path) -> CliInstallStatus {
    let bundled_path = find_bundled_cli_path();
    let path_binary = find_cli_on_path();

    #[cfg(unix)]
    let linked_path = unix_link_candidates(home, true).into_iter().find(|cand| {
        fs::symlink_metadata(cand).is_ok_and(|m| m.file_type().is_symlink())
            && bundled_path
                .as_deref()
                .is_some_and(|b| same_canonical_path(cand, b))
    });
    #[cfg(not(unix))]
    let linked_path: Option<PathBuf> = {
        let _ = home;
        None
    };

    let on_path = path_binary.is_some();
    let points_to_bundled = match (bundled_path.as_deref(), path_binary.as_deref()) {
        (Some(b), Some(p)) => same_canonical_path(b, p),
        _ => false,
    };
    let needs_shell_path_export = linked_path.is_some() && !on_path;

    CliInstallStatus {
        bundled_path,
        path_binary,
        linked_path,
        on_path,
        points_to_bundled,
        needs_shell_path_export,
    }
}

pub fn inspect_cli_status() -> CliInstallStatus {
    match user_home_dir() {
        Ok(home) => inspect_cli_status_in(&home),
        Err(_) => CliInstallStatus {
            bundled_path: find_bundled_cli_path(),
            path_binary: find_cli_on_path(),
            on_path: find_cli_on_path().is_some(),
            ..Default::default()
        },
    }
}

/// Create or update a `kt` CLI symlink pointing to the bundled `kt` binary (macOS/Linux)
/// without requiring root privileges. Prefers `/usr/local/bin/kt` when `include_usr_local`
/// is true and `/usr/local/bin` is writable & in `PATH`, otherwise uses `<home>/.local/bin/kt`.
#[cfg(unix)]
pub fn install_cli_link_in(
    home: &Path,
    target: &Path,
    include_usr_local: bool,
) -> Result<CliLinkOutcome> {
    use std::os::unix::fs::symlink;

    if !target.is_file() {
        bail!("Bundled `kt` CLI binary not found at {}", target.display());
    }

    let try_link = |dest: &Path| -> Result<bool> {
        if let Some(parent) = dest.parent()
            && !parent.exists()
        {
            fs::create_dir_all(parent)?;
        }
        if let Ok(meta) = fs::symlink_metadata(dest) {
            if !meta.file_type().is_symlink() {
                return Ok(false);
            }
            fs::remove_file(dest)?;
        }
        symlink(target, dest)?;
        Ok(true)
    };

    if include_usr_local {
        let usr_local = PathBuf::from("/usr/local/bin").join(CLI_BINARY_NAME);
        if Path::new("/usr/local/bin").is_dir()
            && dir_in_path(Path::new("/usr/local/bin"))
            && matches!(try_link(&usr_local), Ok(true))
        {
            return Ok(CliLinkOutcome {
                target: target.to_path_buf(),
                link_path: usr_local,
                in_path: true,
            });
        }
    }

    let local_bin_dir = home.join(".local").join("bin");
    let local_dest = local_bin_dir.join(CLI_BINARY_NAME);
    match try_link(&local_dest) {
        Ok(true) => Ok(CliLinkOutcome {
            target: target.to_path_buf(),
            link_path: local_dest,
            in_path: dir_in_path(&local_bin_dir),
        }),
        Ok(false) => bail!(
            "{} already exists as a regular file (not a symlink). Remove or rename it first.",
            local_dest.display()
        ),
        Err(e) => {
            Err(e).with_context(|| format!("Failed to link `kt` CLI at {}", local_dest.display()))
        }
    }
}

#[cfg(unix)]
pub fn install_cli_link() -> Result<CliLinkOutcome> {
    let target = find_bundled_cli_path().ok_or_else(|| {
        anyhow::anyhow!(
            "No bundled `kt` CLI binary was found next to this executable. Build with `cargo build -p kt-cli` or install the packaged app."
        )
    })?;
    install_cli_link_in(&user_home_dir()?, &target, true)
}

#[cfg(unix)]
pub fn uninstall_cli_link_in(home: &Path, include_usr_local: bool) -> Result<Option<PathBuf>> {
    for cand in unix_link_candidates(home, include_usr_local) {
        let Ok(meta) = fs::symlink_metadata(&cand) else {
            continue;
        };
        if !meta.file_type().is_symlink() {
            continue;
        }
        let target_str = fs::read_link(&cand)
            .map(|p| p.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if target_str.contains("kindle")
            || target_str.ends_with("/kt")
            || target_str.ends_with(".appimage")
        {
            fs::remove_file(&cand)
                .with_context(|| format!("Failed to remove symlink {}", cand.display()))?;
            return Ok(Some(cand));
        }
    }
    Ok(None)
}

#[cfg(unix)]
pub fn uninstall_cli_link() -> Result<Option<PathBuf>> {
    uninstall_cli_link_in(&user_home_dir()?, true)
}

#[cfg(windows)]
pub fn install_cli_link() -> Result<CliLinkOutcome> {
    let target = find_bundled_cli_path().ok_or_else(|| {
        anyhow::anyhow!("Bundled `kt.exe` was not found next to kindle-thing.exe.")
    })?;
    let in_path = target.parent().is_some_and(dir_in_path);
    Ok(CliLinkOutcome {
        target: target.clone(),
        link_path: target,
        in_path,
    })
}

#[cfg(windows)]
pub fn uninstall_cli_link() -> Result<Option<PathBuf>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "kt-cli-link-{label}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn finds_bundled_cli_across_bundle_layouts() {
        let dir = temp_dir("bundle");

        // macOS .app / Windows install dir sibling layout
        let macos_bin_dir = dir.join("Kindle Thing.app/Contents/MacOS");
        fs::create_dir_all(&macos_bin_dir).unwrap();
        let gui = macos_bin_dir.join("kindle-thing");
        let cli = macos_bin_dir.join(CLI_BINARY_NAME);
        fs::write(&gui, b"gui").unwrap();
        fs::write(&cli, b"cli").unwrap();
        assert_eq!(find_bundled_cli_from(&gui, None, None), Some(cli));

        // Linux AppImage layout returns the persistent $APPIMAGE path when usr/bin/kt exists
        let appdir = dir.join("mount_appdir");
        fs::create_dir_all(appdir.join("usr/bin")).unwrap();
        let app_gui = appdir.join("usr/bin/kindle-thing");
        let app_cli = appdir.join("usr/bin/kt");
        let appimage = dir.join("Kindle-Thing-linux-amd64.AppImage");
        fs::write(&app_gui, b"gui").unwrap();
        fs::write(&app_cli, b"cli").unwrap();
        fs::write(&appimage, b"appimage").unwrap();
        assert_eq!(
            find_bundled_cli_from(&app_gui, Some(&appimage), Some(&appdir)),
            Some(appimage)
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn unix_cli_symlink_installs_and_uninstalls_into_local_bin() {
        let home = temp_dir("symlink");
        let fake_cli = home.join("Kindle Thing.app/Contents/MacOS/kt");
        fs::create_dir_all(fake_cli.parent().unwrap()).unwrap();
        fs::write(&fake_cli, b"#!/bin/sh\n").unwrap();

        let outcome = install_cli_link_in(&home, &fake_cli, false).unwrap();
        let expected_link = home.join(".local/bin/kt");
        assert_eq!(outcome.link_path, expected_link);
        assert_eq!(fs::read_link(&expected_link).unwrap(), fake_cli);

        let removed = uninstall_cli_link_in(&home, false).unwrap();
        assert_eq!(removed, Some(expected_link.clone()));
        assert!(!expected_link.exists());

        let _ = fs::remove_dir_all(&home);
    }
}
