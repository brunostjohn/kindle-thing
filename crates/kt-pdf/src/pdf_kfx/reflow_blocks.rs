use super::reflow_types::{PdfBlock, PdfPageLayout, PdfVisualLine};
use kt_core::doc_format::NormalizedImage;
use std::collections::HashMap;

fn is_caption_line(text: &str) -> bool {
    let trimmed = text.trim();
    let lower = trimmed.to_ascii_lowercase();
    for prefix in [
        "figure ", "fig. ", "fig ", "table ", "tab. ", "plate ", "chart ", "diagram ", "listing ",
    ] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let r = rest.trim_start();
            if r.starts_with(|c: char| c.is_ascii_digit()) {
                return true;
            }
        }
    }
    lower.starts_with("figure:") || lower.starts_with("table:")
}

fn numbered_heading_level(text: &str) -> Option<u8> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.chars().count() >= 110 {
        return None;
    }
    if trimmed.ends_with('.') || trimmed.ends_with(',') || trimmed.ends_with(';') {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let mut i = 0usize;
    let mut parts = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i - start > 3 {
            return None;
        }
        parts += 1;
        if i < bytes.len() && bytes[i] == b'.' {
            i += 1;
        } else {
            break;
        }
    }
    if parts >= 2 && i < bytes.len() && bytes[i].is_ascii_whitespace() {
        let rest = trimmed[i..].trim_start();
        if rest.chars().next().is_some_and(char::is_uppercase) && rest.len() >= 3 {
            return Some(if parts >= 3 { 3 } else { 2 });
        }
    }
    let lower = trimmed.to_ascii_lowercase();
    for kw in ["chapter ", "section ", "part ", "appendix "] {
        if let Some(rest) = lower.strip_prefix(kw) {
            let r = rest.trim_start();
            if r.chars().next().is_some_and(|c| c.is_ascii_alphanumeric()) {
                return Some(2);
            }
        }
    }
    None
}

fn classify_heading_level(
    line: &PdfVisualLine,
    gap_above: Option<f64>,
    body_fs: f64,
    median_dy: f64,
) -> Option<u8> {
    let trimmed = line.text.trim();
    let char_len = trimmed.chars().count();
    if !(2..=120).contains(&char_len) || is_caption_line(trimmed) {
        return None;
    }
    let ends_sentence_like =
        trimmed.ends_with('.') || trimmed.ends_with(',') || trimmed.ends_with(';');
    if trimmed.starts_with('[') || trimmed.starts_with('•') {
        return None;
    }

    if line.font_size >= body_fs * 1.16 && !ends_sentence_like {
        if line.font_size >= body_fs * 1.45 {
            return Some(1);
        }
        if let Some(lvl) = numbered_heading_level(trimmed) {
            return Some(lvl);
        }
        return Some(2);
    }

    if let Some(lvl) = numbered_heading_level(trimmed)
        && (line.is_bold || gap_above.is_none_or(|g| g > median_dy * 1.15))
    {
        return Some(lvl);
    }

    if line.is_bold
        && char_len < 90
        && !ends_sentence_like
        && !trimmed.ends_with(':')
        && gap_above.is_none_or(|g| g > median_dy * 1.35)
    {
        return Some(2);
    }

    None
}

pub(super) fn ends_with_terminal_punctuation(text: &str) -> bool {
    let trimmed = text.trim_end();
    if trimmed.is_empty() {
        return false;
    }
    let stripped = trimmed.trim_end_matches(['"', '\'', '”', '’', ')', ']']);
    stripped.ends_with(['.', '!', '?', ':', '…'])
}

pub(super) fn starts_list_or_ref_marker(text: &str) -> bool {
    let trimmed = text.trim_start();
    if trimmed.starts_with(['•', '◦', '▪', '‣', '–', '—']) {
        return true;
    }
    if let Some(rest) = trimmed.strip_prefix('[')
        && let Some(close) = rest.find(']')
        && (1..=4).contains(&close)
        && rest[..close].bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    false
}

pub(super) fn join_wrapped_lines(acc: &mut String, next: &str) {
    let next_trimmed = next.trim();
    if next_trimmed.is_empty() {
        return;
    }
    if acc.is_empty() {
        acc.push_str(next_trimmed);
        return;
    }
    // Strip Unicode soft hyphen unconditionally when joining lines.
    if acc.ends_with('\u{00AD}') {
        acc.pop();
        acc.push_str(next_trimmed);
        return;
    }
    // Dehyphenate ASCII line-wrap hyphens (`col-` + `umn` -> `column`, `occu-` + `pying` -> `occupying`).
    if acc.ends_with('-') && !acc.ends_with("--") {
        let before = acc[..acc.len() - 1].chars().next_back();
        let next_first = next_trimmed.chars().next();
        if before.is_some_and(|c| c.is_ascii_alphabetic())
            && next_first.is_some_and(|c| c.is_ascii_lowercase())
        {
            acc.pop();
            acc.push_str(next_trimmed);
            return;
        }
    }
    if !acc.ends_with(char::is_whitespace) {
        acc.push(' ');
    }
    acc.push_str(next_trimmed);
}

pub(super) fn continues_across_page_boundary(prev_text: &str, next_text: &str) -> bool {
    let prev = prev_text.trim_end();
    let next = next_text.trim_start();
    if prev.is_empty() || next.is_empty() {
        return false;
    }
    if ends_with_terminal_punctuation(prev) {
        return false;
    }
    if starts_list_or_ref_marker(next) {
        return false;
    }
    if prev.ends_with('-') || prev.ends_with('\u{00AD}') {
        return next.chars().next().is_some_and(char::is_lowercase);
    }
    next.chars()
        .next()
        .is_some_and(|c| c.is_lowercase() || matches!(c, ',' | ';' | ')' | ']'))
}

fn normalize_heading_cmp(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = true;
    for ch in s.chars() {
        if ch == '&' {
            if !prev_space {
                out.push(' ');
            }
            out.push_str("and");
            prev_space = false;
        } else if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_owned()
}

pub(super) fn headings_match_for_dedup(outline_title: &str, page_heading: &str) -> bool {
    let norm_out = normalize_heading_cmp(outline_title);
    let norm_page = normalize_heading_cmp(page_heading);
    if norm_out.is_empty() || norm_page.is_empty() {
        return false;
    }
    norm_page == norm_out || norm_page.starts_with(&norm_out) || norm_out.starts_with(&norm_page)
}

pub(super) fn reconstruct_page_blocks(
    page: &PdfPageLayout,
    page_idx: usize,
    body_fs: f64,
    median_dy: f64,
    book_images: &mut Vec<NormalizedImage>,
) -> Vec<PdfBlock> {
    // Per-column body left margin (25th percentile) and normal line char length (75th percentile).
    let mut col_stats: HashMap<u8, (f64, f64)> = HashMap::new();
    for col in [0u8, 1u8] {
        let mut xs: Vec<f64> = Vec::new();
        let mut lens: Vec<usize> = Vec::new();
        for l in &page.lines {
            if l.column == col && (l.font_size - body_fs).abs() <= body_fs * 0.16 {
                xs.push(l.x);
                lens.push(l.text.chars().count());
            }
        }
        if !xs.is_empty() {
            xs.sort_by(f64::total_cmp);
            lens.sort_unstable();
            let left_margin = xs[xs.len() / 4];
            let normal_len = lens[(lens.len() * 3) / 4] as f64;
            col_stats.insert(col, (left_margin, normal_len));
        }
    }

    // Register extracted figures as book images and keep them sorted by y_bottom descending.
    let mut pending_figs: Vec<(f64, f64, String)> = Vec::with_capacity(page.figures.len());
    for (fig_idx, fig) in page.figures.iter().enumerate() {
        let href = format!("images/pdf_fig_{page_idx}_{fig_idx}.jpg");
        book_images.push(NormalizedImage {
            href: href.clone(),
            mime: "image/jpeg".into(),
            bytes: fig.jpeg_bytes.clone(),
        });
        pending_figs.push((fig.y_top, fig.y_bottom, href));
    }
    pending_figs.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut next_fig = 0usize;

    let mut raw_blocks: Vec<PdfBlock> = Vec::new();
    let mut prev_line: Option<&PdfVisualLine> = None;

    for line in &page.lines {
        let mut inserted_fig_before = false;
        while next_fig < pending_figs.len() && pending_figs[next_fig].1 >= line.y - 4.0 {
            let href = pending_figs[next_fig].2.clone();
            raw_blocks.push(PdfBlock::Figure {
                href,
                alt: "Figure".into(),
                caption: None,
            });
            next_fig += 1;
            inserted_fig_before = true;
        }

        let gap_above = prev_line
            .filter(|p| p.column == line.column && !inserted_fig_before)
            .map(|p| p.y - line.y);

        // 1. Caption line (`Figure N:`, `Table N:`, etc.) — never merge into surrounding prose.
        if is_caption_line(&line.text) {
            raw_blocks.push(PdfBlock::Caption {
                text: line.text.clone(),
            });
            prev_line = Some(line);
            continue;
        }

        if let Some(PdfBlock::Caption { text: cap_text }) = raw_blocks.last_mut()
            && let Some(prev) = prev_line
            && !inserted_fig_before
            && prev.column == line.column
            && let Some(dy) = gap_above
            && dy > 0.0
            && dy <= median_dy * 1.25
            && (line.font_size - prev.font_size).abs() <= 0.8
            && line.font_size < body_fs * 0.96
        {
            join_wrapped_lines(cap_text, &line.text);
            prev_line = Some(line);
            continue;
        }

        // 2. Heading classification (`<h1>`, `<h2>`, `<h3>`).
        if let Some(level) = classify_heading_level(line, gap_above, body_fs, median_dy) {
            if let Some(PdfBlock::Heading {
                level: prev_lvl,
                text: prev_h,
            }) = raw_blocks.last_mut()
                && *prev_lvl == level
                && let Some(prev) = prev_line
                && !inserted_fig_before
                && prev.column == line.column
                && (prev.font_size - line.font_size).abs() <= 0.8
                && let Some(dy) = gap_above
                && dy > 0.0
                && dy <= line.font_size * 1.45
            {
                join_wrapped_lines(prev_h, &line.text);
                prev_line = Some(line);
                continue;
            }
            raw_blocks.push(PdfBlock::Heading {
                level,
                text: line.text.clone(),
            });
            prev_line = Some(line);
            continue;
        }

        // 3. Body prose line: decide whether to merge with preceding Paragraph or start a new one.
        let (left_margin, normal_len) = col_stats
            .get(&line.column)
            .copied()
            .unwrap_or((line.x, 70.0));
        let indented = line.x > left_margin + body_fs * 0.75;

        let mut should_break = true;
        if let Some(PdfBlock::Paragraph {
            text: cur_para,
            is_italic_only,
            ..
        }) = raw_blocks.last_mut()
            && let Some(prev) = prev_line
            && !inserted_fig_before
        {
            let same_col = prev.column == line.column;
            if same_col {
                let dy = prev.y - line.y;
                let gap_break = dy > median_dy * 1.38 || dy < -body_fs * 0.5;
                let fs_break = (line.font_size - prev.font_size).abs() > body_fs * 0.12;
                let prev_len = prev.text.chars().count() as f64;
                let short_sentence_break = normal_len >= 35.0
                    && prev_len < normal_len * 0.72
                    && ends_with_terminal_punctuation(&prev.text);
                let list_break = starts_list_or_ref_marker(&line.text)
                    && (ends_with_terminal_punctuation(&prev.text)
                        || (normal_len >= 35.0 && prev_len < normal_len * 0.85));
                let indent_break = indented;

                if !gap_break && !fs_break && !short_sentence_break && !indent_break && !list_break
                {
                    join_wrapped_lines(cur_para, &line.text);
                    if !line.is_italic {
                        *is_italic_only = false;
                    }
                    should_break = false;
                }
            } else if !indented && continues_across_page_boundary(cur_para, &line.text) {
                join_wrapped_lines(cur_para, &line.text);
                if !line.is_italic {
                    *is_italic_only = false;
                }
                should_break = false;
            }
        }

        if should_break {
            raw_blocks.push(PdfBlock::Paragraph {
                text: line.text.clone(),
                indented,
                is_italic_only: line.is_italic,
            });
        }
        prev_line = Some(line);
    }

    while next_fig < pending_figs.len() {
        let href = pending_figs[next_fig].2.clone();
        raw_blocks.push(PdfBlock::Figure {
            href,
            alt: "Figure".into(),
            caption: None,
        });
        next_fig += 1;
    }

    // Pair adjacent Figure + Caption blocks into a single semantic `<figure><img/><figcaption/></figure>`.
    let mut blocks: Vec<PdfBlock> = Vec::with_capacity(raw_blocks.len());
    let mut iter = raw_blocks.into_iter().peekable();
    while let Some(blk) = iter.next() {
        match blk {
            PdfBlock::Figure {
                href,
                alt,
                caption: None,
            } => {
                if matches!(iter.peek(), Some(PdfBlock::Caption { .. }))
                    && let Some(PdfBlock::Caption { text: cap }) = iter.next()
                {
                    blocks.push(PdfBlock::Figure {
                        href,
                        alt: cap.clone(),
                        caption: Some(cap),
                    });
                    continue;
                }
                blocks.push(PdfBlock::Figure {
                    href,
                    alt,
                    caption: None,
                });
            }
            PdfBlock::Caption { text: cap } => {
                if matches!(iter.peek(), Some(PdfBlock::Figure { caption: None, .. }))
                    && let Some(PdfBlock::Figure { href, .. }) = iter.next()
                {
                    blocks.push(PdfBlock::Figure {
                        href,
                        alt: cap.clone(),
                        caption: Some(cap),
                    });
                    continue;
                }
                blocks.push(PdfBlock::Caption { text: cap });
            }
            other => blocks.push(other),
        }
    }

    blocks
}
