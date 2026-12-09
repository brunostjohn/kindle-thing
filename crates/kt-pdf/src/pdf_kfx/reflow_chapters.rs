use super::{
    inspect::PdfMetadata,
    reflow_blocks::{
        continues_across_page_boundary, ends_with_terminal_punctuation, headings_match_for_dedup,
        join_wrapped_lines, starts_list_or_ref_marker,
    },
    reflow_types::PdfBlock,
};
use kt_core::{doc_format::NormalizedChapter, text::xml_escape};

/// Partition extracted page blocks by PDF `/Outlines` bookmarks (or ~10-page sections),
/// merge sentences split across page boundaries, deduplicate chapter headings, and emit XHTML.
pub(super) fn build_reflow_chapters(
    meta: &PdfMetadata,
    page_blocks: &mut [Vec<PdfBlock>],
) -> Vec<NormalizedChapter> {
    let mut chapter_starts: Vec<(usize, String)> = Vec::new();
    for item in &meta.outlines {
        if item.page_index < page_blocks.len()
            && !chapter_starts
                .iter()
                .any(|(idx, _)| *idx == item.page_index)
        {
            chapter_starts.push((item.page_index, item.title.clone()));
        }
    }
    chapter_starts.sort_by_key(|(idx, _)| *idx);
    if chapter_starts.is_empty() {
        let chunk = 10usize;
        for start in (0..page_blocks.len()).step_by(chunk) {
            let label = if page_blocks.len() <= chunk {
                meta.title.clone()
            } else {
                format!(
                    "Pages {}–{}",
                    start + 1,
                    (start + chunk).min(page_blocks.len())
                )
            };
            chapter_starts.push((start, label));
        }
    } else if chapter_starts[0].0 > 0 {
        chapter_starts.insert(0, (0, meta.title.clone()));
    }

    let mut chapters: Vec<NormalizedChapter> = Vec::with_capacity(chapter_starts.len());
    for (ci, (start_idx, ch_title)) in chapter_starts.iter().enumerate() {
        let end_idx = chapter_starts
            .get(ci + 1)
            .map(|(next, _)| *next)
            .unwrap_or(page_blocks.len());

        let mut blocks: Vec<PdfBlock> = Vec::new();
        for p_slot in &mut page_blocks[*start_idx..end_idx] {
            let mut p_blks = std::mem::take(p_slot).into_iter();
            if let Some(first_blk) = p_blks.next() {
                if let (
                    Some(PdfBlock::Paragraph {
                        text: prev_text,
                        is_italic_only: prev_italic,
                        ..
                    }),
                    PdfBlock::Paragraph {
                        text: next_text,
                        indented: false,
                        is_italic_only: next_italic,
                    },
                ) = (blocks.last_mut(), &first_blk)
                    && continues_across_page_boundary(prev_text, next_text)
                {
                    join_wrapped_lines(prev_text, next_text);
                    if !*next_italic {
                        *prev_italic = false;
                    }
                } else {
                    blocks.push(first_blk);
                }
            }
            blocks.extend(p_blks);
        }

        if blocks.is_empty() {
            continue;
        }

        let mut effective_h1 = ch_title.clone();
        let mut byline_until_idx: Option<usize> = None;

        let front_matter_outline_idx = if ci == 0
            && matches!(blocks.first(), Some(PdfBlock::Heading { level: 1, .. }))
        {
            blocks
                .iter()
                .enumerate()
                .skip(1)
                .take(3)
                .find_map(|(idx, b)| match b {
                    PdfBlock::Heading { text, .. } if headings_match_for_dedup(ch_title, text) => {
                        Some(idx)
                    }
                    _ => None,
                })
        } else {
            None
        };

        if let Some(sec_idx) = front_matter_outline_idx {
            if let PdfBlock::Heading { text, .. } = blocks.remove(0) {
                effective_h1 = text;
            }
            byline_until_idx = Some(sec_idx.saturating_sub(1));
        } else if let Some(first_blk) = blocks.first() {
            let matches_outline = match first_blk {
                PdfBlock::Heading { text, .. } => headings_match_for_dedup(ch_title, text),
                PdfBlock::Paragraph { text, .. }
                    if text.chars().count() < 110 && !ends_with_terminal_punctuation(text) =>
                {
                    headings_match_for_dedup(ch_title, text)
                }
                _ => false,
            };
            if matches_outline {
                let removed = blocks.remove(0);
                let first_text = match removed {
                    PdfBlock::Heading { text, .. } | PdfBlock::Paragraph { text, .. } => text,
                    _ => String::new(),
                };
                if first_text.len() >= ch_title.len() {
                    effective_h1 = first_text;
                }
            }
        }

        let mut body = format!("<h1>{}</h1>\n", xml_escape(&effective_h1));
        let mut emitted_chapter_lead = false;
        let mut has_body_content = false;

        for (b_idx, blk) in blocks.into_iter().enumerate() {
            match blk {
                PdfBlock::Heading { level, text } => {
                    let tag = if level >= 3 { "h3" } else { "h2" };
                    body.push_str(&format!("<{tag}>{}</{tag}>\n", xml_escape(&text)));
                    has_body_content = true;
                }
                PdfBlock::Caption { text } => {
                    body.push_str(&format!(
                        "<p class=\"pdf-caption\">{}</p>\n",
                        xml_escape(&text)
                    ));
                    has_body_content = true;
                }
                PdfBlock::Figure { href, alt, caption } => {
                    body.push_str("<figure><img src=\"");
                    body.push_str(&xml_escape(&href));
                    body.push_str("\" alt=\"");
                    body.push_str(&xml_escape(&alt));
                    body.push_str("\"/>");
                    if let Some(cap) = caption {
                        body.push_str("<figcaption>");
                        body.push_str(&xml_escape(&cap));
                        body.push_str("</figcaption>");
                    }
                    body.push_str("</figure>\n");
                    has_body_content = true;
                }
                PdfBlock::Paragraph {
                    text,
                    is_italic_only,
                    ..
                } => {
                    let is_byline = byline_until_idx.is_some_and(|lim| b_idx < lim);
                    if is_byline {
                        body.push_str(&format!(
                            "<p class=\"pdf-byline\">{}</p>\n",
                            xml_escape(&text)
                        ));
                    } else if !emitted_chapter_lead
                        && !is_italic_only
                        && text.chars().count() >= 30
                        && !starts_list_or_ref_marker(&text)
                        && text.chars().next().is_some_and(char::is_alphabetic)
                    {
                        body.push_str(&format!(
                            "<p class=\"chapter-lead\">{}</p>\n",
                            xml_escape(&text)
                        ));
                        emitted_chapter_lead = true;
                    } else {
                        body.push_str(&format!("<p>{}</p>\n", xml_escape(&text)));
                    }
                    has_body_content = true;
                }
            }
        }

        if has_body_content {
            let nav_title = if ci == 0 && front_matter_outline_idx.is_some() {
                ch_title.clone()
            } else {
                effective_h1
            };
            chapters.push(NormalizedChapter {
                title: nav_title,
                href: format!("ch{}.xhtml", chapters.len()),
                body_xhtml: body,
            });
        }
    }
    chapters
}
