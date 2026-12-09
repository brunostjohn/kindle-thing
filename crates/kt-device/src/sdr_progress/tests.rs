use super::*;

fn build_kindle_520_yjf(fpr_pos: &str, lpr_pos: &str, lpr_epoch_ms: Option<i64>) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[
        0x00, 0x00, 0x00, 0x00, 0x00, 0x1A, 0xB1, 0x26, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x05,
    ]);
    out.extend_from_slice(&[0xFE, 0x00, 0x00, 0x0B]);
    out.extend_from_slice(b"timer.model");
    out.extend_from_slice(&[0x01, 0x00, 0x00, 0x00, 0x00, 0xFF]);

    out.extend_from_slice(&[0xFE, 0x00, 0x00, 0x03]);
    out.extend_from_slice(b"fpr");
    out.extend_from_slice(&[0x03, 0x00]);
    out.extend_from_slice(&(fpr_pos.len() as u16).to_be_bytes());
    out.extend_from_slice(fpr_pos.as_bytes());
    out.push(0x02);
    out.extend_from_slice(&(-1i64).to_be_bytes());
    out.push(0x02);
    out.extend_from_slice(&(-1i64).to_be_bytes());
    out.extend_from_slice(&[0x03, 0x01, 0x03, 0x01, 0xFF]);

    out.extend_from_slice(&[0xFE, 0x00, 0x00, 0x03]);
    out.extend_from_slice(b"lpr");
    out.extend_from_slice(&[0x07, 0x02, 0x03, 0x00]);
    out.extend_from_slice(&(lpr_pos.len() as u16).to_be_bytes());
    out.extend_from_slice(lpr_pos.as_bytes());
    if let Some(ts) = lpr_epoch_ms {
        out.push(0x02);
        out.extend_from_slice(&ts.to_be_bytes());
    }
    out.push(0xFF);

    out
}

#[test]
fn sidecar_filename_matching_and_priority() {
    assert!(is_progress_sidecar_filename("Dune.yjf"));
    assert!(is_progress_sidecar_filename("Dune.mbp1"));
    assert!(is_progress_sidecar_filename("Dune.mbpV2"));
    assert!(is_progress_sidecar_filename("Dune.pdr"));
    assert!(is_progress_sidecar_filename("Dune.mbs"));
    assert!(is_progress_sidecar_filename("Dune.mbp"));
    assert!(is_progress_sidecar_filename("Dune.azw3r"));
    assert!(is_progress_sidecar_filename("Dune.azw3f"));
    assert!(!is_progress_sidecar_filename("Dune.apnx"));
    assert!(!is_progress_sidecar_filename("._Dune.yjf"));
    assert!(!is_progress_sidecar_filename(".yjf"));
    assert!(!is_progress_sidecar_filename("XRAY.entities.asc"));

    assert!(progress_sidecar_priority("a.yjf") > progress_sidecar_priority("a.mbp1"));
    assert!(progress_sidecar_priority("a.yjf") > progress_sidecar_priority("a.mbpV2"));
    assert!(progress_sidecar_priority("a.mbp1") > progress_sidecar_priority("a.pdr"));
    assert!(progress_sidecar_priority("a.mbpV2") > progress_sidecar_priority("a.pdr"));
    assert!(progress_sidecar_priority("a.pdr") > progress_sidecar_priority("a.mbs"));
    assert!(progress_sidecar_priority("a.mbs") > progress_sidecar_priority("a.mbp"));
    assert!(progress_sidecar_priority("a.mbp") > progress_sidecar_priority("a.azw3r"));
    assert_eq!(progress_sidecar_priority("notes.txt"), 0);
}

#[test]
fn parses_real_kindle_520_yjf_initial_page_turn_and_finished() {
    let initial = build_kindle_520_yjf("AX0DAAAAAAAA:0", "AX0DAAAAAAAA:0", None);
    let p0 = parse_sdr_progress("Book.yjf", &initial, Some(5)).expect("parse initial yjf");
    assert_eq!(p0.percent, Some(0));
    assert!(p0.has_opened);
    assert!(!p0.is_finished);
    assert_eq!(p0.lpr_position, Some(0));
    assert_eq!(p0.last_read_epoch_ms, None);

    let exact_hexdump: Vec<u8> = vec![
        0x00, 0x00, 0x00, 0x00, 0x00, 0x1A, 0xB1, 0x26, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x05, 0xFE, 0x00, 0x00, 0x0B, b't', b'i', b'm', b'e',
        b'r', b'.', b'm', b'o', b'd', b'e', b'l', 0xFF, 0xFE, 0x00, 0x00, 0x03, 0x66, 0x70, 0x72,
        0x03, 0x00, 0x00, 0x0E, 0x41, 0x57, 0x34, 0x44, 0x41, 0x41, 0x41, 0x41, 0x41, 0x41, 0x41,
        0x41, 0x3A, 0x31, 0x02, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x02, 0xFF, 0xFF,
        0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x03, 0x01, 0x03, 0x01, 0xFF, 0xFE, 0x00, 0x00, 0x03,
        0x6C, 0x70, 0x72, 0x07, 0x02, 0x03, 0x00, 0x00, 0x0E, 0x41, 0x57, 0x34, 0x44, 0x41, 0x41,
        0x41, 0x41, 0x41, 0x41, 0x41, 0x41, 0x3A, 0x31, 0x02, 0x00, 0x00, 0x01, 0xA2, 0x55, 0xB2,
        0x11, 0x4B, 0xFF,
    ];
    let p1 = parse_sdr_progress("Book.yjf", &exact_hexdump, Some(5)).expect("parse page 1 yjf");
    assert_eq!(p1.percent, Some(20));
    assert!(p1.has_opened);
    assert!(!p1.is_finished);
    assert_eq!(p1.lpr_position, Some(1));
    assert_eq!(p1.last_read_epoch_ms, Some(1_796_734_062_923));

    let with_ts = build_kindle_520_yjf("AW4DAAAAAAAA:1", "AW4DAAAAAAAA:1", Some(1_796_734_095_691));
    let p_ts = parse_sdr_progress("Book.yjf", &with_ts, Some(5)).expect("parse ts yjf");
    assert_eq!(p_ts.percent, Some(20));
    assert_eq!(p_ts.last_read_epoch_ms, Some(1_796_734_095_691));

    let finished =
        build_kindle_520_yjf("AW4DAAAAAAAA:5", "AW4DAAAAAAAA:5", Some(1_796_734_095_691));
    let pf = parse_sdr_progress("Book.yjf", &finished, Some(5)).expect("parse finished yjf");
    assert_eq!(pf.percent, Some(100));
    assert!(pf.has_opened);
    assert!(pf.is_finished);
    assert_eq!(pf.lpr_position, Some(5));

    let flipped_back =
        build_kindle_520_yjf("AW4DAAAAAAAA:5", "AW4DAAAAAAAA:1", Some(1_796_734_095_691));
    let pb =
        parse_sdr_progress("Book.yjf", &flipped_back, Some(5)).expect("parse flipped-back yjf");
    assert_eq!(pb.lpr_position, Some(1));
    assert_eq!(pb.percent, Some(20));
    assert!(pb.is_finished);
    assert!(pb.has_opened);
}

#[test]
fn parses_mobi_mbp1_and_pdf_pdr_krds_records() {
    let mut mbp1 = vec![0x00, 0x00, 0x00, 0x00, 0x00, 0x1A, 0xB1, 0x26, 0x02];
    mbp1.extend_from_slice(&[0xFE, 0x00, 0x00, 0x03, b'l', b'p', b'r']);
    mbp1.extend_from_slice(&[0x07, 0x02, 0x01]);
    mbp1.extend_from_slice(&250_000i32.to_be_bytes());
    mbp1.push(0x02);
    mbp1.extend_from_slice(&1_750_000_000_000i64.to_be_bytes());
    mbp1.push(0xFF);

    let mobi_prog =
        parse_sdr_progress("Novel.mbp1", &mbp1, Some(500_000)).expect("parse mbp1 progress");
    assert_eq!(mobi_prog.lpr_position, Some(250_000));
    assert_eq!(mobi_prog.percent, Some(50));
    assert!(mobi_prog.has_opened);
    assert!(!mobi_prog.is_finished);
    assert_eq!(mobi_prog.last_read_epoch_ms, Some(1_750_000_000_000));

    let mut pdr = vec![0x00, 0x00, 0x00, 0x00, 0x00, 0x1A, 0xB1, 0x26, 0x02];
    pdr.extend_from_slice(&[0xFE, 0x00, 0x00, 0x03, b'l', b'p', b'r']);
    pdr.extend_from_slice(&[0x07, 0x02, 0x03, 0x00, 0x00, 0x04, b'p', b':', b'4', b'9']);
    pdr.push(0x02);
    pdr.extend_from_slice(&1_760_000_000_000i64.to_be_bytes());
    pdr.push(0xFF);

    let pdf_prog = parse_sdr_progress("Paper.pdr", &pdr, Some(50)).expect("parse pdr progress");
    assert_eq!(pdf_prog.lpr_position, Some(49));
    assert_eq!(pdf_prog.percent, Some(98));
    assert!(pdf_prog.has_opened);
    assert!(pdf_prog.is_finished);
    assert_eq!(pdf_prog.last_read_epoch_ms, Some(1_760_000_000_000));
}

#[test]
fn parses_legacy_mbp_json_and_rejects_corrupt_inputs() {
    let mut pdb = vec![0u8; 86];
    pdb[60..64].copy_from_slice(b"BPDB");
    pdb[64..68].copy_from_slice(b"MOBI");
    pdb[76..78].copy_from_slice(&1u16.to_be_bytes());
    pdb[78..82].copy_from_slice(&86u32.to_be_bytes());
    let mut data_rec = vec![0u8; 0x44];
    data_rec[0..4].copy_from_slice(b"DATA");
    data_rec[4..8].copy_from_slice(&0x44u32.to_be_bytes());
    data_rec[0x20..0x24].copy_from_slice(&1_700_000_000u32.to_be_bytes());
    data_rec[0x24..0x28].copy_from_slice(&12_000u32.to_be_bytes());
    pdb.extend_from_slice(&data_rec);

    let legacy =
        parse_sdr_progress("Old.mbp", &pdb, Some(40_000)).expect("parse legacy palmdb mbp");
    assert_eq!(legacy.lpr_position, Some(12_000));
    assert_eq!(legacy.percent, Some(30));
    assert_eq!(legacy.last_read_epoch_ms, Some(1_700_000_000_000));

    let json = br#"{"lpr":"AW4DAAAAAAAA:4","total_units":10,"last_read_epoch_ms":1796734095691}"#;
    let parsed_json = parse_sdr_progress("Book.yjf", json, None).expect("parse json sidecar");
    assert_eq!(parsed_json.lpr_position, Some(4));
    assert_eq!(parsed_json.percent, Some(40));
    assert_eq!(parsed_json.last_read_epoch_ms, Some(1_796_734_095_691));

    assert_eq!(parse_sdr_progress("Empty.yjf", &[], Some(10)), None);
    assert_eq!(
        parse_sdr_progress("Garbage.yjf", &[0x01, 0x02, 0x03, 0x04], Some(10)),
        None
    );
    let trunc = [
        0x00, 0x00, 0x00, 0x00, 0x00, 0x1A, 0xB1, 0x26, 0xFE, 0x00, 0x00, 0x03, b'l', b'p', b'r',
        0x03, 0x00, 0xFF, 0xFF,
    ];
    assert_eq!(parse_sdr_progress("Trunc.yjf", &trunc, Some(10)), None);
}

#[test]
fn parses_real_kindle_5203_yjf_lpr_with_tag_0x07_and_timestamp() {
    // Exact byte layout emitted by stock Kindle 5.20.3 firmware for a KFX comic after flipping
    // to PID 17 of 588 (KRDS header + `fpr` + `lpr` with 0x07 0x02 tag + base64:PID + epoch ms).
    let yjf: &[u8] = &[
        0x00, 0x00, 0x00, 0x00, 0x00, 0x1A, 0xB1, 0x26, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x02, // fpr
        0xFE, 0x00, 0x00, 0x03, b'f', b'p', b'r', 0x03, 0x00, 0x00, 0x0F, b'A', b'f', b'k', b'D',
        b'A', b'A', b'A', b'A', b'A', b'A', b'A', b'A', b':', b'1', b'7', 0x02, 0xFF, 0xFF, 0xFF,
        0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, // lpr
        0xFE, 0x00, 0x00, 0x03, b'l', b'p', b'r', 0x07, 0x02, 0x03, 0x00, 0x00, 0x0F, b'A', b'f',
        b'k', b'D', b'A', b'A', b'A', b'A', b'A', b'A', b'A', b'A', b':', b'1', b'7', 0x02, 0x00,
        0x00, 0x01, 0xA2, 0x56, 0x03, 0xD8, 0xF5, 0xFF,
    ];
    let parsed = parse_sdr_progress("Sample.yjf", yjf, Some(588)).expect("parse 5.20.3 yjf");
    assert_eq!(parsed.lpr_position, Some(17));
    assert_eq!(parsed.percent, Some(3));
    assert!(parsed.has_opened);
    assert!(!parsed.is_finished);
    assert_eq!(parsed.last_read_epoch_ms, Some(0x0000_01A2_5603_D8F5));
}
