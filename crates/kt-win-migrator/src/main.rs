#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod source;

#[cfg(any(target_os = "windows", test))]
use gpui_updater_core::Version;
#[cfg(any(target_os = "windows", test))]
use std::path::{Path, PathBuf};

#[cfg(target_os = "windows")]
const REG_KEY: &str = r"HKCU\Software\Kindle Thing";
#[cfg(any(target_os = "windows", test))]
const APP_EXE_NAME: &str = "kindle-thing.exe";
#[cfg(any(target_os = "windows", test))]
const CLI_EXE_NAME: &str = "kt.exe";
#[cfg(any(target_os = "windows", test))]
const DIRECTML_DLL_NAME: &str = "DirectML.dll";
#[cfg(target_os = "windows")]
const APPLIED_VERSION_FILE: &str = ".applied-version";

#[cfg(any(target_os = "windows", test))]
fn default_install_dir_from(local_app_data: &Path) -> PathBuf {
    local_app_data.join("Programs").join("Kindle Thing")
}

#[cfg(any(target_os = "windows", test))]
fn parse_lenient_version(raw: &str) -> Option<Version> {
    let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    if let Ok(v) = Version::parse(trimmed) {
        return Some(v);
    }
    let core = trimmed.split(['-', '+']).next()?;
    let nums: Vec<u64> = core
        .split('.')
        .map(|part| part.parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    match nums.as_slice() {
        [major] => Some(Version::new(*major, 0, 0)),
        [major, minor] => Some(Version::new(*major, *minor, 0)),
        [major, minor, patch] | [major, minor, patch, _] => {
            Some(Version::new(*major, *minor, *patch))
        }
        _ => None,
    }
}

#[cfg(any(target_os = "windows", test))]
fn parse_reg_query_value(stdout: &str, value_name: &str) -> Option<String> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix(value_name) else {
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
            return Some(val.to_string());
        }
    }
    None
}

#[cfg(any(target_os = "windows", test))]
const MODELS_DIR_NAME: &str = "models";

#[cfg(any(target_os = "windows", test))]
fn is_complete_install(dir: &Path) -> bool {
    let models_dir = dir.join(MODELS_DIR_NAME);
    let has_model = std::fs::read_dir(&models_dir).is_ok_and(|mut entries| {
        entries.any(|e| {
            e.ok().is_some_and(|entry| {
                entry.path().extension().is_some_and(|ext| ext == "onnx")
                    && entry.metadata().is_ok_and(|m| m.is_file() && m.len() > 0)
            })
        })
    });
    dir.join(APP_EXE_NAME).is_file()
        && dir.join(CLI_EXE_NAME).is_file()
        && dir.join(DIRECTML_DLL_NAME).is_file()
        && has_model
}

#[cfg(any(target_os = "windows", test))]
fn installed_is_current(installed_version: Option<&str>, target_version: &Version) -> bool {
    let Some(raw) = installed_version else {
        return false;
    };
    let Some(installed) = parse_lenient_version(raw) else {
        return false;
    };
    let installed_core = Version::new(installed.major, installed.minor, installed.patch);
    let target_core = Version::new(
        target_version.major,
        target_version.minor,
        target_version.patch,
    );
    installed_core >= target_core
}

#[cfg(any(target_os = "windows", test))]
fn same_file_path(a: &Path, b: &Path) -> bool {
    let ca = std::fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf());
    let cb = std::fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    ca.to_string_lossy()
        .eq_ignore_ascii_case(&cb.to_string_lossy())
}

#[cfg(target_os = "windows")]
fn query_registry_value(name: &str) -> Option<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new("reg.exe")
        .args(["query", REG_KEY, "/v", name])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    parse_reg_query_value(&stdout, name)
}

#[cfg(target_os = "windows")]
fn resolve_install_dir() -> Option<PathBuf> {
    if let Some(dir) = query_registry_value("InstallDir") {
        let path = PathBuf::from(dir);
        if !path.as_os_str().is_empty() {
            return Some(path);
        }
    }
    std::env::var_os("LOCALAPPDATA").map(|base| default_install_dir_from(Path::new(&base)))
}

#[cfg(target_os = "windows")]
fn updates_dir() -> PathBuf {
    if let Some(override_dir) = std::env::var_os("KINDLE_THING_DATA")
        && !override_dir.is_empty()
    {
        return PathBuf::from(override_dir).join("updates");
    }
    if let Some(proj) = directories::ProjectDirs::from("com", "kindlething", "KindleThing") {
        return proj.data_local_dir().join("updates");
    }
    std::env::temp_dir().join("kindle-thing-updates")
}

#[cfg(target_os = "windows")]
fn launch_installed(exe: &Path) -> Result<(), String> {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let mut cmd = std::process::Command::new(exe);
    cmd.args(args);
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("Couldn't start {}: {e}", exe.display()))
}

#[cfg(target_os = "windows")]
fn show_error_dialog(message: &str) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(
            hwnd: *mut std::ffi::c_void,
            text: *const u16,
            caption: *const u16,
            utype: u32,
        ) -> i32;
    }
    const MB_OK: u32 = 0x0000_0000;
    const MB_ICONERROR: u32 = 0x0000_0010;
    let text: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
    let caption: Vec<u16> = "Kindle Thing Installer"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: Both pointers reference valid NUL-terminated UTF-16 slices for the duration of the call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

#[cfg(target_os = "windows")]
fn run_migration() -> Result<(), String> {
    let self_exe = std::env::current_exe().ok();
    if let Some(ref exe) = self_exe {
        gpui_updater_core::install::remove_leftovers(exe);
    }

    let target_version = Version::parse(env!("CARGO_PKG_VERSION"))
        .map_err(|e| format!("Invalid migrator version: {e}"))?;

    // If Kindle Thing is already installed at this version or newer, forward straight to it so
    // any legacy Desktop/Taskbar shortcut to the old standalone .exe keeps working seamlessly.
    if let Some(install_dir) = resolve_install_dir() {
        let installed_exe = install_dir.join(APP_EXE_NAME);
        let reg_ver = query_registry_value("Version");
        let is_self = self_exe
            .as_deref()
            .is_some_and(|me| same_file_path(me, &installed_exe));
        if !is_self
            && is_complete_install(&install_dir)
            && installed_is_current(reg_ver.as_deref(), &target_version)
        {
            return launch_installed(&installed_exe);
        }
    }

    let dl_dir = updates_dir();
    std::fs::create_dir_all(&dl_dir)
        .map_err(|e| format!("Couldn't prepare update folder {}: {e}", dl_dir.display()))?;

    let engine = source::build_msi_engine(dl_dir.clone(), std::env::consts::ARCH)?;
    let release = engine
        .check()
        .map_err(|e| format!("Couldn't check GitHub Releases for the Kindle Thing installer: {e}"))?
        .ok_or_else(|| "No Kindle Thing MSI installer was found in GitHub Releases.".to_string())?;
    let artifact = engine
        .download(&release, |_, _| {})
        .map_err(|e| format!("Couldn't download and verify the Kindle Thing installer: {e}"))?;

    let msi_path = artifact.path();
    let log_path = msi_path.with_extension("log");
    let status = std::process::Command::new("msiexec.exe")
        .arg("/i")
        .arg(msi_path)
        .arg("/passive")
        .arg("/norestart")
        .arg("/l*v")
        .arg(&log_path)
        .status()
        .map_err(|e| format!("Couldn't launch Windows Installer (msiexec.exe): {e}"))?;

    let code = status.code().unwrap_or(-1);
    if code != 0 && code != 3010 {
        return Err(format!(
            "Windows Installer exited with code {code}.\n\nSee log: {}",
            log_path.display()
        ));
    }

    let _ = std::fs::write(
        dl_dir.join(APPLIED_VERSION_FILE),
        release.version.to_string(),
    );

    let install_dir = resolve_install_dir().ok_or_else(|| {
        "Kindle Thing installed, but its installation folder could not be located.".to_string()
    })?;
    let installed_exe = install_dir.join(APP_EXE_NAME);
    if !installed_exe.is_file() {
        return Err(format!(
            "Kindle Thing installer finished, but {} was not found.",
            installed_exe.display()
        ));
    }

    launch_installed(&installed_exe)
}

#[cfg(target_os = "windows")]
fn main() {
    if let Err(err) = run_migration() {
        let (owner, repo) = source::update_repo();
        let full = format!(
            "Kindle Thing couldn't finish migrating to the installed version.\n\n\
             {err}\n\n\
             You can download the Windows installer (.msi) directly from:\n\
             https://github.com/{owner}/{repo}/releases/latest"
        );
        show_error_dialog(&full);
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "windows"))]
fn main() {
    let _ = (source::update_repo, source::build_msi_engine);
    eprintln!("kindle-thing-migrator is a Windows-only installer bootstrapper.");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_windows_reg_query_output() {
        let output = "\r\nHKEY_CURRENT_USER\\Software\\Kindle Thing\r\n\
            \x20\x20\x20\x20InstallDir    REG_SZ    C:\\Users\\Alice Smith\\AppData\\Local\\Programs\\Kindle Thing\\\r\n\
            \x20\x20\x20\x20Version       REG_SZ    0.5.0.0\r\n";
        assert_eq!(
            parse_reg_query_value(output, "InstallDir").as_deref(),
            Some(r"C:\Users\Alice Smith\AppData\Local\Programs\Kindle Thing\")
        );
        assert_eq!(
            parse_reg_query_value(output, "Version").as_deref(),
            Some("0.5.0.0")
        );
        assert_eq!(parse_reg_query_value(output, "Missing"), None);
    }

    #[test]
    fn compares_msi_quad_and_semver_versions() {
        let target = Version::parse("0.5.0").unwrap();
        assert!(installed_is_current(Some("0.5.0.0"), &target));
        assert!(installed_is_current(Some("0.5.1"), &target));
        assert!(installed_is_current(Some("1.0.0.0"), &target));
        assert!(!installed_is_current(Some("0.4.9.0"), &target));
        assert!(!installed_is_current(None, &target));
        assert!(!installed_is_current(Some("invalid"), &target));
    }

    #[test]
    fn checks_complete_install_requires_exe_directml_and_models() {
        let dir =
            std::env::temp_dir().join(format!("kt-win-migrator-complete-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!is_complete_install(&dir));
        std::fs::write(dir.join(APP_EXE_NAME), b"exe").unwrap();
        assert!(!is_complete_install(&dir));
        std::fs::write(dir.join(CLI_EXE_NAME), b"cli").unwrap();
        assert!(!is_complete_install(&dir));
        std::fs::write(dir.join(DIRECTML_DLL_NAME), b"dll").unwrap();
        assert!(!is_complete_install(&dir));
        std::fs::create_dir_all(dir.join(MODELS_DIR_NAME)).unwrap();
        std::fs::write(dir.join(MODELS_DIR_NAME).join("test.onnx"), b"onnx").unwrap();
        assert!(is_complete_install(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolves_default_per_user_install_dir() {
        let base = Path::new("/tmp/LocalAppData");
        assert_eq!(
            default_install_dir_from(base),
            PathBuf::from("/tmp/LocalAppData/Programs/Kindle Thing")
        );
    }

    #[test]
    fn detects_matching_paths_case_insensitively() {
        assert!(same_file_path(
            Path::new("/tmp/KindleThing/kindle-thing.exe"),
            Path::new("/tmp/kindlething/KINDLE-THING.EXE")
        ));
        assert!(!same_file_path(
            Path::new("/tmp/Downloads/kindle-thing.exe"),
            Path::new("/tmp/Programs/kindle-thing.exe")
        ));
    }
}
