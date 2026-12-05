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

#[cfg(target_os = "macos")]
mod macos_picker {
    use super::{FolderFilterKind, path_matches_allowed_suffixes, validate_folder_selection};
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
                PickerFilter::Files(suffixes) => {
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
            let PickerFilter::Folder(kind) = self.ivars().filter else {
                return Ok(());
            };
            let Some(path) = url.to_file_path() else {
                return Err(make_ns_error("Please choose a local folder."));
            };
            validate_folder_selection(&path, kind).map_err(make_ns_error)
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

        let suffixes_guard = match filter {
            PickerFilter::Files(s) => Some(s),
            PickerFilter::Folder(_) => None,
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
                    .filter(|p| match suffixes_guard {
                        Some(s) => path_matches_allowed_suffixes(p, s),
                        None => p.is_dir(),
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
}

#[cfg(target_os = "macos")]
pub use macos_picker::{prompt_for_filtered_files, prompt_for_filtered_folders};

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
}
