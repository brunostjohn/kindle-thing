use super::search_filter::device_entry_key;
use crate::{
    model::{Book, Status},
    settings::SeriesTitleFormat,
};

fn normalize_match_key(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn remote_filename_stem(filename: &str) -> &str {
    let leaf = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    let stem = match leaf.rsplit_once('.') {
        Some((s, ext)) if !s.is_empty() && !ext.is_empty() => s,
        _ => leaf,
    };
    if let Some((prefix, suffix)) = stem.rsplit_once('-')
        && !prefix.is_empty()
        && suffix.len() == 16
        && suffix.bytes().all(|b| b.is_ascii_hexdigit())
    {
        prefix
    } else {
        stem
    }
}

fn author_match_tokens(raw: &str) -> Vec<String> {
    raw.split(|c: char| !c.is_alphanumeric())
        .filter(|tok| tok.chars().count() >= 2)
        .map(str::to_lowercase)
        .collect()
}

fn authors_loosely_match(a: &str, b: &str) -> bool {
    let norm_a = normalize_match_key(a);
    let norm_b = normalize_match_key(b);
    if norm_a.is_empty() || norm_b.is_empty() {
        return true;
    }
    if norm_a == norm_b || norm_a.contains(&norm_b) || norm_b.contains(&norm_a) {
        return true;
    }
    let tok_a = author_match_tokens(a);
    let tok_b = author_match_tokens(b);
    if tok_a.is_empty() || tok_b.is_empty() {
        return norm_a == norm_b;
    }
    let (shorter, longer) = if tok_a.len() <= tok_b.len() {
        (&tok_a, &tok_b)
    } else {
        (&tok_b, &tok_a)
    };
    shorter.iter().all(|t| longer.contains(t))
}

/// Details about a matching book already stored on the connected Kindle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DeviceBookMatch {
    pub documents_path: String,
    pub format: String,
    pub is_drm_protected: bool,
    pub is_kfx: bool,
}

impl DeviceBookMatch {
    pub(super) fn is_upgradeable_to_kfx(&self) -> bool {
        !self.is_kfx
            && !self.is_drm_protected
            && matches!(
                self.format.as_str(),
                "MOBI" | "AZW3" | "AZW" | "PRC" | "EPUB" | "PDF" | "TXT"
            )
    }

    fn priority(&self) -> u8 {
        if self.is_kfx && !self.is_drm_protected {
            4
        } else if self.is_upgradeable_to_kfx() {
            3
        } else if self.is_kfx {
            2
        } else {
            1
        }
    }
}

/// Pre-indexed remote Kindle library lookup built once per device refresh so per-row
/// "On Kindle" & "Upgrade MOBI → KFX" checks run in O(1) hash lookups instead of O(N_device) scans.
#[derive(Default)]
pub(super) struct RemoteDeviceIndex {
    asins: rustc_hash::FxHashMap<String, DeviceBookMatch>,
    by_title: rustc_hash::FxHashMap<String, Vec<(String, DeviceBookMatch)>>,
}

impl RemoteDeviceIndex {
    pub(super) fn from_books(remote_books: &[crate::engine::device::RemoteBookEntry]) -> Self {
        let mut asins: rustc_hash::FxHashMap<String, DeviceBookMatch> =
            rustc_hash::FxHashMap::default();
        let mut by_title: rustc_hash::FxHashMap<String, Vec<(String, DeviceBookMatch)>> =
            rustc_hash::FxHashMap::default();
        asins.reserve(remote_books.len());
        by_title.reserve(remote_books.len());
        for entry in remote_books {
            let fmt = entry.format.trim().to_ascii_uppercase();
            let info = DeviceBookMatch {
                documents_path: device_entry_key(entry).to_owned(),
                is_kfx: fmt == "KFX",
                format: fmt,
                is_drm_protected: entry.is_drm_protected,
            };
            if let Some(norm_asin) = entry
                .asin
                .as_deref()
                .and_then(crate::engine::metadata::normalize_asin)
            {
                let replace = asins
                    .get(&norm_asin)
                    .is_none_or(|prev| info.priority() > prev.priority());
                if replace {
                    asins.insert(norm_asin, info.clone());
                }
            }
            let remote_title_raw = if entry.title.trim().is_empty() {
                remote_filename_stem(&entry.filename)
            } else {
                entry.title.as_str()
            };
            let norm_title = normalize_match_key(remote_title_raw);
            if !norm_title.is_empty() {
                by_title
                    .entry(norm_title)
                    .or_default()
                    .push((entry.author.clone(), info));
            }
        }
        Self { asins, by_title }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.asins.is_empty() && self.by_title.is_empty()
    }

    pub(super) fn find_match(
        &self,
        title: &str,
        author: &str,
        asin: &str,
    ) -> Option<&DeviceBookMatch> {
        if self.is_empty() {
            return None;
        }
        if let Some(target_asin) = crate::engine::metadata::normalize_asin(asin)
            && let Some(m) = self.asins.get(target_asin.as_str())
        {
            return Some(m);
        }
        let norm_title = normalize_match_key(title);
        if norm_title.is_empty() {
            return None;
        }
        let entries = self.by_title.get(&norm_title)?;
        let has_author = !author.trim().is_empty();
        entries
            .iter()
            .filter(|(remote_author, _)| {
                !has_author
                    || remote_author.trim().is_empty()
                    || authors_loosely_match(author, remote_author)
            })
            .max_by_key(|(_, m)| m.priority())
            .map(|(_, m)| m)
    }

    pub(super) fn find_match_with_series(
        &self,
        title: &str,
        author: &str,
        asin: &str,
        series: &str,
        series_index: &str,
    ) -> Option<&DeviceBookMatch> {
        if let Some(m) = self.find_match(title, author, asin) {
            return Some(m);
        }
        if series.trim().is_empty() {
            return None;
        }
        for fmt in [
            SeriesTitleFormat::PrefixSeries,
            SeriesTitleFormat::SuffixSeries,
        ] {
            let (formatted_title, _) = crate::engine::metadata::resolve_series_kfx_metadata(
                title,
                "",
                series,
                series_index,
                fmt,
            );
            if formatted_title != title.trim()
                && let Some(m) = self.find_match(&formatted_title, author, asin)
            {
                return Some(m);
            }
        }
        None
    }

    #[cfg(test)]
    pub(super) fn matches(&self, title: &str, author: &str, asin: &str) -> bool {
        self.find_match(title, author, asin).is_some()
    }

    #[cfg(test)]
    pub(super) fn matches_with_series(
        &self,
        title: &str,
        author: &str,
        asin: &str,
        series: &str,
        series_index: &str,
    ) -> bool {
        self.find_match_with_series(title, author, asin, series, series_index)
            .is_some()
    }
}

/// Pre-indexed local queue lookup built inside `invalidate_book_caches` so duplicate checks
/// and Online Search "In Queue" badges run in O(1) hash lookups.
#[derive(Default)]
pub(super) struct LocalLibraryIndex {
    /// Active (non-complete) queue counts by normalized ASIN.
    queue_asins: rustc_hash::FxHashMap<String, usize>,
    /// Active (non-complete) queue counts by normalized ISBN.
    queue_isbns: rustc_hash::FxHashMap<String, usize>,
    /// Active (non-complete) queue entries `(book_id, author)` by normalized title.
    queue_by_title: rustc_hash::FxHashMap<String, Vec<(String, String)>>,
    /// All known books (queue + completed) for Online Search "In Queue" detection.
    all_asins: rustc_hash::FxHashSet<String>,
    all_isbns: rustc_hash::FxHashSet<String>,
    all_by_title: rustc_hash::FxHashMap<String, Vec<String>>,
}

impl LocalLibraryIndex {
    pub(super) fn from_books(books: &[Book]) -> Self {
        let mut idx = Self::default();
        for book in books {
            let norm_asin = crate::engine::metadata::normalize_asin(&book.asin);
            let norm_isbn = crate::engine::metadata::normalize_isbn(&book.isbn);
            let norm_title = normalize_match_key(&book.title);
            let is_active_queue = book.status != Status::Complete;
            if let Some(a) = norm_asin {
                if is_active_queue {
                    *idx.queue_asins.entry(a.clone()).or_insert(0) += 1;
                }
                idx.all_asins.insert(a);
            }
            if let Some(i) = norm_isbn {
                if is_active_queue {
                    *idx.queue_isbns.entry(i.clone()).or_insert(0) += 1;
                }
                idx.all_isbns.insert(i);
            }
            if !norm_title.is_empty() {
                if is_active_queue {
                    idx.queue_by_title
                        .entry(norm_title.clone())
                        .or_default()
                        .push((book.id.clone(), book.author.clone()));
                }
                idx.all_by_title
                    .entry(norm_title)
                    .or_default()
                    .push(book.author.clone());
            }
        }
        idx
    }

    pub(super) fn is_duplicate_in_queue(&self, book: &Book) -> bool {
        if book.status == Status::Complete {
            return false;
        }
        if let Some(a) = crate::engine::metadata::normalize_asin(&book.asin)
            && self.queue_asins.get(&a).copied().unwrap_or(0) > 1
        {
            return true;
        }
        if let Some(i) = crate::engine::metadata::normalize_isbn(&book.isbn)
            && self.queue_isbns.get(&i).copied().unwrap_or(0) > 1
        {
            return true;
        }
        let norm_title = normalize_match_key(&book.title);
        if norm_title.is_empty() {
            return false;
        }
        let Some(entries) = self.queue_by_title.get(&norm_title) else {
            return false;
        };
        if entries.len() <= 1 {
            return false;
        }
        let has_author = !book.author.trim().is_empty();
        entries.iter().any(|(other_id, other_author)| {
            other_id != &book.id
                && (!has_author
                    || other_author.trim().is_empty()
                    || authors_loosely_match(&book.author, other_author))
        })
    }

    pub(super) fn has_match(&self, title: &str, author: &str, asin: &str, isbn: &str) -> bool {
        if let Some(a) = crate::engine::metadata::normalize_asin(asin)
            && self.all_asins.contains(&a)
        {
            return true;
        }
        if let Some(i) = crate::engine::metadata::normalize_isbn(isbn)
            && self.all_isbns.contains(&i)
        {
            return true;
        }
        let norm_title = normalize_match_key(title);
        if norm_title.is_empty() {
            return false;
        }
        let Some(authors) = self.all_by_title.get(&norm_title) else {
            return false;
        };
        let has_author = !author.trim().is_empty();
        authors.iter().any(|existing_author| {
            !has_author
                || existing_author.trim().is_empty()
                || authors_loosely_match(author, existing_author)
        })
    }
}

#[cfg(test)]
pub(super) fn matches_remote_device_books(
    title: &str,
    author: &str,
    asin: &str,
    remote_books: &[crate::engine::device::RemoteBookEntry],
) -> bool {
    RemoteDeviceIndex::from_books(remote_books).matches(title, author, asin)
}
