//! Sort title, author sort, series index normalization, badges, and KFX title plugboard formatting.

use kt_core::settings::SeriesTitleFormat;

/// Compute a library sort title by moving leading English articles (`The`, `A`, `An`)
/// to the end in `"Hobbit, The"` style whenever the remainder is non-empty.
pub fn compute_sort_title(title: &str) -> String {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    for prefix in ["The ", "An ", "A "] {
        if let Some(head) = trimmed.get(..prefix.len())
            && head.eq_ignore_ascii_case(prefix)
        {
            let rest = trimmed[prefix.len()..].trim();
            if !rest.is_empty() {
                let article = &trimmed[..prefix.len() - 1];
                return format!("{rest}, {article}");
            }
        }
    }
    trimmed.to_owned()
}

/// Convert author names into `"Last, First"` sort order (preserving already comma-formatted
/// names and single-word names, and handling semicolon-separated multiple authors).
pub fn compute_author_sort(author: &str) -> String {
    author
        .split(';')
        .map(str::trim)
        .filter(|seg| !seg.is_empty())
        .map(sort_single_author)
        .collect::<Vec<_>>()
        .join("; ")
}

fn sort_single_author(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains(',') {
        return trimmed.to_owned();
    }
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    if words.len() <= 1 {
        return trimmed.to_owned();
    }
    let last = words[words.len() - 1];
    let last_clean = last.trim_end_matches('.').to_ascii_lowercase();
    if words.len() >= 3 && matches!(last_clean.as_str(), "jr" | "sr" | "ii" | "iii" | "iv" | "v") {
        let surname = words[words.len() - 2];
        let given = words[..words.len() - 2].join(" ");
        return format!("{surname}, {given} {last}");
    }
    let given = words[..words.len() - 1].join(" ");
    format!("{last}, {given}")
}

/// Normalize a series index string (`"01"` -> `"1"`, `"1.0"` -> `"1"`, `"01.50"` -> `"1.5"`,
/// `".5"` -> `"0.5"`, `"#03"` -> `"3"`), returning empty string for blank inputs and
/// preserving non-numeric markers (e.g. `"1-3"`, `"Prologue"`).
pub fn normalize_series_index(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches('#').trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some((int_part, frac_part)) = trimmed.split_once('.')
        && (!int_part.is_empty() || !frac_part.is_empty())
        && int_part.bytes().all(|b| b.is_ascii_digit())
        && frac_part.bytes().all(|b| b.is_ascii_digit())
    {
        let int_clean = int_part.trim_start_matches('0');
        let int_norm = if int_clean.is_empty() { "0" } else { int_clean };
        let frac_clean = frac_part.trim_end_matches('0');
        return if frac_clean.is_empty() {
            int_norm.to_owned()
        } else {
            format!("{int_norm}.{frac_clean}")
        };
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        let clean = trimmed.trim_start_matches('0');
        return if clean.is_empty() {
            "0".to_owned()
        } else {
            clean.to_owned()
        };
    }
    trimmed.to_owned()
}

/// Format a series index as a lexicographically sortable zero-padded token so Volume 2 always
/// sorts before Volume 10 and decimals (`1.5`) sort strictly between integers (`1` and `2`).
///
/// Examples: `"1"` -> `"0001.00"`, `"2"` -> `"0002.00"`, `"1.5"` -> `"0001.50"`,
/// `"10"` -> `"0010.00"`, `""` -> `"9999.00"`.
pub fn format_series_sort_index(raw: &str) -> String {
    let norm = normalize_series_index(raw);
    if norm.is_empty() {
        return "9999.00".to_owned();
    }
    let bytes = norm.as_bytes();
    let mut int_end = 0usize;
    while int_end < bytes.len() && bytes[int_end].is_ascii_digit() {
        int_end += 1;
    }
    if int_end == 0 {
        return format!("9999.00 {norm}");
    }
    let int_part = &norm[..int_end];
    let (frac_part, rest) = if bytes.get(int_end) == Some(&b'.')
        && bytes.get(int_end + 1).is_some_and(u8::is_ascii_digit)
    {
        let mut frac_end = int_end + 1;
        while frac_end < bytes.len() && bytes[frac_end].is_ascii_digit() {
            frac_end += 1;
        }
        (&norm[int_end + 1..frac_end], &norm[frac_end..])
    } else {
        ("", &norm[int_end..])
    };
    let int_padded = if int_part.len() < 4 {
        format!("{int_part:0>4}")
    } else {
        int_part.to_owned()
    };
    let frac_padded = match frac_part.len() {
        0 => "00".to_owned(),
        1 => format!("{frac_part}0"),
        _ => frac_part.to_owned(),
    };
    format!("{int_padded}.{frac_padded}{rest}")
}

/// Format a series index for display in titles (`pad_two = true` zero-pads single-digit
/// integer parts: `"1"` -> `"01"`, `"1.5"` -> `"01.5"`, `"10"` -> `"10"`).
pub fn format_series_display_index(raw: &str, pad_two: bool) -> String {
    let norm = normalize_series_index(raw);
    if norm.is_empty() || !pad_two {
        return norm;
    }
    if norm.bytes().all(|b| b.is_ascii_digit()) {
        if norm.len() == 1 {
            return format!("0{norm}");
        }
        return norm;
    }
    if let Some((int_part, frac_part)) = norm.split_once('.')
        && int_part.bytes().all(|b| b.is_ascii_digit())
        && frac_part.bytes().all(|b| b.is_ascii_digit())
        && int_part.len() == 1
    {
        return format!("0{int_part}.{frac_part}");
    }
    norm
}

/// Format a compact UI badge like `"The Stormlight Archive #1"` or `"Dune Chronicles"`.
pub fn format_series_badge(series: &str, series_index: &str) -> Option<String> {
    let s = series.trim();
    if s.is_empty() {
        return None;
    }
    let idx = normalize_series_index(series_index);
    if idx.is_empty() {
        Some(s.to_owned())
    } else {
        Some(format!("{s} #{idx}"))
    }
}

/// Returns `true` when `sort_title` is blank or matches the automatic non-series sort title
/// derived from `title`, indicating the user has not entered a custom manual sort override.
pub fn is_default_sort_title(title: &str, sort_title: &str) -> bool {
    let st = sort_title.trim();
    if st.is_empty() {
        return true;
    }
    let t = title.trim();
    st.eq_ignore_ascii_case(t) || st.eq_ignore_ascii_case(&compute_sort_title(t))
}

fn strip_leading_article(s: &str) -> Option<&str> {
    let trimmed = s.trim();
    for prefix in ["The ", "An ", "A "] {
        if let Some(head) = trimmed.get(..prefix.len())
            && head.eq_ignore_ascii_case(prefix)
        {
            let rest = trimmed[prefix.len()..].trim();
            if rest.chars().count() >= 2 {
                return Some(rest);
            }
        }
    }
    None
}

fn strip_ci_prefix_at_boundary<'a>(haystack: &'a str, needle: &str) -> Option<&'a str> {
    let needle = needle.trim();
    if needle.is_empty() {
        return None;
    }
    let mut h_iter = haystack.char_indices();
    for n_ch in needle.chars() {
        let (_, h_ch) = h_iter.next()?;
        if !h_ch.to_lowercase().eq(n_ch.to_lowercase()) {
            return None;
        }
    }
    let rest = match h_iter.next() {
        None => "",
        Some((byte_idx, next_ch)) => {
            if next_ch.is_alphanumeric() {
                return None;
            }
            &haystack[byte_idx..]
        }
    };
    Some(rest)
}

fn strip_leading_series<'a>(title: &'a str, series: &str) -> Option<&'a str> {
    strip_ci_prefix_at_boundary(title, series).or_else(|| {
        strip_leading_article(series).and_then(|s| strip_ci_prefix_at_boundary(title, s))
    })
}

fn title_contains_series(title: &str, series: &str) -> bool {
    let check_candidate = |needle: &str| -> bool {
        let needle = needle.trim();
        if needle.chars().count() < 2 {
            return false;
        }
        let mut prev_is_alnum = false;
        for (byte_idx, ch) in title.char_indices() {
            if !prev_is_alnum && strip_ci_prefix_at_boundary(&title[byte_idx..], needle).is_some() {
                return true;
            }
            prev_is_alnum = ch.is_alphanumeric();
        }
        false
    };
    check_candidate(series) || strip_leading_article(series).is_some_and(check_candidate)
}

fn starts_with_volume_marker(rest: &str) -> bool {
    let trimmed = rest.trim_start_matches(|c: char| {
        c.is_whitespace() || matches!(c, '-' | '–' | '—' | ':' | ',' | '.')
    });
    if trimmed.is_empty() {
        return false;
    }
    if let Some(after_hash) = trimmed.strip_prefix('#') {
        return after_hash
            .trim_start()
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit());
    }
    if let Some(first_ch) = trimmed.chars().next()
        && first_ch.is_ascii_digit()
    {
        // Bare number at start (e.g. "01", "1 - Subtitle", "2.5")
        let rest_after_num = trimmed.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
        return rest_after_num.is_empty()
            || rest_after_num
                .chars()
                .next()
                .is_some_and(|c| !c.is_alphanumeric());
    }
    let lower = trimmed.to_ascii_lowercase();
    for kw in [
        "volume", "vol.", "vol ", "tome ", "book ", "book.", "bk.", "bk ", "part ", "pt.", "pt ",
        "chapter ", "ch.", "ch ", "no.", "no ", "v.",
    ] {
        if let Some(after) = lower.strip_prefix(kw) {
            return after
                .trim_start()
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit());
        }
    }
    if let Some(after_v) = lower.strip_prefix('v') {
        return after_v.chars().next().is_some_and(|c| c.is_ascii_digit());
    }
    false
}

fn strip_explicit_title_delimiter(rest: &str) -> Option<&str> {
    let trimmed = rest.trim_start();
    let first = trimmed.chars().next()?;
    if matches!(first, ':' | '-' | '–' | '—' | ',') {
        let sub = trimmed[first.len_utf8()..]
            .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '–' | '—' | ':'))
            .trim();
        if !sub.is_empty() {
            return Some(sub);
        }
    }
    None
}

/// Resolve the effective KFX `title` and `title_pronunciation` (sort title) for a book given
/// its series metadata and the configured [`SeriesTitleFormat`].
///
/// - Preserves any custom manual `sort_title` override.
/// - Zero-pads integer and decimal series indices so Volume 2 always sorts before Volume 10.
/// - Avoids duplicating the series name when `title` already begins with or contains `series`.
pub fn resolve_series_kfx_metadata(
    title: &str,
    sort_title: &str,
    series: &str,
    series_index: &str,
    format: SeriesTitleFormat,
) -> (String, Option<String>) {
    let title_trimmed = title.trim();
    let sort_trimmed = sort_title.trim();
    let series_trimmed = series.trim();

    if series_trimmed.is_empty() || format == SeriesTitleFormat::Off {
        return (
            title_trimmed.to_owned(),
            (!sort_trimmed.is_empty()).then(|| sort_trimmed.to_owned()),
        );
    }

    let idx_norm = normalize_series_index(series_index);
    let idx_sort = format_series_sort_index(&idx_norm);
    let series_sort = compute_sort_title(series_trimmed);
    let base_title_sort = compute_sort_title(title_trimmed);

    let effective_sort = if !is_default_sort_title(title_trimmed, sort_trimmed) {
        Some(sort_trimmed.to_owned())
    } else if base_title_sort.is_empty() {
        Some(format!("{series_sort} {idx_sort}"))
    } else {
        Some(format!("{series_sort} {idx_sort} - {base_title_sort}"))
    };

    let effective_title = match format {
        SeriesTitleFormat::SortOnly | SeriesTitleFormat::Off => title_trimmed.to_owned(),
        SeriesTitleFormat::PrefixSeries => {
            let idx_pad2 = format_series_display_index(&idx_norm, true);
            if let Some(rest) = strip_leading_series(title_trimmed, series_trimmed) {
                let rest_trimmed = rest.trim();
                if rest_trimmed.is_empty() {
                    if !idx_pad2.is_empty() {
                        format!("{series_trimmed} {idx_pad2}")
                    } else {
                        title_trimmed.to_owned()
                    }
                } else if starts_with_volume_marker(rest_trimmed) {
                    title_trimmed.to_owned()
                } else if let Some(subtitle) = strip_explicit_title_delimiter(rest_trimmed) {
                    if !idx_pad2.is_empty() {
                        format!("{series_trimmed} {idx_pad2} - {subtitle}")
                    } else {
                        title_trimmed.to_owned()
                    }
                } else if !idx_norm.is_empty() {
                    format!("{title_trimmed} (#{idx_norm})")
                } else {
                    title_trimmed.to_owned()
                }
            } else if title_contains_series(title_trimmed, series_trimmed) {
                title_trimmed.to_owned()
            } else if title_trimmed.is_empty() {
                if !idx_pad2.is_empty() {
                    format!("{series_trimmed} {idx_pad2}")
                } else {
                    series_trimmed.to_owned()
                }
            } else if !idx_pad2.is_empty() {
                format!("{series_trimmed} {idx_pad2} - {title_trimmed}")
            } else {
                format!("{series_trimmed} - {title_trimmed}")
            }
        }
        SeriesTitleFormat::SuffixSeries => {
            if let Some(rest) = strip_leading_series(title_trimmed, series_trimmed) {
                let rest_trimmed = rest.trim();
                if rest_trimmed.is_empty() {
                    if !idx_norm.is_empty() {
                        format!("{title_trimmed} #{idx_norm}")
                    } else {
                        title_trimmed.to_owned()
                    }
                } else if starts_with_volume_marker(rest_trimmed) {
                    title_trimmed.to_owned()
                } else if !idx_norm.is_empty() {
                    format!("{title_trimmed} (#{idx_norm})")
                } else {
                    title_trimmed.to_owned()
                }
            } else if title_contains_series(title_trimmed, series_trimmed) {
                title_trimmed.to_owned()
            } else if title_trimmed.is_empty() {
                if !idx_norm.is_empty() {
                    format!("{series_trimmed} #{idx_norm}")
                } else {
                    series_trimmed.to_owned()
                }
            } else if !idx_norm.is_empty() {
                format!("{title_trimmed} ({series_trimmed} #{idx_norm})")
            } else {
                format!("{title_trimmed} ({series_trimmed})")
            }
        }
    };

    (effective_title, effective_sort)
}
