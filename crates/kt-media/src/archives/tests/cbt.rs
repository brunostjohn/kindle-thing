use super::append_tar_file;
use crate::archives::*;
use std::{
    cmp::Ordering,
    fs::{self, File},
    io::Write,
};

#[test]
fn cbt_tar_reader_lists_sorts_reads_and_extracts_comic_info() {
    let dir = std::env::temp_dir().join(format!("kindle-thing-cbt-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let cbt_path = dir.join("sample.cbt");

    let mut tar = Vec::new();
    append_tar_file(&mut tar, "ch1/page10.jpg", b"IMG10");
    append_tar_file(&mut tar, "ch1/page2.jpg", b"IMG2");
    append_tar_file(&mut tar, "__MACOSX/._page1.jpg", b"JUNK");
    append_tar_file(
        &mut tar,
        "ComicInfo.xml",
        b"<ComicInfo><Manga>Yes</Manga><Publisher>TestPub</Publisher></ComicInfo>",
    );
    tar.resize(tar.len() + 1024, 0);
    let mut f = File::create(&cbt_path).unwrap();
    f.write_all(&tar).unwrap();

    assert_eq!(
        detect_comic_archive_kind(&cbt_path),
        Some(ComicArchiveKind::Cbt)
    );
    let entries = list_cbt_image_entries(&cbt_path).unwrap();
    assert_eq!(entries, vec!["ch1/page2.jpg", "ch1/page10.jpg"]);
    assert_eq!(read_cbt_entry(&cbt_path, "ch1/page2.jpg").unwrap(), b"IMG2");
    assert_eq!(
        read_cbt_entry(&cbt_path, "ch1/page10.jpg").unwrap(),
        b"IMG10"
    );
    let xml = read_cbt_comic_info(&cbt_path).unwrap();
    assert!(xml.contains("<Publisher>TestPub</Publisher>"));

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn cbt_handles_gnu_longlink_paths_rejects_traversal_and_empty_archives() {
    let dir = std::env::temp_dir().join(format!("kindle-thing-cbt-edge-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let cbt_path = dir.join("long.cbt");

    let long_name = "very_long_series_folder_name_0123456789/sub_chapter_directory_0123456789/even_deeper_folder_0123456789/page_001.jpg".to_string();
    assert!(long_name.len() > 100);

    // Emit a GNU LongLink ('L') header followed by the file header, plus a traversal & non-image entry
    let mut tar = Vec::new();
    {
        let mut l_hdr = [0u8; 512];
        l_hdr[..13].copy_from_slice(b"././@LongLink");
        l_hdr[100..107].copy_from_slice(b"0000644");
        let mut long_bytes = long_name.as_bytes().to_vec();
        long_bytes.push(0);
        let sz = format!("{:011o}", long_bytes.len());
        l_hdr[124..135].copy_from_slice(sz.as_bytes());
        l_hdr[136..147].copy_from_slice(b"00000000000");
        l_hdr[148..156].fill(b' ');
        l_hdr[156] = b'L';
        l_hdr[257..263].copy_from_slice(b"ustar\0");
        l_hdr[263..265].copy_from_slice(b"00");
        let cksum: u32 = l_hdr.iter().map(|&b| b as u32).sum();
        l_hdr[148..156].copy_from_slice(format!("{cksum:06o}\0 ").as_bytes());
        tar.extend_from_slice(&l_hdr);
        tar.extend_from_slice(&long_bytes);
        let pad = (512 - (long_bytes.len() % 512)) % 512;
        tar.resize(tar.len() + pad, 0);
    }
    append_tar_file(&mut tar, "truncated_placeholder.jpg", b"LONG_IMG");
    append_tar_file(&mut tar, "../../escape.jpg", b"EVIL");
    append_tar_file(&mut tar, "notes.txt", b"not an image");
    tar.resize(tar.len() + 1024, 0);
    fs::write(&cbt_path, &tar).unwrap();

    let entries = list_cbt_image_entries(&cbt_path).unwrap();
    assert_eq!(entries, vec![long_name.clone()]);
    assert_eq!(read_cbt_entry(&cbt_path, &long_name).unwrap(), b"LONG_IMG");

    // Empty tar with no images must fail cleanly
    let empty_cbt = dir.join("empty.cbt");
    fs::write(&empty_cbt, vec![0u8; 1024]).unwrap();
    assert!(list_cbt_image_entries(&empty_cbt).is_err());

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn natural_cmp_path_and_cbt_index_match_direct_readers() {
    let mut paths = vec![
        "ch2\\page10.jpg",
        "ch10/page1.jpg",
        "ch2/page2.jpg",
        "ch2/page02.jpg",
        "ch1/page1.jpg",
    ];
    paths.sort_by(|a, b| natural_cmp_path(a, b));
    assert_eq!(
        paths,
        vec![
            "ch1/page1.jpg",
            "ch2/page2.jpg",
            "ch2/page02.jpg",
            "ch2\\page10.jpg",
            "ch10/page1.jpg",
        ]
    );
    assert_eq!(
        natural_cmp_path("vol1\\001.jpg", "vol1/001.jpg"),
        Ordering::Equal
    );

    // Verify CbtArchiveIndex matches list_cbt_image_entries, read_cbt_entry, and read_cbt_comic_info.
    let dir = std::env::temp_dir().join(format!("kindle-cbt-idx-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let cbt_path = dir.join("indexed.cbt");
    let p1 = b"\xFF\xD8\xFF\xE0page1".to_vec();
    let p2 = b"\xFF\xD8\xFF\xE0page2".to_vec();
    let xml = b"<ComicInfo><Title>Index Test</Title></ComicInfo>".to_vec();
    {
        let mut tar_bytes = Vec::new();
        let push_entry = |out: &mut Vec<u8>, name: &str, data: &[u8]| {
            let mut hdr = [0u8; 512];
            hdr[..name.len()].copy_from_slice(name.as_bytes());
            let size_oct = format!("{:011o}\0", data.len());
            hdr[124..136].copy_from_slice(size_oct.as_bytes());
            hdr[156] = b'0';
            hdr[257..263].copy_from_slice(b"ustar\0");
            hdr[148..156].fill(b' ');
            let csum: u32 = hdr.iter().map(|&b| b as u32).sum();
            let csum_str = format!("{csum:06o}\0 ");
            hdr[148..156].copy_from_slice(csum_str.as_bytes());
            out.extend_from_slice(&hdr);
            out.extend_from_slice(data);
            let pad = (512 - (data.len() % 512)) % 512;
            out.resize(out.len() + pad, 0);
        };
        push_entry(&mut tar_bytes, "vol1/10.jpg", &p2);
        push_entry(&mut tar_bytes, "vol1/2.jpg", &p1);
        push_entry(&mut tar_bytes, "ComicInfo.xml", &xml);
        tar_bytes.resize(tar_bytes.len() + 1024, 0);
        fs::write(&cbt_path, tar_bytes).unwrap();
    }

    let index = CbtArchiveIndex::open(&cbt_path).unwrap();
    let mut file = File::open(&cbt_path).unwrap();
    let indexed_entries = index.image_entries().unwrap();
    assert_eq!(indexed_entries, list_cbt_image_entries(&cbt_path).unwrap());
    for name in &indexed_entries {
        assert_eq!(
            index.read_entry_with_file(&mut file, name).unwrap(),
            read_cbt_entry(&cbt_path, name).unwrap()
        );
    }
    assert_eq!(
        index.read_comic_info_with_file(&mut file),
        read_cbt_comic_info(&cbt_path)
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn gif_comic_archive_pages_are_recognized_and_indexed() {
    let dir = std::env::temp_dir().join(format!("kindle-gif-cbt-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let cbt = dir.join("mixed.cbt");
    {
        let mut tar_bytes = Vec::new();
        let push_entry = |out: &mut Vec<u8>, name: &str, data: &[u8]| {
            let mut hdr = [0u8; 512];
            hdr[..name.len()].copy_from_slice(name.as_bytes());
            let size_oct = format!("{:011o}\0", data.len());
            hdr[124..136].copy_from_slice(size_oct.as_bytes());
            hdr[156] = b'0';
            hdr[257..263].copy_from_slice(b"ustar\0");
            hdr[148..156].fill(b' ');
            let csum: u32 = hdr.iter().map(|&b| b as u32).sum();
            let csum_str = format!("{csum:06o}\0 ");
            hdr[148..156].copy_from_slice(csum_str.as_bytes());
            out.extend_from_slice(&hdr);
            out.extend_from_slice(data);
            let pad = (512 - (data.len() % 512)) % 512;
            out.resize(out.len() + pad, 0);
        };
        push_entry(&mut tar_bytes, "01.jpg", &[0xFF, 0xD8, 0xFF, 0xD9]);
        push_entry(
            &mut tar_bytes,
            "02.gif",
            b"GIF89a\x01\x00\x01\x00\x00\x00\x00;",
        );
        tar_bytes.resize(tar_bytes.len() + 1024, 0);
        fs::write(&cbt, tar_bytes).unwrap();
    }
    let idx = CbtArchiveIndex::open(&cbt).unwrap();
    let entries = idx.image_entries().unwrap();
    assert_eq!(entries, vec!["01.jpg", "02.gif"]);
    let _ = fs::remove_dir_all(dir);
}
