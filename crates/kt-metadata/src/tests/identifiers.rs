use crate::{
    amazon_search_url, clean_search_title, extract_isbn_from_text, normalize_asin, normalize_isbn,
};

#[test]
fn validates_and_normalizes_isbn13_and_isbn10() {
    assert_eq!(
        normalize_isbn("978-0-441-17271-9").as_deref(),
        Some("9780441172719")
    );
    assert_eq!(
        normalize_isbn("urn:isbn:0-441-17271-7").as_deref(),
        Some("0441172717")
    );
    assert_eq!(
        normalize_isbn("ISBN-10: 044100749x").as_deref(),
        Some("044100749X")
    );
    // Invalid checksum
    assert_eq!(normalize_isbn("978-0-441-17271-0"), None);
    assert_eq!(normalize_isbn("0441172718"), None);
}

#[test]
fn validates_kindle_asin_and_extracts_from_amazon_urls() {
    assert_eq!(normalize_asin("b00b7npry8").as_deref(), Some("B00B7NPRY8"));
    assert_eq!(
        normalize_asin("amazon:B08FHBV4ZX").as_deref(),
        Some("B08FHBV4ZX")
    );
    assert_eq!(
        normalize_asin("mobi-asin:B00B7NPRY8").as_deref(),
        Some("B00B7NPRY8")
    );
    assert_eq!(
        normalize_asin("https://www.amazon.com/Dune-Frank-Herbert-ebook/dp/B00B7NPRY8/ref=sr_1_1")
            .as_deref(),
        Some("B00B7NPRY8")
    );
    assert_eq!(
        normalize_asin("https://www.amazon.co.jp/gp/product/B09ABC1234?tag=foo").as_deref(),
        Some("B09ABC1234")
    );
    // Print ISBN-10, synthetic B9KT fake ASINs, and 32-char PDOC UUIDs must NOT be accepted as Kindle ASINs
    assert_eq!(normalize_asin("0441172717"), None);
    assert_eq!(normalize_asin("B9KT6F1AAD"), None);
    assert_eq!(normalize_asin("B1ABC12345"), None);
    assert_eq!(normalize_asin("9F1C3A2B4D5E6F708192A3B4C5D6E7F8"), None);
}

#[test]
fn extracts_isbn_from_copyright_page_text() {
    let page = "Copyright © 1965 by Frank Herbert.\nPublished by Ace Books.\nISBN 978-0-441-17271-9 (e-book)\nPrinted in the USA.";
    assert_eq!(
        extract_isbn_from_text(page).as_deref(),
        Some("9780441172719")
    );
    let page10 = "First Edition. ISBN: 0-441-17271-7.";
    assert_eq!(
        extract_isbn_from_text(page10).as_deref(),
        Some("0441172717")
    );
}

#[test]
fn cleans_search_titles_and_builds_amazon_url() {
    assert_eq!(clean_search_title("Dune_(2020)_[Digital]"), "Dune");
    let url = amazon_search_url("Project Hail Mary", "Andy Weir", "");
    assert!(url.starts_with("https://www.amazon.com/s?"));
    assert!(url.contains("i=digital-text"));
    assert!(url.contains("Project+Hail+Mary+Andy+Weir"));
}
