use crate::zlibrary::{
    ZlibBook, build_http_client, download_book, login_with_password, search_books,
};
use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use uuid::Uuid;

fn spawn_mock_http_server<F>(handler: F) -> String
where
    F: Fn(&str, &str, &str) -> Vec<u8> + Send + Sync + 'static,
{
    use std::io::{Read as _, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handler = Arc::new(handler);
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let h = Arc::clone(&handler);
            std::thread::spawn(move || {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                while let Ok(n) = stream.read(&mut tmp) {
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let head_str = String::from_utf8_lossy(&buf[..pos]);
                        for line in head_str.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(end) = header_end
                        && buf.len() >= end + content_len
                    {
                        break;
                    }
                }
                let req_str = String::from_utf8_lossy(&buf);
                let first_line = req_str.lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("/");
                let (headers, body) = req_str.split_once("\r\n\r\n").unwrap_or((&req_str, ""));
                let resp = h(path, headers, body);
                let _ = stream.write_all(&resp);
                let _ = stream.flush();
            });
        }
    });
    format!("http://127.0.0.1:{}", addr.port())
}

fn http_json(status: &str, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

#[test]
fn mock_eapi_search_login_daily_limit_and_off_origin_cdn_download() {
    let saw_android_source = Arc::new(AtomicBool::new(false));
    let cdn_leaked_cookie = Arc::new(AtomicBool::new(false));
    let cdn_leaked_cookie_srv = Arc::clone(&cdn_leaked_cookie);

    // Separate CDN host (different port = different origin) to verify cookie stripping.
    let cdn_base = spawn_mock_http_server(move |_path, headers, _body| {
        let h_lower = headers.to_ascii_lowercase();
        if h_lower.contains("remix_userid") || h_lower.contains("remix_userkey") {
            cdn_leaked_cookie_srv.store(true, Ordering::SeqCst);
        }
        let payload = b"PK\x03\x04FAKE-EPUB-BYTES-1234567890";
        let mut resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/epub+zip\r\nContent-Disposition: attachment; filename=\"Dune (z-library.sk).epub\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            payload.len()
        )
        .into_bytes();
        resp.extend_from_slice(payload);
        resp
    });

    let saw_android_srv = Arc::clone(&saw_android_source);
    let cdn_for_origin = cdn_base.clone();
    let origin_base = spawn_mock_http_server(move |path, headers, _body| {
        let h_lower = headers.to_ascii_lowercase();
        if path == "/eapi/book/search" {
            if h_lower.contains("source: android") {
                saw_android_srv.store(true, Ordering::SeqCst);
            }
            return http_json(
                "200 OK",
                r#"{"success":1,"books":[{"id":42,"hash":"ab12","title":"Dune","author":"Frank Herbert","extension":"epub","filesize":12345,"dl":"/dl/42"}],"pagination":{"current":1,"total_pages":1,"total_items":1}}"#,
            );
        }
        if path == "/eapi/user/login" {
            return http_json("200 OK", r#"{"success":0,"error":"Authorization failed"}"#);
        }
        if path == "/rpc.php" {
            return http_json(
                "200 OK",
                r#"{"response":{"user_id":9001,"user_key":"supersecret","email":"reader@example.com","name":"Reader","validationError":false}}"#,
            );
        }
        if path == "/eapi/user/profile" {
            return http_json(
                "200 OK",
                r#"{"success":1,"user":{"email":"reader@example.com","name":"Reader","downloads_today":3,"downloads_limit":10}}"#,
            );
        }
        if path == "/eapi/book/42/ab12/file" {
            if !h_lower.contains("remix-userid: 9001") {
                return http_json("200 OK", r#"{"success":0,"error":"Please login"}"#);
            }
            return http_json(
                "200 OK",
                r#"{"success":1,"file":{"downloadLink":"/dl/redirect-42"}}"#,
            );
        }
        if path == "/dl/redirect-42" {
            return format!(
                "HTTP/1.1 302 Found\r\nLocation: {cdn_for_origin}/files/dune.epub\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .into_bytes();
        }
        if path == "/dl/42" {
            let html = "<html><body>Please sign in to download this book</body></html>";
            return format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
                html.len()
            )
            .into_bytes();
        }
        if path == "/eapi/book/99/lim9/file" {
            return http_json(
                "200 OK",
                r#"{"success":0,"error":"Daily limit reached (10/10)"}"#,
            );
        }
        http_json("404 Not Found", r#"{"success":0,"error":"Not found"}"#)
    });

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let client = build_http_client(10).unwrap();

    rt.block_on(async {
        // 1. Unauthenticated search verifies `source: android` header and result parsing.
        let page = search_books(&client, &origin_base, None, "Dune", 1, 10, &[], &[])
            .await
            .unwrap();
        assert!(saw_android_source.load(Ordering::SeqCst));
        assert_eq!(page.books.len(), 1);
        let book = page.books[0].clone();
        assert_eq!(book.title, "Dune");

        // 2. Unauthenticated download returns AuthRequired cleanly.
        let dest = std::env::temp_dir().join(format!("kt-zlib-dl-{}", Uuid::new_v4()));
        let cancel = AtomicBool::new(false);
        let unauth_err = download_book(
            &client,
            &origin_base,
            None,
            &book,
            &dest,
            &cancel,
            |_, _, _| {},
        )
        .await
        .unwrap_err();
        assert!(unauth_err.is_auth_required());

        // 3. Login falls back to /rpc.php when /eapi/user/login fails, then loads profile quota.
        let session = login_with_password(&client, &origin_base, "reader@example.com", "pw123")
            .await
            .unwrap();
        assert_eq!(session.user_id, "9001");
        assert_eq!(session.user_key, "supersecret");
        assert_eq!(session.daily_used, Some(3));
        assert_eq!(session.daily_limit, Some(10));

        // 4. Authenticated download follows redirect to CDN without leaking credentials.
        let downloaded = download_book(
            &client,
            &origin_base,
            Some(&session),
            &book,
            &dest,
            &cancel,
            |_, _, _| {},
        )
        .await
        .unwrap();
        assert!(
            !cdn_leaked_cookie.load(Ordering::SeqCst),
            "Z-Library session cookies must NEVER be forwarded to an off-origin CDN!"
        );
        assert_eq!(
            downloaded.file_name().and_then(|n| n.to_str()),
            Some("Dune.epub")
        );
        assert_eq!(
            fs::read(&downloaded).unwrap(),
            b"PK\x03\x04FAKE-EPUB-BYTES-1234567890"
        );

        // 5. Daily limit error returns DailyLimitReached cleanly.
        let limited_book = ZlibBook {
            id: "99".into(),
            hash: "lim9".into(),
            title: "Limit Test".into(),
            extension: "epub".into(),
            ..Default::default()
        };
        let limit_err = download_book(
            &client,
            &origin_base,
            Some(&session),
            &limited_book,
            &dest,
            &cancel,
            |_, _, _| {},
        )
        .await
        .unwrap_err();
        assert!(limit_err.is_daily_limit());

        let _ = fs::remove_dir_all(&dest);
    });
}
