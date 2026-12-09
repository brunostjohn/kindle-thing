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
