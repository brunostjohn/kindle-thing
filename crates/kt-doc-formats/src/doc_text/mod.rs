mod html;
mod latex_math;
mod markdown;
mod markdown_inline;
mod rtf;
mod rtf_state;
mod txt;

pub use html::{parse_html_file, parse_html_str};
pub use latex_math::latex_math_to_mathml;
pub use markdown::{parse_markdown_file, parse_markdown_str};
pub use markdown_inline::register_local_or_data_image;
pub use rtf::{parse_rtf_bytes, parse_rtf_file};
pub use txt::{parse_txt_file, parse_txt_str};

#[cfg(test)]
mod tests;
