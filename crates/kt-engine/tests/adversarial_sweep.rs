//! End-to-end adversarial 49-fixture conversion and invariant verification suite.
//!
//! Automatically runs whenever `adversarial-fixtures/` is present in the workspace,
//! main git worktree parent, or `KINDLE_THING_ADVERSARIAL_FIXTURES`. When `KSC_SWEEP_OUT`
//! is set, also emits `manifest.json`, converted `.kfx` books, and `.sdr` sidecars into
//! that directory for live Kindle Scribe Colorsoft (`ksc`) emulator verification.

#[path = "invariants/kfx_spec.rs"]
mod kfx_spec;

mod adversarial_sweep {
    pub mod group_comics_pdf;
    pub mod group_ebooks_hostile;
    pub mod helpers;
}

use adversarial_sweep::{group_comics_pdf, group_ebooks_hostile, helpers};

#[test]
fn adversarial_49_fixtures_convert_and_hold_invariants() {
    let Some(fixtures_root) = helpers::find_adversarial_fixtures_root() else {
        return;
    };

    let mut ctx = helpers::SweepContext::new(fixtures_root);
    group_comics_pdf::run_group_01_pdf_comics(&mut ctx);
    group_comics_pdf::run_group_02_comics_and_manga(&mut ctx);
    group_comics_pdf::run_group_05_comic_and_pdf_features(&mut ctx);
    group_ebooks_hostile::run_group_03_ebooks_all_formats(&mut ctx);
    group_ebooks_hostile::run_group_04_calibre_and_edge_cases(&mut ctx);
    group_ebooks_hostile::run_group_05_ebook_and_fxl_features(&mut ctx);
    group_ebooks_hostile::run_group_06_hostile_break_it(&mut ctx);
    ctx.finish();
}
