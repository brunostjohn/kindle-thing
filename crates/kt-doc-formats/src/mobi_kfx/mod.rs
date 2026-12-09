mod chapters;
mod compile;
mod extract;
mod html_scan;
mod pdb;

pub use compile::{
    compile_mobi_to_kfx_with_overrides, compile_mobi_to_kfx_with_sidecars,
    write_extracted_mobi_as_epub,
};
pub use extract::extract_mobi_content;
pub use pdb::decompress_palmdoc;

#[derive(Clone, Debug)]
pub struct ExtractedMobi {
    pub title: String,
    pub authors: Vec<String>,
    pub publisher: Option<String>,
    pub description: Option<String>,
    pub issue_date: Option<String>,
    pub language: String,
    pub chapters: Vec<(String, String)>,
    pub images: Vec<(String, Vec<u8>)>,
    pub cover_image_name: Option<String>,
}

#[cfg(test)]
mod tests;
