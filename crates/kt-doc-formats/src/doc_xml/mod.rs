mod docx_parse;
mod docx_render;
mod fb2_inspect;
mod fb2_parse;
mod fb2_render;
mod odt_parse;
mod odt_render;
mod office_inspect;
mod xml_util;

#[cfg(test)]
mod tests;

pub use docx_parse::parse_docx_file;
pub use fb2_inspect::{inspect_fb2_file, inspect_fb2_zip_file};
pub use fb2_parse::{parse_fb2_file, parse_fb2_zip_file};
pub use odt_parse::parse_odt_file;
pub use office_inspect::{inspect_docx_file, inspect_odt_file};
