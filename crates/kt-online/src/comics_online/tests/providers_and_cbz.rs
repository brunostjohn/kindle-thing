use crate::comics_online::{
    cbz_writer::{ZipPageMsg, ZipWriterCmd, spawn_streaming_cbz_writer},
    mangadex_thumb_256_url,
    providers::{
        parse_madara_chapter_pages_html, parse_mangakatana_chapter_pages_html,
        parse_mangakatana_search_html, parse_webtoons_search_html,
    },
    referer_for_image_url,
    types::API_APP_USER_AGENT,
    user_agent_for_image_url,
};
use std::{
    fs::{self, File},
    sync::{Arc, atomic::AtomicBool},
};
use uuid::Uuid;

#[test]
fn image_referer_maps_all_known_cdns() {
    assert_eq!(
        referer_for_image_url("https://cdn.readdetectiveconan.com/file/mangap/1.jpg"),
        Some("https://mangapill.com/")
    );
    assert_eq!(
        referer_for_image_url("https://temp.compsci88.com/cover/normal/01.webp"),
        Some("https://weebcentral.com/")
    );
    assert_eq!(
        referer_for_image_url("https://webtoon-phinf.pstatic.net/2025/95.jpg"),
        Some("https://www.webtoons.com/")
    );
    assert_eq!(
        referer_for_image_url("https://i1.mangakatana.com/token/abc/0.jpg"),
        Some("https://mangakatana.com/")
    );
    assert_eq!(
        referer_for_image_url("https://cdn.onepiecechapters.com/file/CDN-M-A-N/01.png"),
        Some("https://tcbonepiecechapters.com/")
    );
    assert_eq!(
        user_agent_for_image_url("https://uploads.mangadex.org/covers/abc/def.jpg.512.jpg"),
        Some(API_APP_USER_AGENT)
    );
    assert_eq!(
        user_agent_for_image_url("https://temp.compsci88.com/cover/normal/01.webp"),
        None
    );
    assert_eq!(
        mangadex_thumb_256_url("https://uploads.mangadex.org/covers/abc/def.jpg.512.jpg")
            .as_deref(),
        Some("https://uploads.mangadex.org/covers/abc/def.jpg.256.jpg")
    );
    assert_eq!(
        mangadex_thumb_256_url("https://temp.compsci88.com/cover/normal/01.512.jpg"),
        None
    );
}

#[test]
fn parses_new_hakuneko_provider_html_fixtures() {
    let mk_html = r#"
        <div id="book_list">
            <div class="item">
                <img src="https://mangakatana.com/imgs/cover/1.jpg">
                <h3 class="title"><a href="https://mangakatana.com/manga/berserk.1087">Berserk</a></h3>
            </div>
        </div>
    "#;
    let mk = parse_mangakatana_search_html(
        "https://mangakatana.com/?search=berserk&search_by=book_name",
        mk_html,
    );
    assert_eq!(mk.len(), 1);
    assert_eq!(mk[0].title, "Berserk");
    assert_eq!(
        mk[0].cover_url.as_deref(),
        Some("https://mangakatana.com/imgs/cover/1.jpg")
    );

    let mk_pages = parse_mangakatana_chapter_pages_html(
        r#"<script>var thzq=['https://i1.mangakatana.com/0.jpg','https://i1.mangakatana.com/1.jpg'];</script>"#,
    );
    assert_eq!(mk_pages.len(), 2);

    let wt_html = r#"
        <a href="https://www.webtoons.com/en/fantasy/tower-of-god/list?title_no=95" class="link _card_item" data-title-no="95">
            <img src="https://webtoon-phinf.pstatic.net/95.jpg">
            <div class="info_text">
                <strong class="title">Tower of God</strong>
                <div class="author">SIU</div>
            </div>
        </a>
    "#;
    let wt = parse_webtoons_search_html(wt_html);
    assert_eq!(wt.len(), 1);
    assert_eq!(wt[0].title, "Tower of God");
    assert_eq!(wt[0].author, "SIU");
    assert_eq!(wt[0].direction, "ltr");

    let madara_html = r#"
        <div class="reading-content">
            <img class="wp-manga-chapter-img" data-src="  https://www.mangaread.org/uploads/1.webp  " />
            <img class="wp-manga-chapter-img" src="https://www.mangaread.org/uploads/2.webp" />
        </div>
    "#;
    let madara_pages = parse_madara_chapter_pages_html(madara_html);
    assert_eq!(
        madara_pages,
        vec![
            "https://www.mangaread.org/uploads/1.webp",
            "https://www.mangaread.org/uploads/2.webp"
        ]
    );
}

#[test]
fn streaming_cbz_writer_reorders_out_of_order_pages_strictly() {
    let dir = std::env::temp_dir().join(format!(
        "kindle-thing-cbz-stream-test-{}",
        Uuid::new_v4().simple()
    ));
    fs::create_dir_all(&dir).unwrap();
    let cbz_path = dir.join("vol1.cbz");

    let writer = spawn_streaming_cbz_writer(
        cbz_path.clone(),
        Some((b"cover-bytes".to_vec(), "jpg")),
        "<ComicInfo><Title>Vol 1</Title></ComicInfo>".to_owned(),
        vec!["001 - Ch 1".to_owned(), "002 - Ch 2".to_owned()],
        vec![3, 2],
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();

    // Send pages completely out of order across both chapters, including one failed (None) page.
    let messages = vec![
        ZipPageMsg {
            ch_idx: 1,
            p_idx: 1,
            data: Some((b"ch2-p2".to_vec(), "png")),
        },
        ZipPageMsg {
            ch_idx: 0,
            p_idx: 2,
            data: Some((b"ch1-p3".to_vec(), "jpg")),
        },
        ZipPageMsg {
            ch_idx: 0,
            p_idx: 1,
            data: None,
        },
        ZipPageMsg {
            ch_idx: 1,
            p_idx: 0,
            data: Some((b"ch2-p1".to_vec(), "png")),
        },
        ZipPageMsg {
            ch_idx: 0,
            p_idx: 0,
            data: Some((b"ch1-p1".to_vec(), "jpg")),
        },
    ];
    for msg in messages {
        writer.tx.send_blocking(ZipWriterCmd::Page(msg)).unwrap();
    }
    drop(writer.tx);

    let (total_written, per_ch) = writer.handle.join().unwrap().unwrap();
    assert_eq!(total_written, 4);
    assert_eq!(per_ch, vec![2, 2]);

    let file = File::open(&cbz_path).unwrap();
    let mut archive = zip::ZipArchive::new(file).unwrap();
    let mut names = Vec::new();
    for i in 0..archive.len() {
        names.push(archive.by_index(i).unwrap().name().unwrap().into_owned());
    }
    assert_eq!(
        names,
        vec![
            "000 - Cover/0000.jpg",
            "ComicInfo.xml",
            "001 - Ch 1/0001.jpg",
            "001 - Ch 1/0003.jpg",
            "002 - Ch 2/0001.png",
            "002 - Ch 2/0002.png",
        ]
    );
    let _ = fs::remove_dir_all(&dir);
}
