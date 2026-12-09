mod ascii;
mod css_apply;
mod css_props;
mod fonts_notes;
mod metadata;
mod nav;
#[cfg(test)]
mod tests;

pub use ascii::{
    contains_ascii_ignore_case, ends_with_ascii_ignore_case, find_ascii_ignore_case,
    starts_with_ascii_ignore_case, strip_important, strip_suffix_ascii_ignore_case,
    with_ascii_lower,
};
pub use css_apply::apply_rich_css_declaration;
pub use css_props::{
    BorderStyleSpec, RichCssProps, ShadowSpec, merge_rich_css, merge_rich_css_opt,
    parse_css_color_argb, parse_rich_css_declarations,
};
pub use fonts_notes::{
    EmbeddedFont, FontFaceSpec, FootnoteRole, RubySegment, classify_footnote_target,
    extract_font_face_declarations, is_footnote_ref_link, language_reflow_features,
    load_embedded_fonts, parse_ruby_dom,
};
pub use metadata::{RichEpubMetadata, parse_opf_rich_metadata};
pub use nav::{
    LandmarkEntry, LandmarkKind, NavLinkEntry, infer_start_of_content_doc, parse_landmarks,
    parse_landmarks_from_dom, parse_nav_list_entries, parse_nav_list_entries_from_dom,
    parse_page_list, parse_page_list_from_ncx_doc,
};
