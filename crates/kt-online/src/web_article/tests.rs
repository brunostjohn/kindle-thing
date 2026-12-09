use super::*;

#[test]
fn rejects_private_and_non_http_urls() {
    for bad in [
        "file:///etc/passwd",
        "ftp://example.com/a",
        "http://localhost/admin",
        "http://127.0.0.1:8080/test",
        "http://192.168.1.1/router",
        "http://169.254.169.254/latest/meta-data/",
        "http://10.0.0.5/internal",
        "http://[::1]/secret",
    ] {
        assert!(
            validate_public_http_url(bad).is_err(),
            "expected URL rejection for {bad}"
        );
    }
    assert!(validate_public_http_url("https://example.com/articles/deep-dive").is_ok());
}

#[test]
fn readability_extracts_article_prose_metadata_and_strips_boilerplate() {
    let html = r#"<!DOCTYPE html>
    <html lang="en">
    <head>
      <title>Ignored Site Suffix - My Essay</title>
      <meta property="og:title" content="How E-Ink Screens Actually Work"/>
      <meta property="og:site_name" content="Hardware Weekly"/>
      <meta name="author" content="Elena Vance"/>
      <meta property="article:published_time" content="2026-04-15T12:00:00Z"/>
    </head>
    <body>
      <nav class="navbar"><a href="/">Home</a><a href="/about">About</a></nav>
      <div class="cookie-banner">Accept all cookies right now!</div>
      <article>
        <h1>How E-Ink Screens Actually Work</h1>
        <p>Electrophoretic displays suspend millions of positively and negatively charged pigment microcapsules in a clear fluid layer between transparent electrodes.</p>
        <p>Because each microcapsule stays physically parked once voltage is removed, the screen consumes essentially zero power while you read a page of text.</p>
        <div class="share-buttons">Share on Twitter!</div>
      </article>
      <footer>Copyright 2026</footer>
    </body></html>"#;

    let book = extract_web_article_from_html(html, None, "Fallback").unwrap();
    assert_eq!(book.title, "How E-Ink Screens Actually Work");
    assert_eq!(book.authors, vec!["Elena Vance"]);
    assert_eq!(book.publisher.as_deref(), Some("Hardware Weekly"));
    assert_eq!(book.issue_date.as_deref(), Some("2026-04-15"));
    let body = &book.chapters[0].body_xhtml;
    assert!(body.contains("Electrophoretic displays"));
    assert!(body.contains("class=\"chapter-lead\""));
    assert!(!body.contains("Accept all cookies"));
    assert!(!body.contains("Share on Twitter"));
    assert!(!body.contains("Copyright 2026"));
}
