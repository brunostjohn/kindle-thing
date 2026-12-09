mod compile;
mod dom;
mod manifest;
#[cfg(test)]
mod tests;

pub use compile::compile_fixed_layout_epub_to_kfx;

#[allow(dead_code)]
pub fn is_fixed_layout_epub_opf(opf_doc: &roxmltree::Document<'_>) -> bool {
    crate::epub_rich::parse_opf_rich_metadata(opf_doc).is_fixed_layout
}
