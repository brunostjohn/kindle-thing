use super::components::MutedText;
use super::window_vlist::scroll_handle_to_top;
use crate::{model::Book, settings::SavedTypographyPreset};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Icon,
        input::{Input, InputState},
        scroll::Scrollbar,
    },
    prelude::FluentBuilder,
    *,
};
use std::{rc::Rc, time::Duration};

#[cfg(target_os = "macos")]
const SHORTCUT_OPEN: &str = "⌘O";
#[cfg(not(target_os = "macos"))]
const SHORTCUT_OPEN: &str = "Ctrl+O";

#[cfg(target_os = "macos")]
const SHORTCUT_SETTINGS: &str = "⌘,";
#[cfg(not(target_os = "macos"))]
const SHORTCUT_SETTINGS: &str = "Ctrl+,";

#[cfg(target_os = "macos")]
const SHORTCUT_CONVERT: &str = "⌘↵";
#[cfg(not(target_os = "macos"))]
const SHORTCUT_CONVERT: &str = "Ctrl+Enter";

#[cfg(target_os = "macos")]
const SHORTCUT_PASTE: &str = "⌘V";
#[cfg(not(target_os = "macos"))]
const SHORTCUT_PASTE: &str = "Ctrl+V";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaletteAction {
    SwitchToQueue,
    SwitchToCompleted,
    SwitchToDevice,
    SwitchToCalibre,
    SwitchToReaderNotes,
    OpenOnlineSearch,
    OpenDownloadsQueue,
    OpenSettings,
    AddFilesOrFolders,
    ToggleWebUrlBar,
    PasteFromClipboard,
    ConvertAndCopyAll,
    ConvertOnlyAll,
    CancelActiveJob,
    BackupSdrs,
    LoadHighlightsAndVocab,
    NewTypographyPreset,
    BulkEditSelected,
    OpenBookDetails(String),
    MatchBookMetadata(String),
    PreviewComicBook(String),
    PreviewBook(String),
    EditPreset(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteItem {
    pub title: String,
    pub subtitle: String,
    pub category: &'static str,
    pub shortcut: Option<&'static str>,
    pub action: PaletteAction,
}

pub type PaletteCloseCallback = Rc<dyn Fn(&mut Window, &mut App)>;
pub type PaletteExecuteCallback = Rc<dyn Fn(PaletteAction, &mut Window, &mut App)>;

pub const PALETTE_ENTER_DURATION_MS: u64 = 220;
pub const PALETTE_EXIT_DURATION_MS: u64 = 165;
pub const PALETTE_EXIT_UNMOUNT_MS: u64 = 175;

fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

pub struct CommandPaletteState {
    pub open: bool,
    pub closing: bool,
    pub anim_generation: u64,
    pub selected_index: usize,
    pub search_input: Entity<InputState>,
    pub scroll_handle: ScrollHandle,
}

impl CommandPaletteState {
    pub fn new(window: &mut Window, cx: &mut App) -> Self {
        let search_input = cx
            .new(|cx| InputState::new(window, cx).placeholder("Type a command or jump to a book…"));
        Self {
            open: false,
            closing: false,
            anim_generation: 0,
            selected_index: 0,
            search_input,
            scroll_handle: ScrollHandle::new(),
        }
    }

    pub fn is_visible(&self) -> bool {
        self.open || self.closing
    }

    pub fn open_and_focus(&mut self, window: &mut Window, cx: &mut App) {
        self.open = true;
        self.closing = false;
        self.anim_generation = self.anim_generation.wrapping_add(1);
        self.selected_index = 0;
        scroll_handle_to_top(&self.scroll_handle);
        self.search_input.update(cx, |input, cx| {
            input.set_value(String::new(), window, cx);
            input.focus(window, cx);
        });
    }

    /// Begin closing the palette. Returns `Some(generation)` when an exit
    /// animation should play before unmounting, or `None` if already closed or
    /// reduced motion is enabled.
    pub fn begin_close(&mut self, reduce_motion: bool) -> Option<u64> {
        if !self.open {
            return None;
        }
        self.open = false;
        self.selected_index = 0;
        scroll_handle_to_top(&self.scroll_handle);
        if reduce_motion {
            self.closing = false;
            None
        } else {
            self.closing = true;
            self.anim_generation = self.anim_generation.wrapping_add(1);
            Some(self.anim_generation)
        }
    }

    /// Finish a pending exit animation if its generation still matches.
    pub fn finish_close(&mut self, generation: u64) -> bool {
        if !self.open && self.closing && self.anim_generation == generation {
            self.closing = false;
            true
        } else {
            false
        }
    }

    /// Immediately close without playing an exit animation (e.g. when another
    /// modal is taking over the overlay layer or resetting state for tests).
    pub fn close_immediate(&mut self) {
        self.open = false;
        self.closing = false;
        self.selected_index = 0;
        scroll_handle_to_top(&self.scroll_handle);
    }

    pub fn move_up(&mut self, len: usize) {
        self.selected_index = step_selection_up(self.selected_index, len);
        if len > 0 {
            self.scroll_handle.scroll_to_item(self.selected_index);
        }
    }

    pub fn move_down(&mut self, len: usize) {
        self.selected_index = step_selection_down(self.selected_index, len);
        if len > 0 {
            self.scroll_handle.scroll_to_item(self.selected_index);
        }
    }

    pub fn clamped_selection(&self, len: usize) -> usize {
        if len == 0 {
            0
        } else {
            self.selected_index.min(len - 1)
        }
    }
}

pub fn step_selection_up(current: usize, len: usize) -> usize {
    if len == 0 {
        0
    } else if current == 0 || current >= len {
        len - 1
    } else {
        current - 1
    }
}

pub fn step_selection_down(current: usize, len: usize) -> usize {
    if len == 0 || current + 1 >= len {
        0
    } else {
        current + 1
    }
}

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

pub fn filter_palette_items(items: &[PaletteItem], query: &str) -> Vec<PaletteItem> {
    let tokens: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if tokens.is_empty() {
        return items.to_vec();
    }
    let full_query = tokens.join(" ");

    let mut scored: Vec<(u32, usize, &PaletteItem)> = items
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

            Some((score, idx, item))
        })
        .collect();

    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored
        .into_iter()
        .map(|(_, _, item)| item.clone())
        .collect()
}

/// Render the centered `Cmd+K` command palette overlay using the already-filtered `items`.
pub fn render_command_palette(
    state: &CommandPaletteState,
    items: &[PaletteItem],
    on_close: PaletteCloseCallback,
    on_execute: PaletteExecuteCallback,
    cx: &mut App,
) -> AnyElement {
    let colors = cx.theme().colors;
    let query = state.search_input.read(cx).value();
    let selected = state.clamped_selection(items.len());
    let on_close_backdrop = on_close.clone();
    let on_close_esc = on_close;
    let anim_gen = state.anim_generation;
    let closing = state.closing;

    let list_scroll: AnyElement = if items.is_empty() {
        div()
            .id("command-palette-list")
            .w_full()
            .py_8()
            .px_4()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .child(
                Icon::new(I::Search)
                    .size_5()
                    .text_color(colors.muted_foreground),
            )
            .child(MutedText::new(if query.trim().is_empty() {
                "No commands available."
            } else {
                "No matching commands or books."
            }))
            .into_any_element()
    } else {
        div()
            .relative()
            .w_full()
            .max_h(px(360.))
            .overflow_hidden()
            .child(
                div()
                    .id("command-palette-list")
                    .w_full()
                    .max_h(px(360.))
                    .p_2()
                    .pr_4()
                    .overflow_y_scroll()
                    .track_scroll(&state.scroll_handle)
                    .children(items.iter().enumerate().map(|(idx, item)| {
                        let is_selected = idx == selected;
                        let action = item.action.clone();
                        let on_exec = on_execute.clone();
                        div()
                            .id(SharedString::from(format!("palette-item-{idx}")))
                            .w_full()
                            .mb_0p5()
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .cursor_pointer()
                            .when(is_selected, |el| el.bg(colors.accent))
                            .when(!is_selected, |el| {
                                el.hover(move |style| style.bg(colors.secondary))
                            })
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .when(!closing, |el| {
                                el.on_click(move |_, window, cx| {
                                    on_exec(action.clone(), window, cx)
                                })
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap_2p5()
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px_2()
                                            .py(px(2.))
                                            .rounded_sm()
                                            .border_1()
                                            .border_color(colors.border)
                                            .bg(if is_selected {
                                                colors.background
                                            } else {
                                                colors.secondary
                                            })
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(colors.muted_foreground)
                                            .child(item.category),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .gap_0p5()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(colors.foreground)
                                                    .truncate()
                                                    .child(item.title.clone()),
                                            )
                                            .when(!item.subtitle.is_empty(), |col| {
                                                col.child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(colors.muted_foreground)
                                                        .truncate()
                                                        .child(item.subtitle.clone()),
                                                )
                                            }),
                                    ),
                            )
                            .when_some(item.shortcut, |row, shortcut| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .px_2()
                                        .py(px(2.))
                                        .rounded_sm()
                                        .border_1()
                                        .border_color(colors.border)
                                        .bg(if is_selected {
                                            colors.background
                                        } else {
                                            colors.secondary
                                        })
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(colors.muted_foreground)
                                        .child(shortcut),
                                )
                            })
                    })),
            )
            .child(
                div().absolute().inset_0().child(
                    Scrollbar::vertical(&state.scroll_handle)
                        .id("command-palette-scrollbar")
                        .viewport_from_layout(),
                ),
            )
            .into_any_element()
    };

    let card = div()
        .id("command-palette-card")
        .key_context("CommandPalette")
        .w(px(560.))
        .max_w_full()
        .max_h_full()
        .rounded_xl()
        .border_1()
        .border_color(colors.border)
        .bg(colors.background)
        .shadow_lg()
        .overflow_hidden()
        .flex()
        .flex_col()
        .when(!closing, |el| {
            el.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        })
        .child(
            div()
                .p_3()
                .flex_shrink_0()
                .border_b_1()
                .border_color(colors.border)
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div().flex_1().min_w_0().child(
                        Input::new(&state.search_input)
                            .prefix(
                                Icon::new(I::Command)
                                    .size_4()
                                    .text_color(colors.muted_foreground),
                            )
                            .cleanable(true),
                    ),
                )
                .child(
                    div()
                        .id("command-palette-esc-badge")
                        .flex_shrink_0()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.secondary)
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.muted_foreground)
                        .cursor_pointer()
                        .hover(move |style| {
                            style
                                .bg(colors.secondary_hover)
                                .text_color(colors.foreground)
                        })
                        .when(!closing, |el| {
                            el.on_click(move |_, window, cx| on_close_esc(window, cx))
                        })
                        .child("Esc"),
                ),
        )
        .child(list_scroll)
        .with_animation(
            ("command-palette-card-anim", anim_gen),
            Animation::new(Duration::from_millis(if closing {
                PALETTE_EXIT_DURATION_MS
            } else {
                PALETTE_ENTER_DURATION_MS
            }))
            .with_easing(ease_out_cubic),
            move |el, delta| {
                let t = delta.clamp(0.0, 1.0);
                if closing {
                    el.mt(px(-20.0 * t)).opacity(1.0 - t)
                } else {
                    el.mt(px(-28.0 * (1.0 - t))).opacity(t)
                }
            },
        );

    let backdrop_dim = div()
        .id("command-palette-backdrop-dim")
        .absolute()
        .inset_0()
        .with_animation(
            ("command-palette-backdrop-anim", anim_gen),
            Animation::new(Duration::from_millis(if closing {
                PALETTE_EXIT_DURATION_MS
            } else {
                PALETTE_ENTER_DURATION_MS.saturating_sub(20)
            }))
            .with_easing(ease_out_cubic),
            move |el, delta| {
                let t = delta.clamp(0.0, 1.0);
                let alpha = if closing { 0.45 * (1.0 - t) } else { 0.45 * t };
                el.bg(hsla(0., 0., 0., alpha))
            },
        );

    div()
        .id("command-palette-backdrop")
        .absolute()
        .inset_0()
        .when(!closing, |el| {
            el.occlude()
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    on_close_backdrop(window, cx);
                })
        })
        .child(backdrop_dim)
        .child(
            div()
                .absolute()
                .inset_0()
                .px_4()
                .pt(px(56.))
                .pb_6()
                .flex()
                .flex_col()
                .items_center()
                .child(card),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        engine::typography::{ReadingPreset, TypographyConfig},
        model::Status,
    };
    use std::path::PathBuf;

    fn sample_book(id: &str, title: &str, author: &str, kind: &str, status: Status) -> Book {
        let mut book = Book::new(PathBuf::from(format!("/tmp/{id}.epub")));
        book.id = id.to_owned();
        book.title = title.to_owned();
        book.author = author.to_owned();
        book.kind = kind.to_owned();
        book.status = status;
        book.pages = if kind == "comic" { 180 } else { 0 };
        book
    }

    #[::core::prelude::v1::test]
    fn selection_navigation_wraps_cleanly() {
        assert_eq!(step_selection_up(0, 0), 0);
        assert_eq!(step_selection_down(0, 0), 0);

        assert_eq!(step_selection_up(0, 3), 2);
        assert_eq!(step_selection_up(2, 3), 1);
        assert_eq!(step_selection_up(1, 3), 0);
        assert_eq!(step_selection_up(9, 3), 2);

        assert_eq!(step_selection_down(0, 3), 1);
        assert_eq!(step_selection_down(1, 3), 2);
        assert_eq!(step_selection_down(2, 3), 0);
        assert_eq!(step_selection_down(9, 3), 0);
    }

    #[::core::prelude::v1::test]
    fn builds_contextual_commands_for_device_jobs_selection_presets_and_books() {
        let books = [
            sample_book("b1", "Dune", "Frank Herbert", "book", Status::Queued),
            sample_book(
                "c1",
                "Akira Vol. 1",
                "Katsuhiro Otomo",
                "comic",
                Status::Queued,
            ),
            sample_book(
                "done1",
                "Finished Novel",
                "Jane Doe",
                "book",
                Status::Complete,
            ),
        ];
        let presets = [SavedTypographyPreset::new(
            "Classic Novel",
            TypographyConfig::from_preset(ReadingPreset::Novel),
        )];
        let preset_id = presets[0].id.clone();

        let items = build_palette_items(&books, &presets, true, false, 2);
        let actions: Vec<&PaletteAction> = items.iter().map(|item| &item.action).collect();

        assert!(actions.contains(&&PaletteAction::BulkEditSelected));
        assert!(actions.contains(&&PaletteAction::ConvertAndCopyAll));
        assert!(actions.contains(&&PaletteAction::ConvertOnlyAll));
        assert!(!actions.contains(&&PaletteAction::CancelActiveJob));
        assert!(actions.contains(&&PaletteAction::BackupSdrs));
        assert!(actions.contains(&&PaletteAction::LoadHighlightsAndVocab));
        assert!(actions.contains(&&PaletteAction::EditPreset(preset_id)));
        assert!(actions.contains(&&PaletteAction::OpenBookDetails("b1".into())));
        assert!(actions.contains(&&PaletteAction::MatchBookMetadata("b1".into())));
        assert!(actions.contains(&&PaletteAction::PreviewBook("b1".into())));
        assert!(actions.contains(&&PaletteAction::PreviewComicBook("c1".into())));
        // Completed books are not editable, so no MatchBookMetadata action is emitted for done1
        assert!(actions.contains(&&PaletteAction::OpenBookDetails("done1".into())));
        assert!(actions.contains(&&PaletteAction::PreviewBook("done1".into())));
        assert!(!actions.contains(&&PaletteAction::MatchBookMetadata("done1".into())));

        // When device is offline, active job running, and nothing selected:
        let active_items = build_palette_items(&books, &presets, false, true, 0);
        let active_actions: Vec<&PaletteAction> =
            active_items.iter().map(|item| &item.action).collect();
        assert!(!active_actions.contains(&&PaletteAction::BulkEditSelected));
        assert!(active_actions.contains(&&PaletteAction::CancelActiveJob));
        assert!(!active_actions.contains(&&PaletteAction::ConvertAndCopyAll));
        assert!(!active_actions.contains(&&PaletteAction::BackupSdrs));
        assert!(!active_actions.contains(&&PaletteAction::LoadHighlightsAndVocab));
    }

    #[::core::prelude::v1::test]
    fn filters_multi_token_and_ranks_prefix_over_boundary_over_substring() {
        let items = [
            PaletteItem {
                title: "Sandunes".to_owned(),
                subtitle: "Substring match".to_owned(),
                category: "Book",
                shortcut: None,
                action: PaletteAction::OpenBookDetails("sub".into()),
            },
            PaletteItem {
                title: "Children of Dune".to_owned(),
                subtitle: "Word boundary match".to_owned(),
                category: "Book",
                shortcut: None,
                action: PaletteAction::OpenBookDetails("boundary".into()),
            },
            PaletteItem {
                title: "Dune Messiah".to_owned(),
                subtitle: "Prefix match".to_owned(),
                category: "Book",
                shortcut: None,
                action: PaletteAction::OpenBookDetails("prefix".into()),
            },
            PaletteItem {
                title: "Dune".to_owned(),
                subtitle: "Frank Herbert".to_owned(),
                category: "Book",
                shortcut: None,
                action: PaletteAction::OpenBookDetails("exact".into()),
            },
            PaletteItem {
                title: "Open Settings".to_owned(),
                subtitle: "Configure preferences".to_owned(),
                category: "Navigate",
                shortcut: Some(SHORTCUT_SETTINGS),
                action: PaletteAction::OpenSettings,
            },
        ];

        assert_eq!(filter_palette_items(&items, "   ").len(), items.len());

        let ranked = filter_palette_items(&items, "DUNE");
        let ranked_titles: Vec<&str> = ranked.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(
            ranked_titles,
            ["Dune", "Dune Messiah", "Children of Dune", "Sandunes"]
        );

        let multi = filter_palette_items(&items, "herbert book");
        assert_eq!(multi.len(), 1);
        assert_eq!(multi[0].title, "Dune");

        assert!(filter_palette_items(&items, "dune settings").is_empty());
    }

    #[::core::prelude::v1::test]
    fn ease_out_cubic_is_bounded_and_monotonic() {
        assert_eq!(ease_out_cubic(-0.5), 0.0);
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert_eq!(ease_out_cubic(1.0), 1.0);
        assert_eq!(ease_out_cubic(1.5), 1.0);
        let q1 = ease_out_cubic(0.25);
        let q2 = ease_out_cubic(0.50);
        let q3 = ease_out_cubic(0.75);
        assert!(q1 > 0.25 && q1 < q2 && q2 < q3 && q3 < 1.0);
    }
}
