#[cfg(feature = "fake-ui")]
use std::path::PathBuf;
use std::{collections::HashMap, rc::Rc};

pub(super) const MAX_IN_FLIGHT_INSPECTS: usize = 4;
pub(super) const MAX_REMOTE_COVER_CACHE: usize = 256;

pub(super) type BookTocCacheEntry = (
    Vec<crate::engine::typography::TocEntry>,
    Option<crate::engine::typography::LiveBookExcerpt>,
);

pub(super) struct VirtualListCache {
    pub(super) indices: Rc<Vec<usize>>,
    /// Per-row height class: `0` = standard row, `1` = tall/active row.
    pub(super) item_kinds: Rc<Vec<u8>>,
    pub(super) dirty: bool,
}

impl VirtualListCache {
    pub(super) fn new() -> Self {
        Self {
            indices: Rc::new(Vec::new()),
            item_kinds: Rc::new(Vec::new()),
            dirty: true,
        }
    }

    pub(super) fn invalidate(&mut self) {
        self.dirty = true;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EngineState {
    Starting,
    Ready,
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DeviceAction {
    Connecting,
    Ejecting,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum DeviceProgressFilter {
    #[default]
    All,
    Reading,
    Finished,
}

impl DeviceProgressFilter {
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Reading => "Reading",
            Self::Finished => "Finished",
        }
    }
}

#[cfg(feature = "fake-ui")]
pub(super) struct FakeSandboxGuard(pub(super) PathBuf);

#[cfg(feature = "fake-ui")]
impl Drop for FakeSandboxGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(super) const SELECTION_BAR_ENTER_MS: u64 = 180;
pub(super) const SELECTION_BAR_EXIT_MS: u64 = 150;
pub(super) const SELECTION_BAR_EXIT_UNMOUNT_MS: u64 = 165;

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct DeviceBooksStats {
    pub(super) reprocessable_total: usize,
    pub(super) finished_total: usize,
    pub(super) finished_bytes: u64,
    pub(super) kfx_editable_total: usize,
    pub(super) pdoc_total: usize,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum SelectionBarSnapshot {
    Queue {
        count: usize,
        eligible_copy: bool,
        needs_convert: bool,
        editable_count: usize,
        editable_books: usize,
        can_merge: bool,
        failed_count: usize,
        removable_count: usize,
    },
    Completed {
        count: usize,
    },
    Device {
        count: usize,
        reprocessable_count: usize,
        pdoc_count: usize,
    },
    Calibre {
        count: usize,
    },
}

#[derive(Default)]
pub(super) struct SelectionBarAnimState {
    pub(super) bar_id: Option<&'static str>,
    pub(super) open: bool,
    pub(super) closing: bool,
    pub(super) anim_gen: u64,
    pub(super) snapshot: Option<SelectionBarSnapshot>,
}

pub(super) fn is_device_book_reprocessable(entry: &crate::engine::device::RemoteBookEntry) -> bool {
    !entry.is_drm_protected
        && (entry.is_comic
            || entry.format.eq_ignore_ascii_case("EPUB")
            || entry.format.eq_ignore_ascii_case("PDF")
            || entry.format.eq_ignore_ascii_case("AZW3")
            || entry.format.eq_ignore_ascii_case("MOBI")
            || entry.format.eq_ignore_ascii_case("AZW")
            || entry.format.eq_ignore_ascii_case("PRC")
            || entry.format.eq_ignore_ascii_case("TXT"))
}

pub(super) fn coalesce_engine_events(
    events: Vec<crate::engine::Event>,
) -> Vec<crate::engine::Event> {
    use crate::engine::Event;
    if events.len() <= 1 {
        return events;
    }
    let last_dl_idx = events
        .iter()
        .rposition(|e| matches!(e, Event::DownloadQueueUpdated { .. }));
    let last_task_progress_idx = events
        .iter()
        .rposition(|e| matches!(e, Event::TaskProgress { .. }));
    let mut last_search_idx: HashMap<u64, usize> = HashMap::new();
    for (i, ev) in events.iter().enumerate() {
        if let Event::OnlineSearchReady { results } = ev {
            last_search_idx.insert(results.search_id, i);
        }
    }
    // For Progress events, drop an earlier Progress for `id` if a later Progress for `id`
    // appears before any non-Progress event for that `id`.
    let mut keep = vec![true; events.len()];
    let mut last_progress_by_id: HashMap<&str, usize> = HashMap::new();
    for (i, ev) in events.iter().enumerate() {
        match ev {
            Event::Progress { id, .. } => {
                if let Some(prev_i) = last_progress_by_id.insert(id.as_str(), i) {
                    keep[prev_i] = false;
                }
            }
            Event::Converted { id, .. }
            | Event::Finished { id, .. }
            | Event::Cancelled { id }
            | Event::Inspected { id, .. } => {
                last_progress_by_id.remove(id.as_str());
            }
            Event::Error { id: Some(id), .. } => {
                last_progress_by_id.remove(id.as_str());
            }
            _ => {}
        }
    }
    let mut out = Vec::with_capacity(events.len());
    for (i, ev) in events.into_iter().enumerate() {
        if !keep[i] {
            continue;
        }
        if matches!(ev, Event::DownloadQueueUpdated { .. }) && Some(i) != last_dl_idx {
            continue;
        }
        if matches!(ev, Event::TaskProgress { .. }) && Some(i) != last_task_progress_idx {
            continue;
        }
        if let Event::OnlineSearchReady { ref results } = ev
            && last_search_idx.get(&results.search_id).copied() != Some(i)
        {
            continue;
        }
        out.push(ev);
    }
    out
}
