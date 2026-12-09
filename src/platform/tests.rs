use super::{
    ipc::{INSTANCE_IPC_FILE, InstanceMessage},
    *,
};
use kt_core::fs_util::{normalize_rel_path, strip_windows_verbatim_str};
use std::{
    fs,
    io::Write,
    net::{Ipv4Addr, TcpStream},
    path::{Path, PathBuf},
};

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
        validate_folder_selection(&comic.join("001.jpg"), FolderFilterKind::ComicFolder).is_err()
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
