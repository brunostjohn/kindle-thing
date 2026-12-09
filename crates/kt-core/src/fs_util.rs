//! Cross-platform filesystem, temp-file RAII, streaming copy, and path normalization helpers.

use anyhow::{Context, Result, bail};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

/// RAII guard that removes a temporary file on drop unless disarmed via [`Self::disarm`].
pub struct TempFileGuard(Option<PathBuf>);

impl TempFileGuard {
    pub fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    pub fn disarm(&mut self) {
        self.0 = None;
    }

    pub fn path(&self) -> Option<&Path> {
        self.0.as_deref()
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Copy bytes from `reader` into `writer` using a caller-owned scratch buffer.
pub fn copy_with_buf<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    buf: &mut [u8],
) -> io::Result<u64> {
    let mut total = 0u64;
    loop {
        let n = match reader.read(buf) {
            Ok(0) => return Ok(total),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        writer.write_all(&buf[..n])?;
        total += n as u64;
    }
}

/// Strip Windows verbatim path prefixes (`\\?\C:\...`, `\\?\UNC\server\share`) so paths
/// display cleanly in the UI and work reliably with `explorer.exe`.
pub fn strip_windows_verbatim_str(s: &str) -> String {
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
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
            use std::time::Duration;
            use uuid::Uuid;

            if dst.exists() {
                if let Ok(meta) = fs::metadata(dst) {
                    let mut perms = meta.permissions();
                    if perms.readonly() {
                        perms.set_readonly(false);
                        let _ = fs::set_permissions(dst, perms);
                    }
                }
                let backup = dst.with_file_name(format!(
                    ".{}.bak-{}",
                    dst.file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("replace"),
                    &Uuid::new_v4().simple().to_string()[..8]
                ));
                let mut moved_aside = false;
                for attempt in 0..4 {
                    if fs::rename(dst, &backup).is_ok() {
                        moved_aside = true;
                        break;
                    }
                    if attempt < 3 {
                        std::thread::sleep(Duration::from_millis(25 * (attempt + 1)));
                    }
                }
                if moved_aside {
                    let mut last_err = None;
                    for attempt in 0..4 {
                        match fs::rename(tmp, dst) {
                            Ok(()) => {
                                let _ = fs::remove_file(&backup);
                                return Ok(());
                            }
                            Err(e) => {
                                last_err = Some(e);
                                if attempt < 3 {
                                    std::thread::sleep(Duration::from_millis(25 * (attempt + 1)));
                                }
                            }
                        }
                    }
                    let _ = fs::rename(&backup, dst);
                    return Err(last_err.unwrap_or(err));
                }
            }
            Err(err)
        }
        #[cfg(not(windows))]
        Err(err) => Err(err),
    }
}

/// Ask the platform allocator to return freed heap arenas back to the OS after heavy bursts
/// (e.g. comic conversions, closing preview modals, or leaving online search) so idle RSS stays low.
pub fn release_unused_heap_memory() {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
        }
        // SAFETY: Passing NULL requests pressure relief across all default malloc zones; goal = 0
        // asks the allocator to purge as much free/reclaimable space as possible safely.
        unsafe {
            let _ = malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
        }
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        // SAFETY: Standard glibc hint to release free top-of-heap memory back to the OS.
        unsafe {
            let _ = malloc_trim(0);
        }
    }
}

/// Resolve the application data root directory (honoring `KINDLE_THING_DATA`).
pub fn app_data() -> Result<PathBuf> {
    if let Some(root) = std::env::var_os("KINDLE_THING_DATA") {
        if root.is_empty() {
            bail!("KINDLE_THING_DATA must not be empty");
        }
        return Ok(PathBuf::from(root));
    }
    directories::ProjectDirs::from("com", "kindlething", "KindleThing")
        .map(|dirs| dirs.data_local_dir().to_path_buf())
        .context("Couldn't locate the application data directory.")
}

/// Format a byte count into a concise human-readable string (`B`, `KB`, `MB`, `GB`).
pub fn human_bytes(bytes: u64) -> String {
    const GIB: u64 = 1_073_741_824;
    const MIB: u64 = 1_048_576;
    const KIB: u64 = 1_024;
    if bytes >= GIB {
        format!("{:.2} GB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.1} MB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        let kb = bytes as f64 / KIB as f64;
        if kb < 100.0 {
            format!("{kb:.1} KB")
        } else {
            format!("{kb:.0} KB")
        }
    } else {
        format!("{bytes} B")
    }
}

/// Platform-specific hint shown when the Kindle USB interface is claimed by another process.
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

/// Restore the host's original `LD_LIBRARY_PATH` before spawning external desktop tools
/// (like `xdg-open`) from inside a Linux AppImage so bundled fallback libs never leak into them.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn restore_host_library_env(cmd: &mut std::process::Command) {
    if std::env::var_os("KINDLE_THING_ORIG_LD_LIBRARY_PATH_SET").is_some() {
        if let Some(orig) = std::env::var_os("KINDLE_THING_ORIG_LD_LIBRARY_PATH") {
            cmd.env("LD_LIBRARY_PATH", orig);
        }
    } else if std::env::var_os("APPIMAGE").is_some() {
        cmd.env_remove("LD_LIBRARY_PATH");
    }
}

/// Open an `https://` URL in the user's default browser.
pub fn open_url(url: &str) {
    if !url.starts_with("https://") {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("/usr/bin/open").arg(url).spawn();
    }
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer.exe").arg(url).spawn();
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let mut cmd = std::process::Command::new("xdg-open");
        restore_host_library_env(&mut cmd);
        let _ = cmd.arg(url).spawn();
    }
}

/// Locate the workspace `fixtures/` directory from any workspace crate.
pub fn workspace_fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("fixtures")
}
