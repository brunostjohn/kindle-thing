use std::path::PathBuf;

#[cfg(any(target_os = "macos", target_os = "windows"))]
use super::clean_path;
use super::file_url_to_path;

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
        use std::{fs, os::windows::process::CommandExt, process::Command};
        use uuid::Uuid;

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
        use std::process::Command;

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
