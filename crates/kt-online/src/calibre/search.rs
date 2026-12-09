//! Natural Calibre library sorting and zero-allocation multi-token search.

use super::CalibreBookEntry;
use std::{borrow::Cow, cmp::Ordering};

/// Sort Calibre book entries naturally by author → series → numeric `series_index` → title.
pub fn sort_calibre_books(books: &mut [CalibreBookEntry]) {
    books.sort_by(compare_calibre_books);
}

/// Case-insensitive multi-word AND search returning matching indices into `books`.
pub fn search_calibre_book_indices(books: &[CalibreBookEntry], query: &str) -> Vec<usize> {
    let tokens: Vec<(String, Option<String>)> = query
        .split_whitespace()
        .map(str::to_lowercase)
        .filter(|t| !t.is_empty())
        .map(|tok| {
            let compact = if tok.contains('-') {
                let stripped: String = tok.chars().filter(|&c| c != '-').collect();
                (!stripped.is_empty()).then_some(stripped)
            } else {
                None
            };
            (tok, compact)
        })
        .collect();
    if tokens.is_empty() {
        return (0..books.len()).collect();
    }

    books
        .iter()
        .enumerate()
        .filter(|(_, book)| book_matches_tokens(book, &tokens))
        .map(|(ix, _)| ix)
        .collect()
}

/// Case-insensitive multi-word AND search across title, authors, series, tags,
/// publisher, ISBN, ASIN, and primary format.
pub fn search_calibre_books<'a>(
    books: &'a [CalibreBookEntry],
    query: &str,
) -> Vec<&'a CalibreBookEntry> {
    search_calibre_book_indices(books, query)
        .into_iter()
        .map(|ix| &books[ix])
        .collect()
}

fn author_display_cow(authors: &[String]) -> Cow<'_, str> {
    match authors {
        [] => Cow::Borrowed(""),
        [single] => Cow::Borrowed(single.as_str()),
        many => Cow::Owned(many.join("; ")),
    }
}

pub(super) fn compare_calibre_books(a: &CalibreBookEntry, b: &CalibreBookEntry) -> Ordering {
    let a_author = author_display_cow(&a.authors);
    let b_author = author_display_cow(&b.authors);

    a_author
        .is_empty()
        .cmp(&b_author.is_empty())
        .then_with(|| natural_cmp_ci(&a_author, &b_author))
        .then_with(|| a.series.is_none().cmp(&b.series.is_none()))
        .then_with(|| match (&a.series, &b.series) {
            (Some(sa), Some(sb)) => natural_cmp_ci(sa, sb),
            _ => Ordering::Equal,
        })
        .then_with(|| compare_series_index(a.series_index.as_deref(), b.series_index.as_deref()))
        .then_with(|| natural_cmp_ci(&a.title, &b.title))
        .then_with(|| a.primary_file.cmp(&b.primary_file))
}

fn parse_finite_series_index(raw: Option<&str>) -> Option<f64> {
    let v = raw?
        .trim()
        .trim_start_matches('#')
        .trim()
        .parse::<f64>()
        .ok()?;
    v.is_finite().then_some(v)
}

fn compare_series_index(a: Option<&str>, b: Option<&str>) -> Ordering {
    match (parse_finite_series_index(a), parse_finite_series_index(b)) {
        (Some(na), Some(nb)) => {
            let na = if na == 0.0 { 0.0 } else { na };
            let nb = if nb == 0.0 { 0.0 } else { nb };
            na.total_cmp(&nb).then_with(|| match (a, b) {
                (Some(sa), Some(sb)) => natural_cmp_ci(sa, sb),
                _ => Ordering::Equal,
            })
        }
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => a.is_none().cmp(&b.is_none()).then_with(|| match (a, b) {
            (Some(sa), Some(sb)) => natural_cmp_ci(sa, sb),
            _ => Ordering::Equal,
        }),
    }
}

/// Zero-allocation case-insensitive natural string comparator.
fn natural_cmp_ci(a: &str, b: &str) -> Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let mut ai = 0usize;
    let mut bi = 0usize;

    loop {
        match (ai < ab.len(), bi < bb.len()) {
            (false, false) => return a.cmp(b),
            (false, true) => return Ordering::Less,
            (true, false) => return Ordering::Greater,
            (true, true) => {}
        }

        if ab[ai].is_ascii_digit() && bb[bi].is_ascii_digit() {
            let a_start = ai;
            while ai < ab.len() && ab[ai].is_ascii_digit() {
                ai += 1;
            }
            let b_start = bi;
            while bi < bb.len() && bb[bi].is_ascii_digit() {
                bi += 1;
            }
            let a_digits = &ab[a_start..ai];
            let b_digits = &bb[b_start..bi];
            let a_num = a_digits
                .iter()
                .position(|&c| c != b'0')
                .map_or(&[][..], |p| &a_digits[p..]);
            let b_num = b_digits
                .iter()
                .position(|&c| c != b'0')
                .map_or(&[][..], |p| &b_digits[p..]);
            let ord = a_num.len().cmp(&b_num.len()).then_with(|| a_num.cmp(b_num));
            if ord != Ordering::Equal {
                return ord;
            }
        } else if ab[ai] < 0x80 && bb[bi] < 0x80 {
            let ord = ab[ai]
                .to_ascii_lowercase()
                .cmp(&bb[bi].to_ascii_lowercase());
            ai += 1;
            bi += 1;
            if ord != Ordering::Equal {
                return ord;
            }
        } else {
            let ac = a[ai..].chars().next().unwrap();
            let bc = b[bi..].chars().next().unwrap();
            ai += ac.len_utf8();
            bi += bc.len_utf8();
            let ord = ac.to_lowercase().cmp(bc.to_lowercase());
            if ord != Ordering::Equal {
                return ord;
            }
        }
    }
}

/// Zero-allocation case-insensitive substring check for ASCII text (with full Unicode fallback).
#[inline]
fn contains_ci(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if haystack.is_ascii() && needle_lower.is_ascii() {
        let hb = haystack.as_bytes();
        let nb = needle_lower.as_bytes();
        if nb.len() > hb.len() {
            return false;
        }
        let first = nb[0];
        let last = hb.len() - nb.len();
        for i in 0..=last {
            if hb[i].to_ascii_lowercase() == first
                && hb[i + 1..i + nb.len()]
                    .iter()
                    .zip(&nb[1..])
                    .all(|(&h, &n)| h.to_ascii_lowercase() == n)
            {
                return true;
            }
        }
        return false;
    }
    haystack.to_lowercase().contains(needle_lower)
}

fn book_matches_tokens(book: &CalibreBookEntry, tokens: &[(String, Option<String>)]) -> bool {
    tokens.iter().all(|(tok, compact_isbn)| {
        if contains_ci(&book.title, tok) || contains_ci(&book.primary_format, tok) {
            return true;
        }
        if book.authors.iter().any(|a| contains_ci(a, tok)) {
            return true;
        }
        if book.series.as_deref().is_some_and(|s| contains_ci(s, tok)) {
            return true;
        }
        if book.series_index.as_deref().is_some_and(|si| {
            let needle = tok.trim_start_matches('#');
            !needle.is_empty() && contains_ci(si, needle)
        }) {
            return true;
        }
        if book.tags.iter().any(|t| contains_ci(t, tok)) {
            return true;
        }
        if book
            .publisher
            .as_deref()
            .is_some_and(|p| contains_ci(p, tok))
        {
            return true;
        }
        if book.asin.as_deref().is_some_and(|a| contains_ci(a, tok)) {
            return true;
        }
        if let Some(isbn_val) = book.isbn.as_deref() {
            if contains_ci(isbn_val, tok) {
                return true;
            }
            if let Some(compact) = compact_isbn.as_deref()
                && contains_ci(isbn_val, compact)
            {
                return true;
            }
        }
        false
    })
}
