use super::*;
use std::io::{Read, Write};
use std::net::TcpListener;

fn make_remote(
    filename: &str,
    title: &str,
    author: &str,
    asin: Option<&str>,
    cde: &str,
) -> RemoteBookEntry {
    RemoteBookEntry {
        filename: filename.to_owned(),
        relative_path: filename.to_owned(),
        documents_path: format!("Kindle Thing/{filename}"),
        in_kindle_thing: true,
        title: title.to_owned(),
        author: author.to_owned(),
        format: "KFX".to_owned(),
        asin: asin.map(str::to_owned),
        cde_content_type: cde.to_owned(),
        ..Default::default()
    }
}

fn spawn_mock_ol_server(routes: Vec<(String, String)>) -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        listener
            .set_nonblocking(false)
            .expect("blocking mock listener");
        for _ in 0..routes.len().max(1) * 4 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(500)));
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let path = req
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");
            if path == "/__shutdown" {
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
                break;
            }
            let body = routes
                .iter()
                .find(|(needle, _)| path.contains(needle.as_str()))
                .map(|(_, b)| b.as_str())
                .unwrap_or(r#"{"docs":[],"entries":[]}"#);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    (format!("http://{addr}"), handle)
}

#[test]
fn offline_pdoc_upgrade_uses_embedded_b_asin_and_local_hints_with_volume_guard() {
    let mut pdoc_with_b = make_remote(
        "Dune.kfx",
        "Dune",
        "Frank Herbert",
        Some("B00B7NPRY8"),
        "PDOC",
    );
    pdoc_with_b.is_finished = true;

    let already_ebok = make_remote(
        "Foundation.kfx",
        "Foundation",
        "Isaac Asimov",
        Some("B000FC1PWQ"),
        "EBOK",
    );

    let mut vol1 = make_remote(
        "Death-Note-01.kfx",
        "Death Note, Vol. 01: Boredom",
        "Ohba, Tsugumi",
        Some("X29CAADMF8H0CZO0NF1PI9QERM58XQIL"),
        "PDOC",
    );
    vol1.series = "Death Note".into();
    vol1.series_index = "1".into();

    let mut vol2 = make_remote(
        "Death-Note-02.kfx",
        "Death Note, Vol. 02: Confluence",
        "Ohba, Tsugumi",
        Some("CEUO9IKLML8I4G65ALKE9VACRASMVZ33"),
        "PDOC",
    );
    vol2.series = "Death Note".into();
    vol2.series_index = "2".into();

    // Only Vol. 1 exists in Calibre — Vol. 2 MUST NOT steal Vol. 1's ASIN!
    let hints = vec![PdocLocalHint {
        title: "Death Note, Vol. 1".into(),
        author: "Tsugumi Ohba".into(),
        series: "Death Note".into(),
        series_index: "1".into(),
        asin: "B00F3HF11A".into(),
        isbn: String::new(),
        publisher: "VIZ Media".into(),
        source_label: "Calibre Library".into(),
    }];

    let plan = build_pdoc_upgrade_plan_with_base(
        &[pdoc_with_b, already_ebok, vol1, vol2],
        None,
        &hints,
        None,
        None,
        |_, _, _| {},
    );

    assert_eq!(plan.skipped_already_ebok, 1);
    assert_eq!(plan.items.len(), 3);

    let dune = plan
        .items
        .iter()
        .find(|i| i.filename == "Dune.kfx")
        .unwrap();
    assert_eq!(dune.confidence, PdocMatchConfidence::Exact);
    assert_eq!(dune.proposed_asin.as_deref(), Some("B00B7NPRY8"));
    assert_eq!(dune.source, "Embedded in KFX");
    assert!(dune.enabled);

    let dn1 = plan
        .items
        .iter()
        .find(|i| i.filename == "Death-Note-01.kfx")
        .unwrap();
    assert_eq!(dn1.confidence, PdocMatchConfidence::Exact);
    assert_eq!(dn1.proposed_asin.as_deref(), Some("B00F3HF11A"));
    assert_eq!(dn1.source, "Calibre Library");
    assert!(dn1.enabled);

    let dn2 = plan
        .items
        .iter()
        .find(|i| i.filename == "Death-Note-02.kfx")
        .unwrap();
    assert_eq!(dn2.confidence, PdocMatchConfidence::NoMatch);
    assert_eq!(dn2.proposed_asin, None);
    assert!(!dn2.enabled);
}

#[test]
fn online_match_detects_collisions_active_progress_and_manual_overrides() {
    let (base_url, handle) = spawn_mock_ol_server(vec![
        (
            "title=Project+Hail+Mary".into(),
            r#"{"docs":[{"key":"/works/OL1W","title":"Project Hail Mary","author_name":["Andy Weir"],"isbn":["9780593135204"],"id_amazon":["B08FHBV4ZX"]}]}"#.into(),
        ),
        (
            "/works/OL1W/editions.json".into(),
            r#"{"entries":[{"physical_format":"Kindle Edition","publishers":["Ballantine Books"],"identifiers":{"amazon":["B08FHBV4ZX"]}}]}"#.into(),
        ),
        (
            "title=Berserk".into(),
            r#"{"docs":[{"key":"/works/OL2W","title":"Berserk Vol. 1","author_name":["Kentaro Miura"],"id_amazon":["B073ZJV2VG"]}]}"#.into(),
        ),
        (
            "/works/OL2W/editions.json".into(),
            r#"{"entries":[{"physical_format":"Kindle Edition","publishers":["Dark Horse"],"identifiers":{"amazon":["B073ZJV2VG"]}}]}"#.into(),
        ),
    ]);

    // 1. Mid-read novel (45%) -> High match, but unchecked by default with progress warning!
    let mut phm = make_remote(
        "Project Hail Mary.kfx",
        "Project Hail Mary",
        "Weir, Andy",
        None,
        "PDOC",
    );
    phm.has_opened = true;
    phm.reading_progress_pct = Some(45);

    // 2. Two PDOC copies that accidentally collide on the same ASIN -> BOTH downgraded to NeedsReview!
    let b1 = make_remote(
        "Berserk Vol. 1 (copy A).kfx",
        "Berserk Vol. 1",
        "Kentaro Miura",
        None,
        "PDOC",
    );
    let b2 = make_remote(
        "Berserk Vol. 1 (copy B).kfx",
        "Berserk Vol. 1",
        "Kentaro Miura",
        None,
        "PDOC",
    );

    let mut plan = build_pdoc_upgrade_plan_with_base(
        &[phm, b1, b2],
        None,
        &[],
        Some(&base_url),
        None,
        |_, _, _| {},
    );
    let _ = ureq::get(&format!("{base_url}/__shutdown")).call();
    let _ = handle.join();

    let phm_item = plan
        .items
        .iter()
        .find(|i| i.filename == "Project Hail Mary.kfx")
        .unwrap();
    assert_eq!(phm_item.confidence, PdocMatchConfidence::High);
    assert_eq!(phm_item.proposed_asin.as_deref(), Some("B08FHBV4ZX"));
    assert!(
        !phm_item.enabled,
        "mid-read book must require explicit opt-in"
    );
    assert!(
        phm_item
            .warning
            .as_deref()
            .is_some_and(|w| w.contains("45%"))
    );

    let b1_idx = plan
        .items
        .iter()
        .position(|i| i.filename == "Berserk Vol. 1 (copy A).kfx")
        .unwrap();
    let b2_idx = plan
        .items
        .iter()
        .position(|i| i.filename == "Berserk Vol. 1 (copy B).kfx")
        .unwrap();
    assert_eq!(
        plan.items[b1_idx].confidence,
        PdocMatchConfidence::NeedsReview
    );
    assert_eq!(
        plan.items[b2_idx].confidence,
        PdocMatchConfidence::NeedsReview
    );
    assert!(!plan.items[b1_idx].enabled);
    assert!(!plan.items[b2_idx].enabled);
    assert!(
        plan.items[b1_idx]
            .warning
            .as_deref()
            .is_some_and(|w| w.contains("Same ASIN"))
    );

    // Manually override copy B with a distinct Amazon URL -> clears collision on BOTH!
    apply_manual_asin_override(
        &mut plan,
        b2_idx,
        "https://www.amazon.com/dp/B073ZKH123/ref=sr_1_1",
    );
    assert_eq!(
        plan.items[b2_idx].proposed_asin.as_deref(),
        Some("B073ZKH123")
    );
    assert_eq!(plan.items[b2_idx].confidence, PdocMatchConfidence::Manual);
    assert!(plan.items[b2_idx].enabled);
    assert!(plan.items[b1_idx].warning.is_none());

    let patches = collect_selected_pdoc_patches(&plan);
    assert_eq!(patches.len(), 1);
    assert_eq!(patches[0].1.asin.as_deref(), Some("B073ZKH123"));
    assert!(patches[0].1.title.is_none(), "must preserve existing title");
    assert!(
        patches[0].1.author.is_none(),
        "must preserve existing author by default"
    );
}

#[test]
fn mtp_cover_guard_blocks_placeholder_asin_and_falls_back_to_goodreads_live_cover() {
    use kt_metadata::AsinLookupEndpoints;

    // 1. Open Library returns a dead/placeholder ASIN for Vol. 1 and nothing for Vol. 34
    let (ol_base, ol_h) = spawn_mock_ol_server(vec![
        (
            "title=Blue+Exorcist".into(),
            r#"{"docs":[{"key":"/works/OL34W","title":"Blue Exorcist, Vol. 34","author_name":["Kazue Kato"],"id_amazon":["B0HNMDFFGN"]}]}"#.into(),
        ),
        (
            "/works/OL34W/editions.json".into(),
            r#"{"entries":[{"physical_format":"Kindle Edition","publishers":["Shueisha"],"identifiers":{"amazon":["B0HNMDFFGN"]}}]}"#.into(),
        ),
    ]);

    // 2. Goodreads returns a live English ASIN for "How to Win Friends" and nothing for Vol. 34
    let gr_payload = r#"[{"__typename":"Book","titleComplete":"How to Win Friends and Influence People","primaryContributorEdge":{"node":{"name":"Dale Carnegie"}},"links":{"primaryAffiliateLink":{"url":"https://www.amazon.com/gp/product/B003WEAI4E"}},"stats":{"ratingsCount":500000}}]"#;
    let gr_html = format!(
        "<html><script>self.__next_f.push([1,{}])</script></html>",
        serde_json::to_string(gr_payload).unwrap()
    );
    let gr_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let gr_addr = gr_listener.local_addr().unwrap();
    let gr_h = std::thread::spawn(move || {
        for _ in 0..8 {
            let Ok((mut s, _)) = gr_listener.accept() else {
                break;
            };
            let mut req = [0u8; 2048];
            let n = s.read(&mut req).unwrap_or(0);
            let line = String::from_utf8_lossy(&req[..n]);
            if line.contains("/__shutdown") {
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
                break;
            }
            let body = if line.contains("Win") {
                gr_html.as_str()
            } else {
                "<html></html>"
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });

    // 3. Amazon cover CDN mock: B003WEAI4E returns real 2 KB JPEG, B0HNMDFFGN returns 43B GIF!
    let mut live_jpg = vec![0xFF, 0xD8, 0xFF, 0xE0];
    live_jpg.resize(2048, 0x42);
    let mut gif43 = b"GIF89a".to_vec();
    gif43.resize(43, 0);
    let cov_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let cov_addr = cov_listener.local_addr().unwrap();
    let cov_h = std::thread::spawn(move || {
        for _ in 0..12 {
            let Ok((mut s, _)) = cov_listener.accept() else {
                break;
            };
            let mut req = [0u8; 2048];
            let n = s.read(&mut req).unwrap_or(0);
            let line = String::from_utf8_lossy(&req[..n]);
            if line.contains("/__shutdown") {
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
                break;
            }
            let (ct, body) = if line.contains("B003WEAI4E") {
                ("image/jpeg", live_jpg.as_slice())
            } else {
                ("image/gif", gif43.as_slice())
            };
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = s.write_all(hdr.as_bytes());
            let _ = s.write_all(body);
        }
    });

    // Synthetic B9KT EBOK must be caught by is_pdoc_kfx_entry!
    let mut fake_ebok = make_remote(
        "HowToWinFriends.kfx",
        "How to Win Friends and Influence People",
        "Dale Carnegie",
        Some("B9KT6F1AAD"),
        "EBOK",
    );
    fake_ebok.language = "en".into();
    assert!(is_pdoc_kfx_entry(&fake_ebok));

    // Unreleased Vol. 34 (JP-only ASIN -> 43B placeholder GIF)
    let mut be34 = make_remote(
        "Blue-Exorcist-34.kfx",
        "Blue Exorcist, Vol. 34",
        "Kazue Kato",
        None,
        "PDOC",
    );
    be34.series = "Blue Exorcist".into();
    be34.series_index = "34".into();

    let gr_base = format!("http://{gr_addr}");
    let cov_base = format!("http://{cov_addr}");
    let endpoints = AsinLookupEndpoints {
        open_library_base: &ol_base,
        goodreads_base: Some(&gr_base),
        amazon_cover_base: Some(&cov_base),
    };

    let plan = build_pdoc_upgrade_plan_with_options(
        &[fake_ebok, be34],
        None,
        &[],
        Some(&endpoints),
        Some(false), // MTP Kindle without system/thumbnails/
        None,
        |_, _, _| {},
    );
    let _ = ureq::get(&format!("{ol_base}/__shutdown")).call();
    let _ = ureq::get(&format!("{gr_base}/__shutdown")).call();
    let _ = ureq::get(&format!("{cov_base}/__shutdown")).call();
    let _ = ol_h.join();
    let _ = gr_h.join();
    let _ = cov_h.join();

    // 1. Synthetic B9KT EBOK resolved via Goodreads with verified live Amazon cover -> auto-enabled!
    let htwf = plan
        .items
        .iter()
        .find(|i| i.filename == "HowToWinFriends.kfx")
        .unwrap();
    assert_eq!(htwf.proposed_asin.as_deref(), Some("B003WEAI4E"));
    assert_eq!(htwf.source, "Goodreads");
    assert_eq!(htwf.cover_verified, Some(true));
    assert_eq!(htwf.confidence, PdocMatchConfidence::High);
    assert!(htwf.enabled);

    // 2. Blue Exorcist Vol. 34 returned 43B placeholder GIF -> MUST NOT auto-select on MTP Kindle!
    let be = plan
        .items
        .iter()
        .find(|i| i.filename == "Blue-Exorcist-34.kfx")
        .unwrap();
    assert_eq!(be.proposed_asin.as_deref(), Some("B0HNMDFFGN"));
    assert_eq!(be.cover_verified, Some(false));
    assert_eq!(be.confidence, PdocMatchConfidence::NeedsReview);
    assert!(
        !be.enabled,
        "placeholder-cover ASIN must NOT be auto-selected on MTP Kindles"
    );
    assert!(
        be.warning
            .as_deref()
            .is_some_and(|w| w.contains("PDOC") && w.contains("blank")),
        "expected MTP blank-cover PDOC recommendation, got {:?}",
        be.warning
    );
}
