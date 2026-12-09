use gpui_updater_core::CancelToken;
#[cfg(any(not(feature = "fake-ui"), test))]
use gpui_updater_core::{
    BundleVersion, CodeSigning, EngineConfig, Error, ErrorKind, GitHubSource, InstallOptions,
    MsiUi, UpdateEngine, Verification, Version, VersionBinding,
};
#[cfg(not(feature = "fake-ui"))]
use gpui_updater_core::{Ownership, OwnershipHints, current_install_root, install};
use std::path::{Path, PathBuf};
use std::time::Duration;
#[cfg(not(feature = "fake-ui"))]
use std::time::Instant;

#[cfg(any(not(feature = "fake-ui"), test))]
const DEFAULT_REPO_OWNER: &str = "brunostjohn";
#[cfg(any(not(feature = "fake-ui"), test))]
const DEFAULT_REPO_NAME: &str = "kindle-thing";
#[cfg(any(not(feature = "fake-ui"), test))]
const CHECKSUMS_ASSET: &str = "SHA256SUMS.txt";
#[cfg(any(not(feature = "fake-ui"), test))]
const MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;
#[cfg(not(feature = "fake-ui"))]
const PROGRESS_INTERVAL: Duration = Duration::from_millis(60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateState {
    Idle,
    Checking,
    UpToDate,
    Downloading {
        version: String,
        done: u64,
        total: Option<u64>,
    },
    Installing {
        version: String,
    },
    ReadyToRestart {
        version: String,
    },
    ManagedExternally {
        label: String,
        command: Option<String>,
    },
    Error(String),
}

impl UpdateState {
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Checking | Self::Downloading { .. } | Self::Installing { .. }
        )
    }
}

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
pub enum UpdateEvent {
    ManagedExternally {
        label: String,
        command: Option<String>,
    },
    UpToDate,
    Downloading {
        version: String,
        done: u64,
        total: Option<u64>,
    },
    Installing {
        version: String,
    },
    ReadyToRestart {
        version: String,
        restart_path: Option<PathBuf>,
    },
    Failed(String),
}

pub fn cleanup_leftovers(data_root: &Path) {
    #[cfg(not(feature = "fake-ui"))]
    {
        if let Ok(root) = current_install_root() {
            install::remove_leftovers(&root);
        }
        if let Ok(current) = Version::parse(env!("CARGO_PKG_VERSION")) {
            crate::updater_windows::cleanup_applied_msi_staging(
                &data_root.join("updates"),
                &current,
            );
        }
    }
    #[cfg(feature = "fake-ui")]
    let _ = data_root;
}

pub fn new_cancel_token() -> CancelToken {
    CancelToken::new()
}

pub fn spawn_update(
    download_dir: PathBuf,
    cancel: CancelToken,
) -> async_channel::Receiver<UpdateEvent> {
    let (tx, rx) = async_channel::unbounded();
    std::thread::spawn(move || {
        run_update(download_dir, cancel, &tx);
    });
    rx
}

#[cfg(not(feature = "fake-ui"))]
fn run_update(download_dir: PathBuf, cancel: CancelToken, tx: &async_channel::Sender<UpdateEvent>) {
    if let Some((label, command)) = detect_external_ownership() {
        let _ = tx.send_blocking(UpdateEvent::ManagedExternally { label, command });
        return;
    }

    let engine = match build_engine(download_dir.clone()) {
        Ok(engine) => engine,
        Err(message) => {
            let _ = tx.send_blocking(UpdateEvent::Failed(message));
            return;
        }
    };

    let release = match engine.check() {
        Ok(Some(release)) => release,
        Ok(None) => {
            let _ = tx.send_blocking(UpdateEvent::UpToDate);
            return;
        }
        Err(error) => {
            let _ = tx.send_blocking(UpdateEvent::Failed(format_error(&error, true)));
            return;
        }
    };

    if let Err(message) = check_platform_install_target() {
        let _ = tx.send_blocking(UpdateEvent::Failed(message));
        return;
    }

    let version = release.version.to_string();
    let _ = tx.send_blocking(UpdateEvent::Downloading {
        version: version.clone(),
        done: 0,
        total: (release.asset.size > 0).then_some(release.asset.size),
    });

    let mut last_emit = Instant::now() - PROGRESS_INTERVAL;
    let artifact = match engine.download_cancellable(&release, &cancel, |done, total| {
        let finished = total.is_some_and(|t| done >= t);
        if finished || last_emit.elapsed() >= PROGRESS_INTERVAL {
            last_emit = Instant::now();
            let _ = tx.send_blocking(UpdateEvent::Downloading {
                version: version.clone(),
                done,
                total,
            });
        }
    }) {
        Ok(artifact) => artifact,
        Err(error) if error.kind() == ErrorKind::Cancelled => return,
        Err(error) => {
            let _ = tx.send_blocking(UpdateEvent::Failed(format_error(&error, false)));
            return;
        }
    };

    let _ = tx.send_blocking(UpdateEvent::Installing {
        version: version.clone(),
    });
    match engine.install(&artifact) {
        Ok(installed) => {
            #[cfg(target_os = "windows")]
            crate::updater_windows::mark_applied_version(&download_dir, &version);
            let _ = tx.send_blocking(UpdateEvent::ReadyToRestart {
                version,
                restart_path: installed.restart_path,
            });
        }
        Err(error) => {
            let _ = tx.send_blocking(UpdateEvent::Failed(format_error(&error, false)));
        }
    }
}

#[cfg(feature = "fake-ui")]
fn run_update(
    _download_dir: PathBuf,
    cancel: CancelToken,
    tx: &async_channel::Sender<UpdateEvent>,
) {
    let version = "9.9.9".to_string();
    let total_bytes = 16 * 1024 * 1024u64;
    std::thread::sleep(Duration::from_millis(240));
    if cancel.is_cancelled() {
        return;
    }
    let steps = 20u64;
    for step in 1..=steps {
        if cancel.is_cancelled() {
            return;
        }
        std::thread::sleep(Duration::from_millis(45));
        let _ = tx.send_blocking(UpdateEvent::Downloading {
            version: version.clone(),
            done: (total_bytes * step) / steps,
            total: Some(total_bytes),
        });
    }
    if cancel.is_cancelled() {
        return;
    }
    let _ = tx.send_blocking(UpdateEvent::Installing {
        version: version.clone(),
    });
    std::thread::sleep(Duration::from_millis(320));
    if cancel.is_cancelled() {
        return;
    }
    let _ = tx.send_blocking(UpdateEvent::ReadyToRestart {
        version,
        restart_path: None,
    });
}

#[cfg(not(feature = "fake-ui"))]
fn detect_external_ownership() -> Option<(String, Option<String>)> {
    let hints = OwnershipHints::new().explanation(option_env!("KINDLE_THING_UPDATE_EXPLANATION"));
    let owner = current_install_root().map_or(Ownership::SelfUpdate, |root| {
        install::ownership(&root, &hints)
    });
    if owner.is_self_update() {
        None
    } else {
        Some((owner.to_string(), owner.update_command()))
    }
}

#[cfg(not(feature = "fake-ui"))]
fn check_platform_install_target() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let root =
            current_install_root().map_err(|error| format!("Couldn't locate the app: {error}"))?;
        if root.extension().and_then(|ext| ext.to_str()) != Some("app") {
            return Err(
                "Self-update requires running Kindle Thing.app. Download the latest .dmg from Releases."
                    .into(),
            );
        }
    }
    Ok(())
}

#[cfg(any(not(feature = "fake-ui"), test))]
fn update_repo() -> (&'static str, &'static str) {
    if let Some(slug) = option_env!("KINDLE_THING_UPDATE_REPO")
        && let Some((owner, repo)) = slug.trim().split_once('/')
    {
        let owner = owner.trim();
        let repo = repo.trim();
        if !owner.is_empty() && !repo.is_empty() {
            return (owner, repo);
        }
    }
    (DEFAULT_REPO_OWNER, DEFAULT_REPO_NAME)
}

#[cfg(any(not(feature = "fake-ui"), test))]
fn minisign_public_keys() -> Vec<&'static str> {
    option_env!("KINDLE_THING_MINISIGN_PUBKEY")
        .map(|raw| {
            raw.split(|c: char| c.is_whitespace() || c == ',')
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(any(not(feature = "fake-ui"), test))]
pub fn platform_asset_patterns_for(os: &str, arch: &str) -> Option<Vec<String>> {
    let patterns: &[&str] = match (os, arch) {
        ("macos", "aarch64") => &["macos", "aarch64", ".dmg"],
        ("macos", "x86_64") => &["macos", "amd64", ".dmg"],
        ("windows", "x86_64") => &["windows", "amd64", ".msi"],
        ("windows", "aarch64") => &["windows", "aarch64", ".msi"],
        ("linux", "x86_64") => &["linux", "amd64", ".AppImage"],
        ("linux", "aarch64") => &["linux", "aarch64", ".AppImage"],
        _ => return None,
    };
    Some(patterns.iter().map(|s| (*s).to_string()).collect())
}

#[cfg(any(not(feature = "fake-ui"), test))]
fn build_engine(download_dir: PathBuf) -> Result<UpdateEngine<GitHubSource>, String> {
    let patterns = platform_asset_patterns_for(std::env::consts::OS, std::env::consts::ARCH)
        .ok_or_else(|| {
            format!(
                "Automatic updates aren't available for {}/{}.",
                std::env::consts::OS,
                std::env::consts::ARCH
            )
        })?;
    let (owner, repo) = update_repo();
    let keys = minisign_public_keys();
    let mut source = GitHubSource::new(owner, repo)
        .asset_patterns(patterns)
        .with_checksums(CHECKSUMS_ASSET);
    if !keys.is_empty() {
        source = source.with_minisig();
    }
    let current = Version::parse(env!("CARGO_PKG_VERSION"))
        .map_err(|error| format!("Invalid app version: {error}"))?;
    let mut config = EngineConfig::new(current)
        .download_dir(download_dir)
        .max_download_size(MAX_DOWNLOAD_BYTES)
        .bundle_version(BundleVersion::MustMatch)
        .code_signing(CodeSigning::MatchInstalled)
        .install_options(InstallOptions::new().msi_ui(MsiUi::Passive));
    #[cfg(target_os = "windows")]
    if let Some(relaunch_exe) = crate::updater_windows::windows_msi_relaunch_exe() {
        config = config.install_root(relaunch_exe);
    }
    if keys.is_empty() {
        config = config.verification(Verification::Checksum);
    } else {
        for key in keys {
            config = config.minisign_public_key(key);
        }
        config = config
            .verification(Verification::Strict)
            .version_binding(VersionBinding::Required);
    }
    Ok(UpdateEngine::new(source, config))
}

#[cfg(any(not(feature = "fake-ui"), test))]
fn format_error(error: &Error, checking: bool) -> String {
    if checking {
        match error {
            Error::Http(message) if message.contains("404") => {
                return "No published releases found yet.".into();
            }
            Error::Parse(message) if message.contains("no releases") => {
                return "No published releases found yet.".into();
            }
            _ => {}
        }
    }
    match error.kind() {
        ErrorKind::Network => "Couldn't reach GitHub. Check your connection and try again.".into(),
        ErrorKind::Metadata => "No update package was found for this platform.".into(),
        ErrorKind::Verification => {
            format!("Update failed verification and wasn't installed ({error}).")
        }
        ErrorKind::Location => {
            "Move Kindle Thing to a writable folder (such as Applications) before updating.".into()
        }
        ErrorKind::Permission => {
            "No permission to update Kindle Thing in its current folder.".into()
        }
        ErrorKind::Install => format!("Couldn't install the update: {error}"),
        ErrorKind::Unsupported => "Automatic updates aren't supported on this platform.".into(),
        ErrorKind::Cancelled => "Update cancelled.".into(),
        _ => error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches_all(name: &str, patterns: &[String]) -> bool {
        let lower = name.to_ascii_lowercase();
        patterns
            .iter()
            .all(|pat| lower.contains(&pat.to_ascii_lowercase()))
    }

    #[test]
    fn platform_patterns_uniquely_match_release_assets() {
        // Primary assets precede .minisig sidecars, matching release.yml upload order.
        let all_assets = [
            "Kindle-Thing-macos-aarch64.dmg",
            "Kindle-Thing-macos-amd64.dmg",
            "Kindle-Thing-windows-amd64.msi",
            "Kindle-Thing-windows-aarch64.msi",
            "Kindle-Thing-windows-amd64.exe",
            "Kindle-Thing-windows-aarch64.exe",
            "Kindle-Thing-linux-amd64.AppImage",
            "Kindle-Thing-linux-aarch64.AppImage",
            "Kindle-Thing-macos-aarch64.dmg.minisig",
            "Kindle-Thing-macos-amd64.dmg.minisig",
            "Kindle-Thing-windows-amd64.msi.minisig",
            "Kindle-Thing-windows-aarch64.msi.minisig",
            "Kindle-Thing-windows-amd64.exe.minisig",
            "Kindle-Thing-windows-aarch64.exe.minisig",
            "Kindle-Thing-linux-amd64.AppImage.minisig",
            "Kindle-Thing-linux-aarch64.AppImage.minisig",
            "99-kindle-thing.rules",
            "SHA256SUMS.txt",
        ];
        let targets = [
            ("macos", "aarch64", "Kindle-Thing-macos-aarch64.dmg"),
            ("macos", "x86_64", "Kindle-Thing-macos-amd64.dmg"),
            ("windows", "x86_64", "Kindle-Thing-windows-amd64.msi"),
            ("windows", "aarch64", "Kindle-Thing-windows-aarch64.msi"),
            ("linux", "x86_64", "Kindle-Thing-linux-amd64.AppImage"),
            ("linux", "aarch64", "Kindle-Thing-linux-aarch64.AppImage"),
        ];
        for (os, arch, expected) in targets {
            let patterns = platform_asset_patterns_for(os, arch).unwrap();
            let first = all_assets
                .iter()
                .copied()
                .find(|name| matches_all(name, &patterns));
            assert_eq!(first, Some(expected), "target {os}/{arch}");
        }
        // Legacy standalone Windows builds (<= 0.4.0) search for ["windows", arch, ".exe"]
        // and must resolve to the migration bootstrapper .exe, never the .msi or .minisig.
        for (arch, expected) in [
            ("amd64", "Kindle-Thing-windows-amd64.exe"),
            ("aarch64", "Kindle-Thing-windows-aarch64.exe"),
        ] {
            let legacy = vec!["windows".to_string(), arch.to_string(), ".exe".to_string()];
            let first = all_assets
                .iter()
                .copied()
                .find(|name| matches_all(name, &legacy));
            assert_eq!(first, Some(expected), "legacy windows/{arch}");
        }
    }

    #[test]
    fn builds_engine_for_current_platform() {
        let dir = std::env::temp_dir().join("kindle-thing-updater-test");
        let engine = build_engine(dir).expect("engine should build on supported platforms");
        assert_eq!(
            engine.current_version().to_string(),
            env!("CARGO_PKG_VERSION")
        );
    }

    #[test]
    fn formats_not_found_check_errors_cleanly() {
        assert_eq!(
            format_error(&Error::Http("status 404".into()), true),
            "No published releases found yet."
        );
        assert_eq!(
            format_error(&Error::Parse("repository has no releases".into()), true),
            "No published releases found yet."
        );
    }
}
