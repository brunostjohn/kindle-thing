//! Non-EPUB document format classification shared across inspection, Calibre, and compilers.

use std::path::Path;

pub const MAX_DOC_FILE_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_EMBEDDED_IMAGE_BYTES: u64 = 32 * 1024 * 1024;
pub const MAX_EMBEDDED_IMAGES: usize = 500;

#[derive(Clone, Debug)]
pub struct NormalizedImage {
    /// Relative path inside EPUB `OEBPS/`, e.g. `"images/img0.jpg"`.
    pub href: String,
    pub mime: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct NormalizedChapter {
    pub title: String,
    /// Relative filename inside `OEBPS/`, e.g. `"ch0.xhtml"`.
    pub href: String,
    /// Valid XHTML body fragment placed inside `<body>...</body>`.
    pub body_xhtml: String,
}

#[derive(Clone, Debug)]
pub struct NormalizedFootnote {
    pub id: String,
    /// Safe XHTML content rendered inside `<aside id="{id}" epub:type="footnote">`.
    pub body_xhtml: String,
}

#[derive(Clone, Debug, Default)]
pub struct NormalizedBook {
    pub title: String,
    pub authors: Vec<String>,
    pub language: String,
    pub rtl: bool,
    pub series: Option<String>,
    pub series_index: Option<String>,
    pub publisher: Option<String>,
    pub description: Option<String>,
    pub issue_date: Option<String>,
    pub isbn: Option<String>,
    pub asin: Option<String>,
    pub extra_css: String,
    /// Optional cover image href (matching one entry in `images`).
    pub cover_href: Option<String>,
    pub images: Vec<NormalizedImage>,
    pub chapters: Vec<NormalizedChapter>,
    pub footnotes: Vec<NormalizedFootnote>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocFormat {
    Fb2,
    Fb2Zip,
    Docx,
    Odt,
    Markdown,
    Html,
    Rtf,
    Txt,
    Latex,
    Org,
    AsciiDoc,
}

impl DocFormat {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Fb2 | Self::Fb2Zip => "FictionBook (FB2)",
            Self::Docx => "Word (DOCX)",
            Self::Odt => "OpenDocument (ODT)",
            Self::Markdown => "Markdown",
            Self::Html => "HTML",
            Self::Rtf => "Rich Text (RTF)",
            Self::Txt => "Plain Text",
            Self::Latex => "LaTeX",
            Self::Org => "Org-mode",
            Self::AsciiDoc => "AsciiDoc",
        }
    }
}

/// Detect whether `path` is a supported non-EPUB rich document or ebook format
/// (`.fb2`, `.fb2.zip`, `.docx`, `.odt`, `.md`, `.markdown`, `.html`, `.htm`, `.xhtml`, `.rtf`, `.txt`, `.tex`, `.org`, `.adoc`).
pub fn detect_doc_format(path: &Path) -> Option<DocFormat> {
    if !path.is_file() {
        return None;
    }
    let fname = path.file_name()?.to_str()?.to_ascii_lowercase();
    if fname.ends_with(".fb2.zip") {
        return Some(DocFormat::Fb2Zip);
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "fb2" => Some(DocFormat::Fb2),
        "docx" => Some(DocFormat::Docx),
        "odt" => Some(DocFormat::Odt),
        "md" | "markdown" => Some(DocFormat::Markdown),
        "html" | "htm" | "xhtml" => Some(DocFormat::Html),
        "rtf" => Some(DocFormat::Rtf),
        "txt" => Some(DocFormat::Txt),
        "tex" => Some(DocFormat::Latex),
        "org" => Some(DocFormat::Org),
        "adoc" | "asciidoc" => Some(DocFormat::AsciiDoc),
        _ => None,
    }
}
