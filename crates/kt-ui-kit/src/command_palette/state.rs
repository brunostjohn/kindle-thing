use crate::window_vlist::scroll_handle_to_top;
use gpui_kit::{component::input::InputState, *};
use std::rc::Rc;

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

pub(super) fn ease_out_cubic(t: f32) -> f32 {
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
