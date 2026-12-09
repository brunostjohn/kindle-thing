//! PDF inspection, Print Replica KFX compilation, and reflowable PDF-to-KFX extraction.

mod inspect;
mod print_replica;
mod print_replica_nav;
mod print_replica_pages;
mod print_replica_thumbs;
mod reflow;
mod reflow_blocks;
mod reflow_chapters;
mod reflow_figures;
mod reflow_layout;
mod reflow_stream;
mod reflow_types;

#[cfg(test)]
mod tests;

pub use crate::pdf_lowlevel::{PdfFileIndex, PdfOutlineItem, PdfPageBox, PdfPageNodeInfo};
pub use inspect::{
    IndexedPdfInspection, PdfFullInspection, PdfInfo, PdfMetadata, PdfUiInspection,
    extract_pdf_cover_jpeg, inspect_pdf, inspect_pdf_for_ui, inspect_pdf_full,
    inspect_pdf_full_with_index, inspect_pdf_with_cover, parse_pdf_bytes,
};
pub use print_replica::{
    compile_pdf_to_kfx, compile_pdf_to_kfx_with_overrides,
    compile_pdf_to_kfx_with_overrides_and_cover,
};
pub use reflow::{
    compile_pdf_reflow_to_kfx_with_overrides, compile_pdf_reflow_to_kfx_with_sidecars,
    extract_pdf_text_as_book,
};

const SID_RAW_MEDIA: u32 = 417;
const SID_ENTITY_MAP: u32 = 419;
