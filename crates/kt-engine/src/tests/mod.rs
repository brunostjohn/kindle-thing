//! Integration and unit test suite for `kt-engine` and all re-exported backend pipelines.

mod comic_archives;
mod comic_basics;
mod comic_cbr_cb7_and_spool;
mod comic_detection_and_scan;
mod comic_image_filters;
mod device_manager_and_ums;
mod device_mtp;
mod doc_formats_all;
mod doc_formats_builders;
mod engine_cancellation_and_fake;
mod engine_ipc_and_preview;
mod engine_usb_pipeline;
mod epub_cjk_and_typography;
mod epub_core;
mod epub_full_featured;
mod epub_full_featured_fixture;
mod epub_routing_and_mobi;
mod fake_session;
mod kfx_audit;
mod kfx_audit_checks;
mod metadata_and_calibre;
mod pdf_comic_and_reflow;
mod progress_reporting;
mod series_plugboard;

use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub(super) fn fixtures_dir() -> PathBuf {
    kt_core::fs_util::workspace_fixtures_dir()
}

pub(super) fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kindle-thing-{label}-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

pub(super) fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir(&path, &target);
        } else {
            fs::copy(&path, &target).unwrap();
        }
    }
}
