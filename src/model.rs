use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Inspecting,
    Queued,
    Converting,
    Ready,
    #[serde(alias = "verifying")]
    Copying,
    Complete,
    Failed,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Inspecting => "Reading files",
            Self::Queued => "Queued",
            Self::Converting => "Converting",
            Self::Ready => "Ready to copy",
            Self::Copying => "Copying",
            Self::Complete => "On Kindle",
            Self::Failed => "Failed",
        }
    }

    pub fn active(self) -> bool {
        matches!(self, Self::Inspecting | Self::Converting | Self::Copying)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Book {
    pub id: String,
    pub source: PathBuf,
    pub kind: String,
    pub title: String,
    pub author: String,
    #[serde(default)]
    pub series: String,
    #[serde(default)]
    pub series_index: String,
    #[serde(default)]
    pub isbn: String,
    #[serde(default)]
    pub asin: String,
    pub direction: String,
    pub compress: bool,
    #[serde(default)]
    pub panel_mode: Option<crate::settings::ComicPanelMode>,
    #[serde(default)]
    pub typography_preset_id: Option<String>,
    pub pages: usize,
    pub source_bytes: u64,
    pub output_bytes: u64,
    pub output: Option<PathBuf>,
    pub cover: Option<PathBuf>,
    #[serde(default)]
    pub custom_cover: Option<PathBuf>,
    pub status: Status,
    pub progress: f32,
    pub message: String,
    #[serde(skip)]
    pub lookup_pending: bool,
    #[serde(skip)]
    pub author_edited: bool,
    #[serde(skip)]
    pub series_edited: bool,
    #[serde(skip)]
    pub isbn_edited: bool,
    #[serde(skip)]
    pub asin_edited: bool,
    #[serde(skip)]
    pub isbn_pending_lookup: bool,
    #[serde(skip)]
    pub manual_lookup: bool,
}

impl Book {
    pub fn new(source: PathBuf) -> Self {
        let title = source
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .trim_end_matches(".fb2")
            .to_owned();
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            source,
            title,
            kind: String::new(),
            author: String::new(),
            series: String::new(),
            series_index: String::new(),
            isbn: String::new(),
            asin: String::new(),
            direction: "rtl".into(),
            compress: true,
            panel_mode: None,
            typography_preset_id: None,
            pages: 0,
            source_bytes: 0,
            output_bytes: 0,
            output: None,
            cover: None,
            custom_cover: None,
            status: Status::Inspecting,
            progress: 0.0,
            message: "Reading book details".into(),
            lookup_pending: false,
            author_edited: false,
            series_edited: false,
            isbn_edited: false,
            asin_edited: false,
            isbn_pending_lookup: false,
            manual_lookup: false,
        }
    }

    pub fn is_ebok(&self) -> bool {
        crate::engine::metadata::normalize_asin(&self.asin).is_some()
    }

    pub fn editable(&self) -> bool {
        !self.status.active() && self.status != Status::Complete && !self.kind.is_empty()
    }

    pub fn invalidate_output_on_edit(&mut self) {
        if self.output.is_some() || matches!(self.status, Status::Ready | Status::Failed) {
            self.output = None;
            self.output_bytes = 0;
            self.progress = 0.0;
            self.status = Status::Queued;
            self.message = "Settings updated · ready to convert".into();
        }
    }

    pub fn to_convert_job(
        &self,
        settings: &crate::settings::Settings,
    ) -> crate::engine::books::ConvertJob {
        crate::engine::books::ConvertJob {
            id: self.id.clone(),
            source: self.source.clone(),
            title: self.title.clone(),
            author: self.author.clone(),
            series: self.series.clone(),
            series_index: self.series_index.clone(),
            isbn: self.isbn.clone(),
            asin: self.asin.clone(),
            custom_cover: self.custom_cover.clone(),
            direction: self.direction.clone(),
            compress: self.compress,
            spread_mode: settings.spread_mode,
            crop_margins: settings.crop_margins,
            slice_webtoons: settings.slice_webtoons,
            rainbow_eraser: settings.rainbow_eraser,
            panel_mode: self.panel_mode.unwrap_or(settings.panel_mode),
            facing_pages: settings.facing_pages,
            webtoon_scroll: settings.webtoon_scroll,
            hdv_tiles: settings.hdv_tiles,
            thumbnails: settings.thumbnails,
            auto_contrast: settings.auto_contrast,
            pdf_reflow: settings.pdf_reflow,
            auto_generate_covers: settings.auto_generate_covers,
            typography: settings.typography_for_preset(self.typography_preset_id.as_deref()),
        }
    }
}

pub fn human_bytes(bytes: u64) -> String {
    const GIB: u64 = 1_073_741_824;
    const MIB: u64 = 1_048_576;
    const KIB: u64 = 1_024;
    if bytes >= GIB {
        format!("{:.2} GB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.1} MB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        let kb = bytes as f64 / KIB as f64;
        if kb < 100.0 {
            format!("{kb:.1} KB")
        } else {
            format!("{kb:.0} KB")
        }
    } else {
        format!("{bytes} B")
    }
}

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
pub fn restore_books(path: &std::path::Path) -> anyhow::Result<Vec<Book>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let mut books: Vec<Book> = serde_json::from_slice(&std::fs::read(path)?)?;
    for book in &mut books {
        if book.status.active() {
            book.status = Status::Failed;
            book.message = "Interrupted. Retry when you're ready.".into();
            book.progress = 0.0;
        }
    }
    Ok(books)
}

#[cfg(test)]
mod tests {
    use super::{Book, Status, human_bytes, restore_books};
    use std::path::PathBuf;

    #[test]
    fn interrupted_work_is_recoverable_but_completion_is_retained() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("queue.json");
        let mut interrupted = Book::new("/tmp/book.epub".into());
        interrupted.status = Status::Copying;
        let mut complete = Book::new("/tmp/done.epub".into());
        complete.status = Status::Complete;
        std::fs::write(&path, serde_json::to_vec(&[interrupted, complete]).unwrap()).unwrap();
        let restored = restore_books(&path).unwrap();
        assert_eq!(restored[0].status, Status::Failed);
        assert_eq!(restored[1].status, Status::Complete);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn converted_books_stay_editable_and_invalidate_stale_output_on_edit() {
        let mut book = Book::new("/tmp/comic".into());
        assert!(!book.editable()); // still inspecting / kind empty
        book.kind = "comic".into();
        book.status = Status::Ready;
        book.output = Some(PathBuf::from("/tmp/book.kfx"));
        book.output_bytes = 12345;
        assert!(book.editable());

        book.invalidate_output_on_edit();
        assert_eq!(book.status, Status::Queued);
        assert!(book.output.is_none());
        assert_eq!(book.output_bytes, 0);

        book.status = Status::Complete;
        assert!(!book.editable());
    }

    #[test]
    fn human_bytes_formats_small_and_large_sizes() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(4_096), "4.0 KB");
        assert_eq!(human_bytes(256 * 1024), "256 KB");
        assert_eq!(human_bytes(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(human_bytes(2 * 1024 * 1024 * 1024), "2.00 GB");
    }
}
