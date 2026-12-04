use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Inspecting,
    Queued,
    Converting,
    Ready,
    Copying,
    Verifying,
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
            Self::Verifying => "Verifying",
            Self::Complete => "Verified on Kindle",
            Self::Failed => "Needs attention",
        }
    }

    pub fn active(self) -> bool {
        matches!(
            self,
            Self::Inspecting | Self::Converting | Self::Copying | Self::Verifying
        )
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Book {
    pub id: String,
    pub source: PathBuf,
    pub kind: String,
    pub title: String,
    pub author: String,
    pub direction: String,
    pub compress: bool,
    pub pages: usize,
    pub source_bytes: u64,
    pub output_bytes: u64,
    pub output: Option<PathBuf>,
    pub cover: Option<PathBuf>,
    pub status: Status,
    pub progress: f32,
    pub message: String,
}

impl Book {
    pub fn new(source: PathBuf) -> Self {
        let title = source
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            source,
            title,
            kind: String::new(),
            author: String::new(),
            direction: "rtl".into(),
            compress: true,
            pages: 0,
            source_bytes: 0,
            output_bytes: 0,
            output: None,
            cover: None,
            status: Status::Inspecting,
            progress: 0.0,
            message: "Reading book details".into(),
        }
    }

    pub fn editable(&self) -> bool {
        !self.status.active() && self.output.is_none() && !self.kind.is_empty()
    }
}

pub fn human_bytes(bytes: u64) -> String {
    if bytes >= 1_073_741_824 {
        format!("{:.2} GB", bytes as f64 / 1_073_741_824.0)
    } else {
        format!("{:.1} MB", bytes as f64 / 1_048_576.0)
    }
}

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
    use super::{Book, Status, restore_books};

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
}
