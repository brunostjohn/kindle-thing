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
const MAX_IPC_BYTES: u64 = 4 * 1024 * 1024;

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

fn is_bare_filesystem_path(s: &str) -> bool {
    if s.starts_with('/')
        || s.starts_with("./")
        || s.starts_with("../")
        || s.starts_with(r"\\")
        || s.starts_with(r".\")
        || s.starts_with(r"..\")
    {
        return true;
    }
    let bytes = s.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

/// Convert a `file://` URL (e.g. from macOS Finder/Dock drops) or an existing bare filesystem path
/// into a local `PathBuf`.
pub fn file_url_to_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file://"))
    {
        let after_scheme = &trimmed[7..];
        let rest_preview = if after_scheme
            .get(..9)
            .is_some_and(|h| h.eq_ignore_ascii_case("localhost"))
            && after_scheme.as_bytes().get(9).is_none_or(|&b| b == b'/')
        {
            &after_scheme[9..]
        } else {
            after_scheme
        };
        if rest_preview
            .split(['?', '#'])
            .next()
            .unwrap_or("")
            .is_empty()
        {
            return None;
        }
        if let Ok(parsed) = url::Url::parse(trimmed)
            && parsed.scheme().eq_ignore_ascii_case("file")
            && let Ok(path) = parsed.to_file_path()
        {
            if let Some(s) = path.to_str() {
                let mut normalized = s.to_owned();
                let bytes = normalized.as_bytes();
                if bytes.len() >= 4
                    && bytes[0] == b'/'
                    && bytes[1].is_ascii_alphabetic()
                    && bytes[2] == b':'
                    && (bytes[3] == b'/' || bytes[3] == b'\\')
                {
                    normalized.remove(0);
                }
                while normalized.len() > 1
                    && normalized.ends_with('/')
                    && !normalized.ends_with(":/")
                {
                    normalized.pop();
                }
                return Some(clean_path(PathBuf::from(normalized)));
            }
            return Some(clean_path(path));
        }
        // Fallback for non-standard `file://` strings (e.g. unescaped spaces or Windows paths on POSIX tests).
        let after_scheme = &trimmed[7..];
        let rest = if after_scheme
            .get(..9)
            .is_some_and(|h| h.eq_ignore_ascii_case("localhost"))
            && after_scheme.as_bytes().get(9).is_none_or(|&b| b == b'/')
        {
            &after_scheme[9..]
        } else {
            after_scheme
        };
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
        return Some(clean_path(PathBuf::from(decoded)));
    }

    let candidate = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| {
            trimmed
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
        })
        .unwrap_or(trimmed);
    if is_bare_filesystem_path(candidate) && Path::new(candidate).exists() {
        return Some(clean_path(PathBuf::from(candidate)));
    }
    None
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
            // or marked read-only. Never delete `dst` before `tmp` is safely in place: move `dst`
            // aside to a temporary sibling backup and restore it if the rename still fails.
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

#[allow(dead_code)]
pub const fn command_palette_keybinding() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "cmd-k"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "ctrl-k"
    }
}

#[allow(dead_code)]
pub const fn search_keybinding() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "cmd-f"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "ctrl-f"
    }
}

#[allow(dead_code)]
pub const fn paste_keybinding() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "cmd-v"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "ctrl-v"
    }
}

#[allow(dead_code)]
pub const fn convert_keybinding() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "cmd-enter"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "ctrl-enter"
    }
}

#[allow(dead_code)]
pub const fn select_all_keybinding() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "cmd-a"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "ctrl-a"
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardPayload {
    Files(Vec<PathBuf>),
    ImageBytes(Vec<u8>),
    Url(String),
    Empty,
}

/// Parse plain clipboard text into file paths (`file://` URLs or existing local paths)
/// or a single `http://` / `https://` web URL.
#[allow(dead_code)]
pub fn parse_clipboard_text_payload(text: &str) -> ClipboardPayload {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return ClipboardPayload::Empty;
    }

    let raw_lines: Vec<&str> = trimmed
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if raw_lines.is_empty() {
        return ClipboardPayload::Empty;
    }

    // RFC 2483 `text/uri-list` allows `#` comment lines alongside `file://` URIs.
    let has_file_uri = raw_lines.iter().any(|l| {
        l.get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("file://"))
    });
    let path_lines: Vec<&str> = if has_file_uri {
        raw_lines
            .iter()
            .copied()
            .filter(|l| !l.starts_with('#'))
            .collect()
    } else {
        raw_lines.clone()
    };

    if !path_lines.is_empty() {
        let mut paths = Vec::with_capacity(path_lines.len());
        let mut all_paths = true;
        for line in &path_lines {
            if let Some(path) = file_url_to_path(line) {
                if !paths.contains(&path) {
                    paths.push(path);
                }
            } else {
                all_paths = false;
                break;
            }
        }
        if all_paths && !paths.is_empty() {
            return ClipboardPayload::Files(paths);
        }
    }

    if raw_lines.len() == 1 {
        let candidate = raw_lines[0];
        if !candidate.chars().any(char::is_whitespace)
            && let Ok(parsed) = url::Url::parse(candidate)
            && matches!(parsed.scheme(), "http" | "https")
            && parsed.host_str().is_some()
        {
            return ClipboardPayload::Url(candidate.to_owned());
        }
    }

    ClipboardPayload::Empty
}

/// Returns `true` when `read_system_clipboard()` spawns external helper processes and should run
/// on a background thread (Windows/Linux), and `false` on macOS where `NSPasteboard` must be
/// accessed on the main thread.
#[allow(dead_code)]
pub const fn read_system_clipboard_needs_background() -> bool {
    !cfg!(target_os = "macos")
}

/// Read the OS system clipboard for `Cmd+V` / `Ctrl+V` import:
/// copied files/folders, cover image bytes, or a web URL.
#[allow(dead_code)]
pub fn read_system_clipboard() -> ClipboardPayload {
    #[cfg(target_os = "macos")]
    {
        use objc2::{msg_send, rc::Retained, runtime::AnyObject};
        use objc2_app_kit::NSPasteboard;
        use objc2_foundation::{NSArray, NSString, NSURL};

        let pb = NSPasteboard::generalPasteboard();

        // 1. Copied file/folder URLs (e.g. Cmd+C in Finder)
        let file_url_type = NSString::from_str("public.file-url");
        // SAFETY: `-[NSPasteboard pasteboardItems]` returns an optional `NSArray<NSPasteboardItem *>`.
        let items: Option<Retained<NSArray<AnyObject>>> =
            unsafe { msg_send![&*pb, pasteboardItems] };
        if let Some(items) = items {
            let mut paths = Vec::new();
            for idx in 0..items.count() {
                let item = items.objectAtIndex(idx);
                // SAFETY: `-[NSPasteboardItem stringForType:]` accepts an `NSString *` UTI
                // and returns an optional `NSString *`.
                let raw_url: Option<Retained<NSString>> =
                    unsafe { msg_send![&*item, stringForType: &*file_url_type] };
                if let Some(raw_url) = raw_url
                    && let Some(url) = NSURL::URLWithString(&raw_url)
                {
                    let resolved = url.filePathURL().unwrap_or(url);
                    if resolved.isFileURL()
                        && let Some(path) = resolved.to_file_path()
                        && path.exists()
                    {
                        let cleaned = clean_path(path);
                        if !paths.contains(&cleaned) {
                            paths.push(cleaned);
                        }
                    }
                }
            }
            if !paths.is_empty() {
                return ClipboardPayload::Files(paths);
            }
        }

        // 2. Copied image data (screenshots, browser "Copy Image", etc.)
        for uti in ["public.png", "public.jpeg", "public.tiff"] {
            let ty = NSString::from_str(uti);
            if let Some(data) = pb.dataForType(&ty) {
                let bytes = data.to_vec();
                if !bytes.is_empty() {
                    return ClipboardPayload::ImageBytes(bytes);
                }
            }
        }

        // 3. Copied plain text / URLs
        for uti in ["public.utf8-plain-text", "public.url"] {
            let ty = NSString::from_str(uti);
            if let Some(text) = pb.stringForType(&ty) {
                let payload = parse_clipboard_text_payload(&text.to_string());
                if payload != ClipboardPayload::Empty {
                    return payload;
                }
            }
        }

        ClipboardPayload::Empty
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let mut drop_cmd = Command::new("powershell.exe");
        drop_cmd
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; (Get-Clipboard -Format FileDropList) | ForEach-Object { $_.FullName }",
            ])
            .creation_flags(CREATE_NO_WINDOW);
        if let Ok(out) = drop_cmd.output()
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            let mut paths = Vec::new();
            for line in text.lines() {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    let path = clean_path(PathBuf::from(trimmed));
                    if path.exists() && !paths.contains(&path) {
                        paths.push(path);
                    }
                }
            }
            if !paths.is_empty() {
                return ClipboardPayload::Files(paths);
            }
        }

        // Check for a copied bitmap/image (screenshots, browser "Copy Image", etc.)
        let clip_png = std::env::temp_dir().join(format!(
            "kindle-thing-clip-{}.png",
            &Uuid::new_v4().simple().to_string()[..12]
        ));
        let mut img_cmd = Command::new("powershell.exe");
        img_cmd
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "$img = Get-Clipboard -Format Image; if ($null -ne $img) { $img.Save($env:KT_CLIP_PNG, [System.Drawing.Imaging.ImageFormat]::Png); $img.Dispose() }",
            ])
            .env("KT_CLIP_PNG", &clip_png)
            .creation_flags(CREATE_NO_WINDOW);
        let img_ok = img_cmd.output().is_ok_and(|out| out.status.success());
        let img_bytes = if img_ok {
            fs::read(&clip_png).ok().filter(|b| !b.is_empty())
        } else {
            None
        };
        let _ = fs::remove_file(&clip_png);
        if let Some(bytes) = img_bytes {
            return ClipboardPayload::ImageBytes(bytes);
        }

        let mut text_cmd = Command::new("powershell.exe");
        text_cmd
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; Get-Clipboard",
            ])
            .creation_flags(CREATE_NO_WINDOW);
        if let Ok(out) = text_cmd.output()
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            return parse_clipboard_text_payload(&text);
        }

        ClipboardPayload::Empty
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        fn run_clip(program: &str, args: &[&str]) -> Option<Vec<u8>> {
            let out = Command::new(program).args(args).output().ok()?;
            if out.status.success() && !out.stdout.is_empty() {
                Some(out.stdout)
            } else {
                None
            }
        }

        let prefer_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
        let read_mime = |mime: Option<&str>| -> Option<Vec<u8>> {
            let try_wl = || match mime {
                Some(m) => run_clip("wl-paste", &["--no-newline", "--type", m]),
                None => run_clip("wl-paste", &["--no-newline"]),
            };
            let try_xclip = || match mime {
                Some(m) => run_clip("xclip", &["-selection", "clipboard", "-o", "-t", m]),
                None => run_clip("xclip", &["-selection", "clipboard", "-o"]),
            };
            if prefer_wayland {
                try_wl().or_else(try_xclip)
            } else {
                try_xclip().or_else(try_wl)
            }
        };

        if let Some(raw) = read_mime(Some("text/uri-list")) {
            let text = String::from_utf8_lossy(&raw);
            if let ClipboardPayload::Files(paths) = parse_clipboard_text_payload(&text) {
                let existing: Vec<PathBuf> = paths.into_iter().filter(|p| p.exists()).collect();
                if !existing.is_empty() {
                    return ClipboardPayload::Files(existing);
                }
            }
        }

        if let Some(png) = read_mime(Some("image/png")) {
            return ClipboardPayload::ImageBytes(png);
        }

        if let Some(raw) = read_mime(None) {
            let text = String::from_utf8_lossy(&raw);
            return parse_clipboard_text_payload(&text);
        }

        ClipboardPayload::Empty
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

#[cfg(target_os = "macos")]
mod macos_picker {
    use super::{
        FolderFilterKind, folder_contains_supported_books, path_matches_allowed_suffixes,
        validate_folder_selection,
    };
    use block2::RcBlock;
    use objc2::{
        DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
        rc::Retained,
        runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject},
    };
    use objc2_app_kit::{
        NSModalResponse, NSModalResponseOK, NSOpenPanel, NSOpenSavePanelDelegate, NSWorkspace,
    };
    use objc2_foundation::{
        NSCocoaErrorDomain, NSDictionary, NSError, NSLocalizedDescriptionKey, NSString, NSURL,
    };
    use std::{cell::Cell, path::PathBuf};

    enum PickerFilter {
        Files(&'static [&'static str]),
        Folder(FolderFilterKind),
        FilesOrFolders(&'static [&'static str]),
    }

    struct FilterIvars {
        filter: PickerFilter,
    }

    define_class!(
        // SAFETY: `NSObject` has no subclassing requirements and `FileFilterDelegate` does not
        // implement `Drop`.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[ivars = FilterIvars]
        struct FileFilterDelegate;

        unsafe impl NSObjectProtocol for FileFilterDelegate {}

        unsafe impl NSOpenSavePanelDelegate for FileFilterDelegate {
            #[unsafe(method(panel:shouldEnableURL:))]
            unsafe fn panel_should_enable_url(&self, _sender: &AnyObject, url: &NSURL) -> bool {
                self.should_enable(url)
            }

            #[unsafe(method(panel:validateURL:error:))]
            unsafe fn panel_validate_url(
                &self,
                _sender: &AnyObject,
                url: &NSURL,
                out_error: Option<&mut *mut NSError>,
            ) -> bool {
                match self.validate_url(url) {
                    Ok(()) => true,
                    Err(err) => {
                        if let Some(out) = out_error {
                            *out = Retained::autorelease_ptr(err);
                        }
                        false
                    }
                }
            }
        }
    );

    impl FileFilterDelegate {
        fn new(mtm: MainThreadMarker, filter: PickerFilter) -> Retained<Self> {
            let this = Self::alloc(mtm).set_ivars(FilterIvars { filter });
            // SAFETY: Standard `[NSObject init]` on freshly allocated subclass.
            unsafe { msg_send![super(this), init] }
        }

        fn is_browsable_directory(url: &NSURL, path: &std::path::Path) -> bool {
            if !path.is_dir() {
                return false;
            }
            // Allow browsing regular directories while greying out macOS packages (.app, .pages, etc.).
            let is_package = url
                .path()
                .is_some_and(|p| NSWorkspace::sharedWorkspace().isFilePackageAtPath(&p));
            !is_package
        }

        fn should_enable(&self, url: &NSURL) -> bool {
            if !url.isFileURL() {
                return false;
            }
            let Some(path) = url.to_file_path() else {
                return false;
            };
            match self.ivars().filter {
                PickerFilter::Files(suffixes) | PickerFilter::FilesOrFolders(suffixes) => {
                    if path.is_dir() {
                        Self::is_browsable_directory(url, &path)
                    } else {
                        path_matches_allowed_suffixes(&path, suffixes)
                    }
                }
                PickerFilter::Folder(_) => Self::is_browsable_directory(url, &path),
            }
        }

        fn validate_url(&self, url: &NSURL) -> Result<(), Retained<NSError>> {
            match self.ivars().filter {
                PickerFilter::Files(_) => Ok(()),
                PickerFilter::Folder(kind) => {
                    let Some(path) = url.to_file_path() else {
                        return Err(make_ns_error("Please choose a local folder."));
                    };
                    validate_folder_selection(&path, kind).map_err(make_ns_error)
                }
                PickerFilter::FilesOrFolders(suffixes) => {
                    let Some(path) = url.to_file_path() else {
                        return Err(make_ns_error("Please choose a local file or folder."));
                    };
                    if path.is_dir() {
                        if validate_folder_selection(&path, FolderFilterKind::ComicFolder).is_ok()
                            || validate_folder_selection(&path, FolderFilterKind::CalibreLibrary)
                                .is_ok()
                            || folder_contains_supported_books(&path, suffixes)
                        {
                            Ok(())
                        } else {
                            Err(make_ns_error(
                                "Choose a supported book file, comic image folder, Calibre library, or folder of books.",
                            ))
                        }
                    } else if path_matches_allowed_suffixes(&path, suffixes) {
                        Ok(())
                    } else {
                        Err(make_ns_error("That file type isn't supported."))
                    }
                }
            }
        }
    }

    fn make_ns_error(message: &str) -> Retained<NSError> {
        let desc = NSString::from_str(message);
        let desc_obj: &AnyObject = desc.as_ref();
        // SAFETY: `NSLocalizedDescriptionKey` and `NSCocoaErrorDomain` are static Foundation constants.
        unsafe {
            let user_info = NSDictionary::from_slices(&[NSLocalizedDescriptionKey], &[desc_obj]);
            NSError::errorWithDomain_code_userInfo(NSCocoaErrorDomain, 256, Some(&user_info))
        }
    }

    #[derive(Clone, Copy)]
    enum ResultGuard {
        Files(&'static [&'static str]),
        Folders,
        FilesOrFolders(&'static [&'static str]),
    }

    fn run_open_panel(
        prompt: &str,
        multiple: bool,
        choose_files: bool,
        choose_directories: bool,
        filter: PickerFilter,
    ) -> async_channel::Receiver<Option<Vec<PathBuf>>> {
        let (tx, rx) = async_channel::bounded(1);
        let Some(mtm) = MainThreadMarker::new() else {
            let _ = tx.send_blocking(None);
            return rx;
        };

        let panel = NSOpenPanel::openPanel(mtm);
        panel.setCanChooseFiles(choose_files);
        panel.setCanChooseDirectories(choose_directories);
        panel.setAllowsMultipleSelection(multiple);
        panel.setCanCreateDirectories(false);
        panel.setResolvesAliases(false);
        if !prompt.is_empty() {
            panel.setPrompt(Some(&NSString::from_str(prompt)));
        }

        let guard = match filter {
            PickerFilter::Files(s) => ResultGuard::Files(s),
            PickerFilter::Folder(_) => ResultGuard::Folders,
            PickerFilter::FilesOrFolders(s) => ResultGuard::FilesOrFolders(s),
        };
        let delegate = FileFilterDelegate::new(mtm, filter);
        // SAFETY: `delegate` is retained inside `handler` until the panel finishes and clears it.
        unsafe {
            panel.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        }

        let done_tx = Cell::new(Some(tx));
        let panel_ref = panel.clone();
        let handler = RcBlock::new(move |response: NSModalResponse| {
            // Keep delegate alive through the full panel session, then detach cleanly.
            let _keep_delegate = &delegate;
            // SAFETY: Clearing the weak delegate reference on the main thread when dismissed.
            unsafe {
                panel_ref.setDelegate(None);
            }
            let Some(tx) = done_tx.take() else {
                return;
            };
            let selected = (response == NSModalResponseOK).then(|| {
                panel_ref
                    .URLs()
                    .iter()
                    .filter(|u| u.isFileURL())
                    .filter_map(|u| u.to_file_path())
                    .filter(|p| match guard {
                        ResultGuard::Files(s) => path_matches_allowed_suffixes(p, s),
                        ResultGuard::Folders => p.is_dir(),
                        ResultGuard::FilesOrFolders(s) => {
                            p.is_dir() || path_matches_allowed_suffixes(p, s)
                        }
                    })
                    .collect::<Vec<_>>()
            });
            let _ = tx.send_blocking(selected);
        });

        panel.beginWithCompletionHandler(&handler);
        rx
    }

    pub fn prompt_for_filtered_files(
        prompt: &str,
        multiple: bool,
        allowed_suffixes: &'static [&'static str],
    ) -> async_channel::Receiver<Option<Vec<PathBuf>>> {
        run_open_panel(
            prompt,
            multiple,
            true,
            false,
            PickerFilter::Files(allowed_suffixes),
        )
    }

    pub fn prompt_for_filtered_folders(
        prompt: &str,
        multiple: bool,
        kind: FolderFilterKind,
    ) -> async_channel::Receiver<Option<Vec<PathBuf>>> {
        run_open_panel(prompt, multiple, false, true, PickerFilter::Folder(kind))
    }

    pub fn prompt_for_books_or_folders(
        prompt: &str,
        multiple: bool,
        allowed_suffixes: &'static [&'static str],
    ) -> async_channel::Receiver<Option<Vec<PathBuf>>> {
        run_open_panel(
            prompt,
            multiple,
            true,
            true,
            PickerFilter::FilesOrFolders(allowed_suffixes),
        )
    }
}

#[cfg(target_os = "macos")]
pub use macos_picker::{
    prompt_for_books_or_folders, prompt_for_filtered_files, prompt_for_filtered_folders,
};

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

    #[test]
    fn filters_supported_book_cover_and_font_extensions() {
        assert!(path_matches_allowed_suffixes(
            Path::new("/tmp/Dune.epub"),
            SUPPORTED_BOOK_SUFFIXES
        ));
        assert!(path_matches_allowed_suffixes(
            Path::new("/tmp/WarAndPeace.FB2.ZIP"),
            SUPPORTED_BOOK_SUFFIXES
        ));
        assert!(path_matches_allowed_suffixes(
            Path::new("/tmp/Akira.CBZ"),
            SUPPORTED_BOOK_SUFFIXES
        ));
        assert!(!path_matches_allowed_suffixes(
            Path::new("/tmp/archive.zip"),
            SUPPORTED_BOOK_SUFFIXES
        ));
        assert!(!path_matches_allowed_suffixes(
            Path::new("/tmp/installer.dmg"),
            SUPPORTED_BOOK_SUFFIXES
        ));
        assert!(path_matches_allowed_suffixes(
            Path::new("/tmp/cover.WEBP"),
            SUPPORTED_COVER_SUFFIXES
        ));
        assert!(!path_matches_allowed_suffixes(
            Path::new("/tmp/book.epub"),
            SUPPORTED_COVER_SUFFIXES
        ));
        assert!(path_matches_allowed_suffixes(
            Path::new("/tmp/Literata.ttf"),
            SUPPORTED_FONT_SUFFIXES
        ));
        assert!(!path_matches_allowed_suffixes(
            Path::new("/tmp/Literata.woff2"),
            SUPPORTED_FONT_SUFFIXES
        ));
    }

    #[test]
    fn validates_comic_and_calibre_folder_selections() {
        let root = std::env::temp_dir().join(format!("kt-folder-val-{}", uuid::Uuid::new_v4()));
        let empty = root.join("empty");
        let comic = root.join("comic");
        let calibre = root.join("calibre");
        fs::create_dir_all(&empty).unwrap();
        fs::create_dir_all(&comic).unwrap();
        fs::create_dir_all(&calibre).unwrap();
        fs::write(comic.join("001.jpg"), b"fake-jpeg").unwrap();
        fs::write(calibre.join("metadata.db"), b"sqlite").unwrap();

        assert!(validate_folder_selection(&comic, FolderFilterKind::ComicFolder).is_ok());
        assert!(validate_folder_selection(&calibre, FolderFilterKind::CalibreLibrary).is_ok());
        assert!(
            validate_folder_selection(&comic.join("001.jpg"), FolderFilterKind::ComicFolder)
                .is_err()
        );

        #[cfg(not(feature = "fake-ui"))]
        {
            assert!(validate_folder_selection(&empty, FolderFilterKind::ComicFolder).is_err());
            assert!(validate_folder_selection(&empty, FolderFilterKind::CalibreLibrary).is_err());
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn file_url_to_path_also_handles_existing_bare_filesystem_paths() {
        let dir = std::env::temp_dir().join(format!("kt-bare-path-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let epub = dir.join("My Book.epub");
        fs::write(&epub, b"epub").unwrap();

        let raw = epub.to_string_lossy().into_owned();
        assert_eq!(file_url_to_path(&raw), Some(clean_path(epub.clone())));
        assert_eq!(
            file_url_to_path(&format!("  \"{raw}\"  ")),
            Some(clean_path(epub.clone()))
        );
        assert_eq!(
            file_url_to_path(&format!("'{raw}'")),
            Some(clean_path(epub.clone()))
        );
        assert_eq!(
            file_url_to_path(&dir.join("does-not-exist.epub").to_string_lossy()),
            None
        );
        assert_eq!(file_url_to_path("   "), None);
        assert_eq!(file_url_to_path("file://"), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_clipboard_text_payload_for_files_urls_and_plain_text() {
        assert_eq!(parse_clipboard_text_payload(""), ClipboardPayload::Empty);
        assert_eq!(
            parse_clipboard_text_payload("   \n\t  "),
            ClipboardPayload::Empty
        );

        // RFC 2483 text/uri-list with comments and duplicates
        assert_eq!(
            parse_clipboard_text_payload(
                "# copied from file manager\r\nfile:///tmp/Dune%201.epub\r\nfile:///tmp/Akira.cbz\r\nfile:///tmp/Dune%201.epub\r\n"
            ),
            ClipboardPayload::Files(vec![
                PathBuf::from("/tmp/Dune 1.epub"),
                PathBuf::from("/tmp/Akira.cbz"),
            ])
        );

        // Existing bare filesystem paths
        let dir = std::env::temp_dir().join(format!("kt-clip-paths-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.epub");
        let b = dir.join("b.cbz");
        fs::write(&a, b"a").unwrap();
        fs::write(&b, b"b").unwrap();
        let multi = format!("{}\n{}\n", a.display(), b.display());
        assert_eq!(
            parse_clipboard_text_payload(&multi),
            ClipboardPayload::Files(vec![clean_path(a), clean_path(b)])
        );
        let _ = fs::remove_dir_all(&dir);

        // Web URLs
        assert_eq!(
            parse_clipboard_text_payload("  https://example.com/articles/ebook?page=2#top  "),
            ClipboardPayload::Url("https://example.com/articles/ebook?page=2#top".into())
        );
        assert_eq!(
            parse_clipboard_text_payload("http://localhost:8080/post"),
            ClipboardPayload::Url("http://localhost:8080/post".into())
        );

        // Non-web URLs, prose, and malformed URLs yield Empty
        assert_eq!(
            parse_clipboard_text_payload("ftp://example.com/book.epub"),
            ClipboardPayload::Empty
        );
        assert_eq!(
            parse_clipboard_text_payload("https://"),
            ClipboardPayload::Empty
        );
        assert_eq!(
            parse_clipboard_text_payload("Just a normal sentence copied from a webpage."),
            ClipboardPayload::Empty
        );
        assert_eq!(
            parse_clipboard_text_payload("https://example.com/one\nhttps://example.com/two"),
            ClipboardPayload::Empty
        );
    }

    #[test]
    fn platform_keybindings_use_expected_modifier() {
        let prefix = if cfg!(target_os = "macos") {
            "cmd-"
        } else {
            "ctrl-"
        };
        assert_eq!(command_palette_keybinding(), format!("{prefix}k"));
        assert_eq!(search_keybinding(), format!("{prefix}f"));
        assert_eq!(paste_keybinding(), format!("{prefix}v"));
        assert_eq!(convert_keybinding(), format!("{prefix}enter"));
        assert_eq!(select_all_keybinding(), format!("{prefix}a"));
    }
}
