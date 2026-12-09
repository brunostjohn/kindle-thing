use super::{MetadataDiffRow, MetadataFieldSelection};
use kt_core::model::Book;
use kt_metadata::{
    MetadataCandidate, compute_author_sort, compute_sort_title, normalize_asin, normalize_isbn,
    normalize_series_index,
};
use std::collections::HashSet;

fn resolved_candidate_sorts(candidate: &MetadataCandidate) -> (String, String) {
    let sort_title = if !candidate.sort_title.trim().is_empty() {
        candidate.sort_title.trim().to_owned()
    } else if !candidate.title.trim().is_empty() {
        compute_sort_title(candidate.title.trim())
    } else {
        String::new()
    };
    let author_sort = if !candidate.author_sort.trim().is_empty() {
        candidate.author_sort.trim().to_owned()
    } else if !candidate.author.trim().is_empty() {
        compute_author_sort(candidate.author.trim())
    } else {
        String::new()
    };
    (sort_title, author_sort)
}

fn clean_candidate_tags(tags: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in tags {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_ascii_lowercase()) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

/// Apply the selected non-empty fields from `candidate` onto `book`, invalidating stale
/// converted output if any metadata changed, and returning `candidate.cover_url` if `fields.cover`
/// is enabled.
pub fn apply_candidate_to_book(
    book: &mut Book,
    candidate: &MetadataCandidate,
    fields: &MetadataFieldSelection,
) -> Option<String> {
    let mut changed = false;

    if fields.title {
        let next = candidate.title.trim();
        if !next.is_empty() && book.title != next {
            book.title = next.to_owned();
            changed = true;
        }
    }

    if fields.author {
        let next = candidate.author.trim();
        if !next.is_empty() && book.author != next {
            book.author = next.to_owned();
            book.author_edited = true;
            changed = true;
        }
    }

    if fields.series {
        let next_series = candidate.series.trim();
        if !next_series.is_empty() && book.series != next_series {
            book.series = next_series.to_owned();
            book.series_edited = true;
            changed = true;
        }
        let next_index = normalize_series_index(&candidate.series_index);
        if !next_index.is_empty() && book.series_index != next_index {
            book.series_index = next_index;
            book.series_edited = true;
            changed = true;
        }
    }

    if fields.description {
        let next = candidate.description.trim();
        if !next.is_empty() && book.description != next {
            book.description = next.to_owned();
            changed = true;
        }
    }

    if fields.publisher {
        let next = candidate.publisher.trim();
        if !next.is_empty() && book.publisher != next {
            book.publisher = next.to_owned();
            changed = true;
        }
    }

    if fields.pub_date {
        let next = candidate.pub_date.trim();
        if !next.is_empty() && book.pub_date != next {
            book.pub_date = next.to_owned();
            changed = true;
        }
    }

    if fields.language {
        let next = candidate.language.trim();
        if !next.is_empty() && book.language != next {
            book.language = next.to_owned();
            changed = true;
        }
    }

    if fields.tags {
        let next_tags = clean_candidate_tags(&candidate.tags);
        if !next_tags.is_empty() && book.tags != next_tags {
            book.tags = next_tags;
            changed = true;
        }
    }

    if fields.isbn {
        let raw = candidate.isbn.trim();
        if !raw.is_empty() {
            let next = normalize_isbn(raw).unwrap_or_else(|| raw.to_owned());
            if book.isbn != next {
                book.isbn = next;
                book.isbn_edited = true;
                changed = true;
            }
        }
    }

    if fields.asin {
        let raw = candidate.asin.trim();
        if !raw.is_empty() {
            let next = normalize_asin(raw).unwrap_or_else(|| raw.to_owned());
            if book.asin != next {
                book.asin = next;
                book.asin_edited = true;
                changed = true;
            }
        }
    }

    if fields.sorts {
        let (next_sort_title, next_author_sort) = resolved_candidate_sorts(candidate);
        if !next_sort_title.is_empty() && book.sort_title != next_sort_title {
            book.sort_title = next_sort_title;
            changed = true;
        }
        if !next_author_sort.is_empty() && book.author_sort != next_author_sort {
            book.author_sort = next_author_sort;
            changed = true;
        }
    }

    if changed {
        book.invalidate_output_on_edit();
    }

    if fields.cover {
        candidate
            .cover_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_owned)
    } else {
        None
    }
}

fn display_or_dash(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "—".to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub(super) fn preview_text(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn format_series_display(series: &str, index: &str) -> String {
    let s = series.trim();
    let i = normalize_series_index(index);
    match (s.is_empty(), i.is_empty()) {
        (false, false) => format!("{s} #{i}"),
        (false, true) => s.to_owned(),
        (true, false) => format!("#{i}"),
        (true, true) => String::new(),
    }
}

fn format_sorts_display(sort_title: &str, author_sort: &str) -> String {
    let st = sort_title.trim();
    let asort = author_sort.trim();
    match (st.is_empty(), asort.is_empty()) {
        (false, false) => format!("{st} / {asort}"),
        (false, true) => st.to_owned(),
        (true, false) => asort.to_owned(),
        (true, true) => String::new(),
    }
}

/// Compute human-readable before/after field diffs between `book` and `candidate`.
pub fn build_diff_rows(book: &Book, candidate: &MetadataCandidate) -> Vec<MetadataDiffRow> {
    let title_after = candidate.title.trim();
    let author_after = candidate.author.trim();

    let series_before_raw = format_series_display(&book.series, &book.series_index);
    let series_after_raw = format_series_display(&candidate.series, &candidate.series_index);
    let series_changed = (!candidate.series.trim().is_empty()
        && book.series.trim() != candidate.series.trim())
        || (!candidate.series_index.trim().is_empty()
            && book.series_index.trim() != candidate.series_index.trim());

    let desc_before_raw = book.description.trim();
    let desc_after_raw = candidate.description.trim();

    let publisher_after = candidate.publisher.trim();
    let pub_date_after = candidate.pub_date.trim();
    let language_after = candidate.language.trim();

    let before_tags_vec = clean_candidate_tags(&book.tags);
    let after_tags_vec = clean_candidate_tags(&candidate.tags);
    let before_tags = before_tags_vec.join(", ");
    let after_tags = after_tags_vec.join(", ");

    let isbn_after = {
        let raw = candidate.isbn.trim();
        if raw.is_empty() {
            String::new()
        } else {
            normalize_isbn(raw).unwrap_or_else(|| raw.to_owned())
        }
    };
    let asin_after = {
        let raw = candidate.asin.trim();
        if raw.is_empty() {
            String::new()
        } else {
            normalize_asin(raw).unwrap_or_else(|| raw.to_owned())
        }
    };

    let (cand_sort_title, cand_author_sort) = resolved_candidate_sorts(candidate);
    let sorts_before_raw = format_sorts_display(&book.sort_title, &book.author_sort);
    let sorts_after_raw = format_sorts_display(&cand_sort_title, &cand_author_sort);
    let sorts_changed = (!cand_sort_title.is_empty() && book.sort_title.trim() != cand_sort_title)
        || (!cand_author_sort.is_empty() && book.author_sort.trim() != cand_author_sort);

    let cover_before = if book.custom_cover.is_some() {
        "Custom cover".to_owned()
    } else if book.cover.is_some() {
        "Embedded cover".to_owned()
    } else {
        "—".to_owned()
    };
    let cover_after_url = candidate
        .cover_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty());

    vec![
        MetadataDiffRow {
            field_key: "title",
            label: "Title",
            before: display_or_dash(&book.title),
            after: display_or_dash(title_after),
            changed: !title_after.is_empty() && book.title.trim() != title_after,
        },
        MetadataDiffRow {
            field_key: "author",
            label: "Author",
            before: display_or_dash(&book.author),
            after: display_or_dash(author_after),
            changed: !author_after.is_empty() && book.author.trim() != author_after,
        },
        MetadataDiffRow {
            field_key: "series",
            label: "Series",
            before: display_or_dash(&series_before_raw),
            after: display_or_dash(&series_after_raw),
            changed: series_changed,
        },
        MetadataDiffRow {
            field_key: "description",
            label: "Description",
            before: display_or_dash(&preview_text(desc_before_raw, 120)),
            after: display_or_dash(&preview_text(desc_after_raw, 120)),
            changed: !desc_after_raw.is_empty() && desc_before_raw != desc_after_raw,
        },
        MetadataDiffRow {
            field_key: "publisher",
            label: "Publisher",
            before: display_or_dash(&book.publisher),
            after: display_or_dash(publisher_after),
            changed: !publisher_after.is_empty() && book.publisher.trim() != publisher_after,
        },
        MetadataDiffRow {
            field_key: "pub_date",
            label: "Published Date",
            before: display_or_dash(&book.pub_date),
            after: display_or_dash(pub_date_after),
            changed: !pub_date_after.is_empty() && book.pub_date.trim() != pub_date_after,
        },
        MetadataDiffRow {
            field_key: "language",
            label: "Language",
            before: display_or_dash(&book.language),
            after: display_or_dash(language_after),
            changed: !language_after.is_empty() && book.language.trim() != language_after,
        },
        MetadataDiffRow {
            field_key: "tags",
            label: "Tags",
            before: display_or_dash(&before_tags),
            after: display_or_dash(&after_tags),
            changed: !after_tags_vec.is_empty() && before_tags_vec != after_tags_vec,
        },
        MetadataDiffRow {
            field_key: "isbn",
            label: "ISBN",
            before: display_or_dash(&book.isbn),
            after: display_or_dash(&isbn_after),
            changed: !isbn_after.is_empty() && book.isbn.trim() != isbn_after,
        },
        MetadataDiffRow {
            field_key: "asin",
            label: "ASIN",
            before: display_or_dash(&book.asin),
            after: display_or_dash(&asin_after),
            changed: !asin_after.is_empty() && book.asin.trim() != asin_after,
        },
        MetadataDiffRow {
            field_key: "sorts",
            label: "Sort Title / Author Sort",
            before: display_or_dash(&sorts_before_raw),
            after: display_or_dash(&sorts_after_raw),
            changed: sorts_changed,
        },
        MetadataDiffRow {
            field_key: "cover",
            label: "Cover URL",
            before: cover_before,
            after: cover_after_url
                .map(|u| preview_text(u, 80))
                .unwrap_or_else(|| "—".to_owned()),
            changed: cover_after_url.is_some(),
        },
    ]
}
