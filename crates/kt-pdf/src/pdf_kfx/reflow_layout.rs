use super::reflow_types::{PdfPageLayout, PdfTextSpan, PdfVisualLine};
use std::collections::{HashMap, HashSet};

fn group_spans_into_lines(mut spans: Vec<PdfTextSpan>, column: u8) -> Vec<PdfVisualLine> {
    if spans.is_empty() {
        return Vec::new();
    }
    // Sort top-to-bottom (`y` descending), then left-to-right (`x` ascending).
    spans.sort_by(|a, b| b.y.total_cmp(&a.y).then_with(|| a.x.total_cmp(&b.x)));

    let mut groups: Vec<Vec<PdfTextSpan>> = Vec::new();
    let mut group_ys: Vec<(f64, f64)> = Vec::new(); // (anchor_y, max_fs)
    for span in spans {
        let mut matched_idx: Option<usize> = None;
        for idx in (0..groups.len()).rev() {
            let (gy, gfs) = group_ys[idx];
            let tol = 0.35 * gfs.max(span.font_size);
            if (span.y - gy).abs() <= tol {
                matched_idx = Some(idx);
                break;
            }
            if gy - span.y > 4.0 * gfs.max(span.font_size) {
                break;
            }
        }
        if let Some(idx) = matched_idx {
            let (gy, gfs) = &mut group_ys[idx];
            *gfs = gfs.max(span.font_size);
            let n = groups[idx].len() as f64;
            *gy = (*gy * n + span.y) / (n + 1.0);
            groups[idx].push(span);
        } else {
            group_ys.push((span.y, span.font_size));
            groups.push(vec![span]);
        }
    }

    let mut lines: Vec<PdfVisualLine> = Vec::with_capacity(groups.len());
    for (mut grp, (anchor_y, _)) in groups.into_iter().zip(group_ys) {
        grp.sort_by(|a, b| a.x.total_cmp(&b.x));
        let mut text = String::new();
        let mut prev_end_x = 0.0_f64;
        let mut prev_fs = 11.0_f64;
        let mut total_chars = 0usize;
        let mut bold_chars = 0usize;
        let mut italic_chars = 0usize;
        let mut weighted_fs = 0.0_f64;
        let mut min_x = f64::INFINITY;

        for (si, sp) in grp.into_iter().enumerate() {
            let trimmed_start = sp.text.trim_start_matches(['\r', '\n']);
            let trimmed_end = trimmed_start.trim_end_matches(['\r', '\n']);
            if trimmed_end.is_empty() {
                continue;
            }
            if si > 0 && !text.is_empty() {
                let gap = sp.x - prev_end_x;
                let fs_ref = prev_fs.min(sp.font_size).max(4.0);
                let space_thresh = 0.20 * fs_ref;
                if gap > space_thresh
                    && !text.ends_with(char::is_whitespace)
                    && !trimmed_end.starts_with(char::is_whitespace)
                {
                    text.push(' ');
                    text.push_str(trimmed_end);
                } else if text.ends_with(char::is_whitespace)
                    && trimmed_end.starts_with(char::is_whitespace)
                {
                    text.push_str(trimmed_end.trim_start());
                } else {
                    text.push_str(trimmed_end);
                }
            } else {
                text.push_str(trimmed_end);
            }
            let non_ws = trimmed_end.chars().filter(|c| !c.is_whitespace()).count();
            total_chars += non_ws;
            if sp.is_bold {
                bold_chars += non_ws;
            }
            if sp.is_italic {
                italic_chars += non_ws;
            }
            weighted_fs += sp.font_size * (non_ws.max(1) as f64);
            min_x = min_x.min(sp.x);
            prev_end_x = sp.end_x;
            prev_fs = sp.font_size;
        }

        let cleaned: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if cleaned.is_empty() {
            continue;
        }
        let avg_fs = if total_chars > 0 {
            weighted_fs / (total_chars as f64)
        } else {
            prev_fs
        };
        lines.push(PdfVisualLine {
            x: if min_x.is_finite() { min_x } else { 0.0 },
            y: anchor_y,
            font_size: avg_fs,
            is_bold: total_chars > 0 && bold_chars * 2 >= total_chars,
            is_italic: total_chars > 0 && italic_chars * 2 >= total_chars,
            text: cleaned,
            column,
        });
    }

    lines.sort_by(|a, b| b.y.total_cmp(&a.y).then_with(|| a.x.total_cmp(&b.x)));
    lines
}

pub(super) fn build_visual_lines(
    spans: Vec<PdfTextSpan>,
    page_w: f64,
    page_h: f64,
) -> Vec<PdfVisualLine> {
    if spans.is_empty() {
        return Vec::new();
    }

    // Detect clean two-column academic page layout by testing candidate vertical gutters
    // in the central 42%..58% band of the page.
    let top_band = page_h * 0.88;
    let bot_band = page_h * 0.12;
    let mut best_gutter: Option<(f64, usize)> = None;
    for step in 0..=16 {
        let mid = page_w * (0.42 + (step as f64) * 0.01);
        let mut left_cnt = 0usize;
        let mut right_cnt = 0usize;
        let mut crossing_cnt = 0usize;
        for sp in &spans {
            if sp.y >= top_band || sp.y <= bot_band {
                continue;
            }
            let w = (sp.end_x - sp.x).max(0.0);
            if w > page_w * 0.56 {
                continue;
            }
            if sp.end_x <= mid + 4.0 {
                left_cnt += 1;
            } else if sp.x >= mid - 4.0 {
                right_cnt += 1;
            } else {
                crossing_cnt += 1;
            }
        }
        let body_total = left_cnt + right_cnt + crossing_cnt;
        if left_cnt >= 5
            && right_cnt >= 5
            && body_total >= 10
            && crossing_cnt * 100 <= body_total * 12
            && best_gutter.is_none_or(|(_, prev_cross)| crossing_cnt < prev_cross)
        {
            best_gutter = Some((mid, crossing_cnt));
        }
    }

    if let Some((mid, _)) = best_gutter {
        let mut top_spans = Vec::new();
        let mut left_spans = Vec::new();
        let mut right_spans = Vec::new();
        let mut bot_spans = Vec::new();

        // Find the vertical range of the two-column body region.
        let mut col_top_y = f64::NEG_INFINITY;
        let mut col_bot_y = f64::INFINITY;
        for sp in &spans {
            if sp.y >= top_band || sp.y <= bot_band {
                continue;
            }
            let w = (sp.end_x - sp.x).max(0.0);
            if w <= page_w * 0.52 && (sp.end_x <= mid + 4.0 || sp.x >= mid - 4.0) {
                col_top_y = col_top_y.max(sp.y);
                col_bot_y = col_bot_y.min(sp.y);
            }
        }

        for sp in spans {
            let crosses = sp.x < mid - 4.0 && sp.end_x > mid + 4.0;
            if sp.y > col_top_y + 4.0 || (crosses && sp.y >= (col_top_y + col_bot_y) * 0.5) {
                top_spans.push(sp);
            } else if sp.y < col_bot_y - 4.0 || crosses {
                bot_spans.push(sp);
            } else if sp.x < mid {
                left_spans.push(sp);
            } else {
                right_spans.push(sp);
            }
        }

        let mut lines = group_spans_into_lines(top_spans, 0);
        lines.extend(group_spans_into_lines(left_spans, 0));
        lines.extend(group_spans_into_lines(right_spans, 1));
        lines.extend(group_spans_into_lines(bot_spans, 0));
        return lines;
    }

    group_spans_into_lines(spans, 0)
}

fn normalize_margin_signature(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphabetic())
        .flat_map(char::to_lowercase)
        .collect()
}

fn is_roman_numeral_token(s: &str) -> bool {
    if s.is_empty() || s.len() > 7 {
        return false;
    }
    s.bytes().all(|b| {
        matches!(
            b.to_ascii_lowercase(),
            b'i' | b'v' | b'x' | b'l' | b'c' | b'd' | b'm'
        )
    })
}

fn is_folio_line(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 28 {
        return false;
    }
    let stripped = trimmed
        .trim_matches(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '-' | '–' | '—' | '•' | '·' | '|' | '[' | ']' | '(' | ')' | '/' | '.' | '*'
                )
        })
        .trim();
    if stripped.is_empty() {
        return false;
    }
    if stripped.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    if is_roman_numeral_token(stripped) {
        return true;
    }
    let lower = stripped.to_ascii_lowercase();
    for prefix in ["page ", "p. ", "pp. ", "pg. ", "p "] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let r = rest.trim();
            if r.bytes().all(|b| b.is_ascii_digit()) || is_roman_numeral_token(r) {
                return true;
            }
            if let Some((a, b)) = r.split_once(" of ").or_else(|| r.split_once('/'))
                && !a.trim().is_empty()
                && !b.trim().is_empty()
                && a.trim().bytes().all(|c| c.is_ascii_digit())
                && b.trim().bytes().all(|c| c.is_ascii_digit())
            {
                return true;
            }
        }
    }
    if let Some((a, b)) = lower
        .split_once(" / ")
        .or_else(|| lower.split_once('/'))
        .or_else(|| lower.split_once(" of "))
        && !a.trim().is_empty()
        && !b.trim().is_empty()
        && a.trim().bytes().all(|c| c.is_ascii_digit())
        && b.trim().bytes().all(|c| c.is_ascii_digit())
    {
        return true;
    }
    false
}

fn top_margin_indices(page: &PdfPageLayout) -> Vec<usize> {
    let min_y = page.height_pt * 0.88;
    let mut cands: Vec<(usize, f64)> = page
        .lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.y >= min_y)
        .map(|(idx, l)| (idx, l.y))
        .collect();
    cands.sort_by(|a, b| b.1.total_cmp(&a.1));
    cands.truncate(2);
    cands.into_iter().map(|(idx, _)| idx).collect()
}

fn bottom_margin_indices(page: &PdfPageLayout) -> Vec<usize> {
    let max_y = page.height_pt * 0.12;
    let mut cands: Vec<(usize, f64)> = page
        .lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.y <= max_y)
        .map(|(idx, l)| (idx, l.y))
        .collect();
    cands.sort_by(|a, b| a.1.total_cmp(&b.1));
    cands.truncate(2);
    cands.into_iter().map(|(idx, _)| idx).collect()
}

pub(super) fn strip_running_headers_and_folios(pages: &mut [PdfPageLayout]) {
    let eligible_pages = pages.iter().filter(|p| p.lines.len() >= 3).count();
    let mut top_sig_pages: HashMap<String, usize> = HashMap::new();
    let mut bot_sig_pages: HashMap<String, usize> = HashMap::new();

    if eligible_pages >= 2 {
        for page in pages.iter() {
            if page.lines.len() < 3 {
                continue;
            }
            let mut seen_top: HashSet<String> = HashSet::new();
            for idx in top_margin_indices(page) {
                let sig = normalize_margin_signature(&page.lines[idx].text);
                if sig.len() >= 3 && seen_top.insert(sig.clone()) {
                    *top_sig_pages.entry(sig).or_insert(0) += 1;
                }
            }
            let mut seen_bot: HashSet<String> = HashSet::new();
            for idx in bottom_margin_indices(page) {
                let sig = normalize_margin_signature(&page.lines[idx].text);
                if sig.len() >= 3 && seen_bot.insert(sig.clone()) {
                    *bot_sig_pages.entry(sig).or_insert(0) += 1;
                }
            }
        }
    }

    let is_repeating = |count: usize| -> bool {
        if eligible_pages < 2 || count < 2 {
            return false;
        }
        if eligible_pages <= 4 {
            true
        } else {
            // 30% threshold catches both identical headers (100%) and alternating recto/verso (50%).
            count * 100 >= eligible_pages * 30
        }
    };

    for page in pages.iter_mut() {
        if page.lines.len() < 2 {
            continue;
        }
        let allow_repeating = page.lines.len() >= 3;
        let top_idxs: HashSet<usize> = top_margin_indices(page).into_iter().collect();
        let bot_idxs: HashSet<usize> = bottom_margin_indices(page).into_iter().collect();

        let mut keep = vec![true; page.lines.len()];
        for (idx, line) in page.lines.iter().enumerate() {
            let in_top = top_idxs.contains(&idx);
            let in_bot = bot_idxs.contains(&idx);
            if !in_top && !in_bot {
                continue;
            }
            if is_folio_line(&line.text) {
                keep[idx] = false;
                continue;
            }
            if allow_repeating {
                let sig = normalize_margin_signature(&line.text);
                if in_top && top_sig_pages.get(&sig).copied().is_some_and(is_repeating) {
                    keep[idx] = false;
                    continue;
                }
                if in_bot && bot_sig_pages.get(&sig).copied().is_some_and(is_repeating) {
                    keep[idx] = false;
                }
            }
        }

        // Never strip every line on a page.
        if keep.iter().any(|&k| k) {
            let mut idx = 0usize;
            page.lines.retain(|_| {
                let k = keep[idx];
                idx += 1;
                k
            });
        }
    }
}

pub(super) fn compute_doc_typography_stats(pages: &[PdfPageLayout]) -> (f64, f64) {
    // Character-weighted median font size for body prose.
    let mut fs_buckets: Vec<(f64, usize)> = Vec::new();
    let mut total_weight = 0usize;
    for page in pages {
        for line in &page.lines {
            let w = line.text.chars().count().max(1);
            fs_buckets.push((line.font_size, w));
            total_weight += w;
        }
    }
    let body_fs = if fs_buckets.is_empty() {
        11.0
    } else {
        fs_buckets.sort_by(|a, b| a.0.total_cmp(&b.0));
        let half = total_weight / 2;
        let mut acc = 0usize;
        let mut med = fs_buckets[fs_buckets.len() / 2].0;
        for (fs, w) in fs_buckets {
            acc += w;
            if acc >= half {
                med = fs;
                break;
            }
        }
        med.clamp(6.0, 48.0)
    };

    // Median consecutive line baseline delta `dy` for body-sized lines in the same column.
    let mut dys: Vec<f64> = Vec::new();
    for page in pages {
        for pair in page.lines.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            if a.column != b.column {
                continue;
            }
            if (a.font_size - body_fs).abs() > body_fs * 0.16
                || (b.font_size - body_fs).abs() > body_fs * 0.16
            {
                continue;
            }
            let dy = a.y - b.y;
            if dy > body_fs * 0.5 && dy < body_fs * 3.0 {
                dys.push(dy);
            }
        }
    }
    let median_dy = if dys.is_empty() {
        body_fs * 1.35
    } else {
        dys.sort_by(f64::total_cmp);
        dys[dys.len() / 2]
    };

    (body_fs, median_dy)
}
