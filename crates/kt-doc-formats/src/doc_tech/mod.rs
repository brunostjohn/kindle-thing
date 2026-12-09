mod asciidoc;
mod latex;
mod latex_helpers;
mod latex_inline;
mod org;

pub use asciidoc::{parse_asciidoc_file, parse_asciidoc_str};
pub use latex::{parse_latex_file, parse_latex_str};
pub use org::{parse_org_file, parse_org_str};

use crate::doc_formats::xml_escape;

pub(super) fn format_code_pre_html(code: &str, lang: Option<&str>) -> String {
    if let Some(l) = lang.map(str::trim).filter(|l| {
        !l.is_empty()
            && l.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '#' | '-' | '_'))
    }) {
        format!(
            "<pre><code class=\"language-{}\">{}</code></pre>\n",
            xml_escape(&l.to_ascii_lowercase()),
            xml_escape(code)
        )
    } else {
        format!("<pre><code>{}</code></pre>\n", xml_escape(code))
    }
}

#[cfg(test)]
mod tests;
