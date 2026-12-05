use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use uuid::Uuid;

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
const INSTANCE_IPC_FILE: &str = "app.ipc";
#[cfg_attr(feature = "fake-ui", allow(dead_code))]
const MAX_IPC_BYTES: u64 = 64 * 1024;

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
#[derive(Deserialize, Serialize)]
struct InstanceMessage {
    token: String,
    paths: Vec<PathBuf>,
}

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
pub struct InstanceIpcGuard {
    path: PathBuf,
}

impl Drop for InstanceIpcGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Listen on an ephemeral loopback port so a second launch (or CLI invocation while already open)
/// activates the existing window and forwards any file/folder paths to import.
#[cfg_attr(feature = "fake-ui", allow(dead_code))]
pub fn start_instance_ipc(
    root: &Path,
    incoming: async_channel::Sender<Vec<PathBuf>>,
) -> Option<InstanceIpcGuard> {
    let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).ok()?;
    let port = listener.local_addr().ok()?.port();
    let token = Uuid::new_v4().to_string();
    let ipc_path = root.join(INSTANCE_IPC_FILE);
    let tmp_path = root.join(format!("{INSTANCE_IPC_FILE}.tmp"));
    let contents = format!("{port}\n{token}\n");

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp_path)
            .ok()?;
        file.write_all(contents.as_bytes()).ok()?;
    }
    #[cfg(not(unix))]
    {
        fs::write(&tmp_path, contents.as_bytes()).ok()?;
    }
    replace_file(&tmp_path, &ipc_path).ok()?;

    let _ = std::thread::Builder::new()
        .name("kindle-thing-ipc".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                let mut reader = BufReader::new((&stream).take(MAX_IPC_BYTES));
                let mut line = String::new();
                if reader.read_line(&mut line).is_ok()
                    && let Ok(msg) = serde_json::from_str::<InstanceMessage>(&line)
                    && msg.token == token
                {
                    let _ = incoming.send_blocking(msg.paths);
                    let mut writer = stream;
                    let _ = writer.write_all(b"ok\n");
                }
            }
        });

    Some(InstanceIpcGuard { path: ipc_path })
}

/// Forward CLI arguments (or an empty wake signal) to an already-running instance.
#[cfg_attr(feature = "fake-ui", allow(dead_code))]
pub fn notify_running_instance(root: &Path, paths: &[PathBuf]) -> bool {
    let Ok(raw) = fs::read_to_string(root.join(INSTANCE_IPC_FILE)) else {
        return false;
    };
    let mut lines = raw.lines();
    let Some(port) = lines.next().and_then(|s| s.trim().parse::<u16>().ok()) else {
        return false;
    };
    let Some(token) = lines.next().map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(500)) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let Ok(payload) = serde_json::to_string(&InstanceMessage {
        token: token.to_owned(),
        paths: paths.to_vec(),
    }) else {
        return false;
    };
    if stream.write_all(payload.as_bytes()).is_err() || stream.write_all(b"\n").is_err() {
        return false;
    }
    let _ = stream.flush();
    let mut ack = [0u8; 8];
    matches!(stream.read(&mut ack), Ok(n) if n > 0)
}

/// Convert a `file://` URL (e.g. from macOS Finder/Dock drops) into a local filesystem path.
pub fn file_url_to_path(url: &str) -> Option<PathBuf> {
    let rest = url
        .strip_prefix("file://localhost")
        .or_else(|| url.strip_prefix("file://"))?;
    let without_query = rest.split(['?', '#']).next().unwrap_or(rest);
    let mut decoded = crate::engine::books::percent_decode(without_query);
    if decoded.is_empty() {
        return None;
    }
    // Strip leading '/' before a Windows drive letter like "/C:/Users/..."
    let bytes = decoded.as_bytes();
    if bytes.len() >= 4
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
        && (bytes[3] == b'/' || bytes[3] == b'\\')
    {
        decoded.remove(0);
    }
    while decoded.len() > 1 && decoded.ends_with('/') && !decoded.ends_with(":/") {
        decoded.pop();
    }
    Some(clean_path(PathBuf::from(decoded)))
}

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

pub const fn settings_keybinding() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "cmd-,"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "ctrl-,"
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

/// Open an `https://` URL in the user's default browser.
pub fn open_url(url: &str) {
    if !url.starts_with("https://") {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("/usr/bin/open").arg(url).spawn();
    }
    #[cfg(target_os = "windows")]
    {
        let _ = Command::new("explorer.exe").arg(url).spawn();
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = Command::new("xdg-open").arg(url).spawn();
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

    #[test]
    fn parses_file_urls_for_finder_and_dock_drops() {
        assert_eq!(
            file_url_to_path("file:///Users/reader/My%20Comic/"),
            Some(PathBuf::from("/Users/reader/My Comic"))
        );
        assert_eq!(
            file_url_to_path("file://localhost/tmp/book%201.epub"),
            Some(PathBuf::from("/tmp/book 1.epub"))
        );
        assert_eq!(
            file_url_to_path("file:///C:/Users/Reader/book.epub"),
            Some(PathBuf::from("C:/Users/Reader/book.epub"))
        );
        assert_eq!(file_url_to_path("https://example.com/book.epub"), None);
    }

    #[test]
    fn instance_ipc_forwards_paths_and_rejects_wrong_token() {
        let dir = std::env::temp_dir().join(format!("kt-ipc-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let (tx, rx) = async_channel::unbounded();
        let guard = start_instance_ipc(&dir, tx).expect("IPC listener should start");

        // Wrong token must be ignored
        let raw = fs::read_to_string(dir.join(INSTANCE_IPC_FILE)).unwrap();
        let port: u16 = raw.lines().next().unwrap().parse().unwrap();
        {
            let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            let bad = serde_json::to_string(&InstanceMessage {
                token: "wrong-token".into(),
                paths: vec![PathBuf::from("/tmp/evil")],
            })
            .unwrap();
            writeln!(s, "{bad}").unwrap();
        }

        // Valid token delivers paths
        let expected = vec![
            PathBuf::from("/tmp/comic-a"),
            PathBuf::from("/tmp/book.epub"),
        ];
        assert!(notify_running_instance(&dir, &expected));
        assert_eq!(rx.recv_blocking().unwrap(), expected);

        drop(guard);
        assert!(!dir.join(INSTANCE_IPC_FILE).exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
