//! Engine orchestration crate and unified facade over all Kindle Thing backend crates.

pub use kt_books::{books, merger, splitter};
pub use kt_core::fs_util::app_data;
pub use kt_core::progress;
pub use kt_device::{auto_group, clippings, device, pdoc_upgrade, sdr_backup, sdr_progress, vocab};
pub use kt_doc_formats::{doc_formats, doc_tech, doc_text, doc_xml, mobi_kfx};
pub use kt_epub::{dictionary, epub_kfx, epub_rich, fixed_epub, kfx_extras, syntax, typography};
pub use kt_ion as ion;
pub use kt_kfx::{dual_reading, kfx, kfx_comic};
pub use kt_kvg::{kvg, kvg_math_font};
pub use kt_media::{
    archives, covers, fast_jpeg, filters, gpu, images, panels, spread_stitch, tiles,
};
pub use kt_metadata as metadata;
pub use kt_online::{calibre, comics_online, downloads, web_article, zlibrary};
pub use kt_pdf::{pdf_comic, pdf_kfx};
pub use kt_preview::{book_preview, preview};
pub use kt_sidecars as sidecars;

#[cfg(feature = "fake-ui")]
pub mod fake;

mod cancel;
mod event;
mod fast_lane;
mod fast_lane_tasks;
mod inspect_pool;
mod logging;
mod online_bridge;
mod preview_mailbox;
mod request;
mod usb_copy;
mod usb_watcher;
mod usb_worker;
mod worker;
mod worker_dispatch;
mod worker_tasks;

#[cfg(test)]
mod tests;

pub use event::{Event, Stage};
pub use request::{ErrorScope, Request};
pub use worker::Engine;
