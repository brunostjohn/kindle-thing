use super::state::{PaletteAction, PaletteItem};
use kt_core::{model::Book, settings::SavedTypographyPreset};

#[cfg(target_os = "macos")]
const SHORTCUT_OPEN: &str = "⌘O";
#[cfg(not(target_os = "macos"))]
const SHORTCUT_OPEN: &str = "Ctrl+O";

#[cfg(target_os = "macos")]
pub(super) const SHORTCUT_SETTINGS: &str = "⌘,";
#[cfg(not(target_os = "macos"))]
pub(super) const SHORTCUT_SETTINGS: &str = "Ctrl+,";

#[cfg(target_os = "macos")]
const SHORTCUT_CONVERT: &str = "⌘↵";
#[cfg(not(target_os = "macos"))]
const SHORTCUT_CONVERT: &str = "Ctrl+Enter";

#[cfg(target_os = "macos")]
const SHORTCUT_PASTE: &str = "⌘V";
#[cfg(not(target_os = "macos"))]
const SHORTCUT_PASTE: &str = "Ctrl+V";

pub fn build_palette_items(
    books: &[Book],
    presets: &[SavedTypographyPreset],
    device_online: bool,
    has_active: bool,
    selected_count: usize,
) -> Vec<PaletteItem> {
    let mut items = Vec::with_capacity(20 + presets.len() + books.len() * 2);

    if selected_count >= 1 {
        let noun = if selected_count == 1 { "book" } else { "books" };
        items.push(PaletteItem {
            title: format!("Bulk edit metadata ({selected_count} {noun})"),
            subtitle: "Set shared author, series, volume numbering, comic options, or preset"
                .to_owned(),
            category: "Selection",
            shortcut: None,
            action: PaletteAction::BulkEditSelected,
        });
    }

    if has_active {
        items.push(PaletteItem {
            title: "Cancel active job".to_owned(),
            subtitle: "Stop the currently running conversion or copy operation".to_owned(),
            category: "Queue",
            shortcut: None,
            action: PaletteAction::CancelActiveJob,
        });
    } else {
        items.push(PaletteItem {
            title: "Convert & copy all queued books".to_owned(),
            subtitle: "Convert eligible books to KFX and copy them to your Kindle".to_owned(),
            category: "Queue",
            shortcut: Some(SHORTCUT_CONVERT),
            action: PaletteAction::ConvertAndCopyAll,
        });
        items.push(PaletteItem {
            title: "Convert all queued books (no copy)".to_owned(),
            subtitle: "Convert eligible books to KFX and keep them ready locally".to_owned(),
            category: "Queue",
            shortcut: None,
            action: PaletteAction::ConvertOnlyAll,
        });
    }

    items.push(PaletteItem {
        title: "Search books & comics online".to_owned(),
        subtitle: "Search Z-Library books and online comics/manga with 1-click series downloads"
            .to_owned(),
        category: "Import",
        shortcut: None,
        action: PaletteAction::OpenOnlineSearch,
    });
    items.push(PaletteItem {
        title: "Open online download queue".to_owned(),
        subtitle: "View active, queued, and completed online book and comic downloads".to_owned(),
        category: "Import",
        shortcut: None,
        action: PaletteAction::OpenDownloadsQueue,
    });
    items.push(PaletteItem {
        title: "Add files or folders…".to_owned(),
        subtitle: "Import EPUB, PDF, MOBI, AZW3, CBZ, FB2, DOCX, Markdown, or comic/book folders"
            .to_owned(),
        category: "Import",
        shortcut: Some(SHORTCUT_OPEN),
        action: PaletteAction::AddFilesOrFolders,
    });
    items.push(PaletteItem {
        title: "Import web article from URL".to_owned(),
        subtitle: "Toggle the web article URL bar to fetch and convert an article".to_owned(),
        category: "Import",
        shortcut: None,
        action: PaletteAction::ToggleWebUrlBar,
    });
    items.push(PaletteItem {
        title: "Paste from clipboard".to_owned(),
        subtitle: "Import copied book files, web article URL, or cover image".to_owned(),
        category: "Import",
        shortcut: Some(SHORTCUT_PASTE),
        action: PaletteAction::PasteFromClipboard,
    });

    items.push(PaletteItem {
        title: "Switch to Queue".to_owned(),
        subtitle: "View books waiting to convert or copy".to_owned(),
        category: "Navigate",
        shortcut: None,
        action: PaletteAction::SwitchToQueue,
    });
    items.push(PaletteItem {
        title: "Switch to Completed".to_owned(),
        subtitle: "View books already copied to your Kindle".to_owned(),
        category: "Navigate",
        shortcut: None,
        action: PaletteAction::SwitchToCompleted,
    });
    items.push(PaletteItem {
        title: "Switch to Kindle Device".to_owned(),
        subtitle: "Manage storage, installed fonts, backups, and books on Kindle".to_owned(),
        category: "Navigate",
        shortcut: None,
        action: PaletteAction::SwitchToDevice,
    });
    items.push(PaletteItem {
        title: "Switch to Calibre Library".to_owned(),
        subtitle: "Browse and import books from a Calibre library folder".to_owned(),
        category: "Navigate",
        shortcut: None,
        action: PaletteAction::SwitchToCalibre,
    });
    items.push(PaletteItem {
        title: "Switch to Highlights & Vocabulary".to_owned(),
        subtitle: "Browse Kindle highlights, notes, and Vocabulary Builder words".to_owned(),
        category: "Navigate",
        shortcut: None,
        action: PaletteAction::SwitchToReaderNotes,
    });
    items.push(PaletteItem {
        title: "Open Settings".to_owned(),
        subtitle: "Kindle device profile, comic options, PDF reflow, and reading presets"
            .to_owned(),
        category: "Navigate",
        shortcut: Some(SHORTCUT_SETTINGS),
        action: PaletteAction::OpenSettings,
    });

    if device_online {
        items.push(PaletteItem {
            title: "Backup Kindle .sdr reading state".to_owned(),
            subtitle: "Archive Kindle reading progress, highlights, and sidecar folders".to_owned(),
            category: "Kindle",
            shortcut: None,
            action: PaletteAction::BackupSdrs,
        });
        items.push(PaletteItem {
            title: "Load Highlights & Vocabulary from Kindle".to_owned(),
            subtitle: "Sync My Clippings.txt and Vocabulary Builder (vocab.db)".to_owned(),
            category: "Kindle",
            shortcut: None,
            action: PaletteAction::LoadHighlightsAndVocab,
        });
    }

    items.push(PaletteItem {
        title: "New reading typography preset…".to_owned(),
        subtitle: "Create a named font, line height, spacing, and custom CSS preset".to_owned(),
        category: "Preset",
        shortcut: None,
        action: PaletteAction::NewTypographyPreset,
    });

    for preset in presets {
        items.push(PaletteItem {
            title: format!("Edit preset: {}", preset.name),
            subtitle: preset.summary(),
            category: "Preset",
            shortcut: None,
            action: PaletteAction::EditPreset(preset.id.clone()),
        });
    }

    for book in books {
        let display_title = if book.title.trim().is_empty() {
            "Untitled book"
        } else {
            book.title.trim()
        };
        let mut sub_parts = vec!["Open details".to_owned()];
        if !book.author.trim().is_empty() {
            sub_parts.push(book.author.trim().to_owned());
        }
        sub_parts.push(book.status.label().to_owned());
        items.push(PaletteItem {
            title: display_title.to_owned(),
            subtitle: sub_parts.join(" · "),
            category: "Book",
            shortcut: None,
            action: PaletteAction::OpenBookDetails(book.id.clone()),
        });

        if book.editable() {
            let meta_sub = if book.author.trim().is_empty() {
                "Search Apple Books, Open Library, Google Books, AniList, and MangaDex".to_owned()
            } else {
                format!(
                    "Search Apple Books, Open Library, Google Books, AniList, MangaDex · {}",
                    book.author.trim()
                )
            };
            items.push(PaletteItem {
                title: format!("Match metadata: {display_title}"),
                subtitle: meta_sub,
                category: "Metadata",
                shortcut: None,
                action: PaletteAction::MatchBookMetadata(book.id.clone()),
            });
        }

        if book.kind == "comic" {
            items.push(PaletteItem {
                title: format!("Preview comic: {display_title}"),
                subtitle: format!(
                    "Inspect cropped pages and Guided View panels · {} pages",
                    book.pages
                ),
                category: "Comic",
                shortcut: None,
                action: PaletteAction::PreviewComicBook(book.id.clone()),
            });
        } else {
            items.push(PaletteItem {
                title: format!("Preview book: {display_title}"),
                subtitle: "Inspect pages with your reading preset and conversion settings"
                    .to_owned(),
                category: "Book",
                shortcut: None,
                action: PaletteAction::PreviewBook(book.id.clone()),
            });
        }
    }

    items
}

fn is_word_boundary_match(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    haystack.match_indices(needle).any(|(idx, _)| {
        idx == 0
            || haystack[..idx]
                .chars()
                .next_back()
                .is_some_and(|ch| !ch.is_alphanumeric())
    })
}

fn match_tier(haystack: &str, needle: &str) -> u32 {
    if haystack == needle {
        4
    } else if haystack.starts_with(needle) {
        3
    } else if is_word_boundary_match(haystack, needle) {
        2
    } else if haystack.contains(needle) {
        1
    } else {
        0
    }
}

pub fn filter_palette_indices(items: &[PaletteItem], query: &str) -> Vec<usize> {
    let tokens: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if tokens.is_empty() {
        return (0..items.len()).collect();
    }
    let full_query = tokens.join(" ");

    let mut scored: Vec<(u32, usize)> = items
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| {
            let title_l = item.title.to_lowercase();
            let sub_l = item.subtitle.to_lowercase();
            let cat_l = item.category.to_lowercase();

            let mut score = 0u32;
            for tok in &tokens {
                let needle = tok.as_str();
                let t_tier = match_tier(&title_l, needle);
                let c_tier = match_tier(&cat_l, needle);
                let s_tier = match_tier(&sub_l, needle);
                if t_tier == 0 && c_tier == 0 && s_tier == 0 {
                    return None;
                }
                score += (t_tier * 30).max(c_tier * 12).max(s_tier * 6);
            }

            let full_tier = match_tier(&title_l, &full_query);
            score += match full_tier {
                4 => 200,
                3 => 120,
                2 => 60,
                1 => 20,
                _ => 0,
            };

            Some((score, idx))
        })
        .collect();

    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, idx)| idx).collect()
}

pub fn filter_palette_items(items: &[PaletteItem], query: &str) -> Vec<PaletteItem> {
    filter_palette_indices(items, query)
        .into_iter()
        .map(|idx| items[idx].clone())
        .collect()
}
