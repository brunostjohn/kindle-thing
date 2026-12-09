use super::{
    PidTextRun,
    xray_tables::{dialogue_verb_set, person_title_set, place_marker_set, stopword_set},
};
use std::collections::HashMap;

#[derive(Clone, Debug)]
pub struct XRayEntityInput {
    pub id: i64,
    pub label: String,
    pub kind: i64, // 1 = Person/Character, 2 = Term/Place
    pub description: String,
    pub occurrences: Vec<(i64, i64)>, // (start_pid, length_chars)
    /// Optional first-mention sentence span `(start_pid, length_chars)` for Kindle's `excerpt` table.
    pub first_excerpt: Option<(i64, i64)>,
}

fn strip_possessive(s: &str) -> &str {
    s.strip_suffix("'s")
        .or_else(|| s.strip_suffix("\u{2019}s"))
        .or_else(|| s.strip_suffix('\''))
        .or_else(|| s.strip_suffix('\u{2019}'))
        .unwrap_or(s)
}

fn char_offset_for_byte(s: &str, byte_idx: usize) -> i64 {
    let clamped = byte_idx.min(s.len());
    s[..clamped].chars().count() as i64
}

pub(super) fn chapters_to_pid_runs(chapters: &[(String, String)]) -> Vec<PidTextRun> {
    let mut runs = Vec::with_capacity(chapters.len());
    let mut cur_pid = 0i64;
    for (_, text) in chapters {
        let char_len = text.chars().count().max(1) as i64;
        runs.push(PidTextRun {
            start_pid: cur_pid,
            text: text.clone(),
        });
        cur_pid += char_len + 1;
    }
    runs
}

/// Extract recurring proper-noun characters, places, and terms from chapter texts with
/// context sentences and offsets for Kindle's X-Ray drawer.
pub fn extract_xray_entities_from_chapters(chapters: &[(String, String)]) -> Vec<XRayEntityInput> {
    let runs = chapters_to_pid_runs(chapters);
    extract_xray_entities_from_pid_runs(&runs, None)
}

/// Extract recurring characters, places, and terms directly from exact KFX `PidTextRun`s
/// so every `occurrence(start, length)` and `excerpt(start, length)` maps 1:1 to Kindle's
/// `YJPosition` PID space.
pub fn extract_xray_entities_from_pid_runs(
    runs: &[PidTextRun],
    progress: Option<&kt_core::progress::ParallelProgress>,
) -> Vec<XRayEntityInput> {
    let stopwords = stopword_set();
    let person_titles = person_title_set();
    let place_markers = place_marker_set();
    let dialogue_verbs = dialogue_verb_set();

    struct RawEntityStats<'a> {
        occurrences: Vec<(i64, i64)>,
        first_ctx: (&'a str, i64, usize, usize), // (run_text, run_start_pid, sentence_start_byte, phrase_end_byte)
        person_votes: usize,
        term_votes: usize,
    }

    let mut stats: HashMap<String, RawEntityStats<'_>> = HashMap::new();

    for run in runs {
        let text = run.text.as_str();
        let bytes = text.as_bytes();
        let mut sentence_start = 0usize;
        let mut i = 0usize;

        while i < bytes.len() {
            // Find next alphabetic word token
            while i < bytes.len() {
                let b = bytes[i];
                if b < 0x80 {
                    if b.is_ascii_alphabetic() {
                        break;
                    }
                    if matches!(b, b'.' | b'!' | b'?' | b'\n') {
                        sentence_start = i + 1;
                    }
                    i += 1;
                } else {
                    let ch = text[i..].chars().next().unwrap();
                    if ch.is_alphabetic() {
                        break;
                    }
                    i += ch.len_utf8();
                }
            }
            if i >= bytes.len() {
                break;
            }

            let word_start = i;
            let at_sentence_start = text[sentence_start..word_start]
                .trim_matches(|c: char| {
                    c.is_whitespace()
                        || matches!(c, '"' | '\'' | '\u{201C}' | '\u{2018}' | '(' | '[')
                })
                .is_empty();

            while i < bytes.len() {
                let b = bytes[i];
                if b < 0x80 {
                    if b.is_ascii_alphabetic() || b == b'\'' || b == b'-' {
                        i += 1;
                    } else {
                        break;
                    }
                } else {
                    let ch = text[i..].chars().next().unwrap();
                    if ch.is_alphabetic() || ch == '\u{2019}' {
                        i += ch.len_utf8();
                    } else {
                        break;
                    }
                }
            }

            let raw_first = &text[word_start..i];
            let first_clean = strip_possessive(raw_first.trim_matches(['\'', '-', '\u{2019}']));
            let Some(first_ch) = first_clean.chars().next() else {
                continue;
            };
            let is_honorific = person_titles.contains(first_clean.trim_end_matches('.'));
            if !first_ch.is_uppercase()
                || (!is_honorific && first_clean.chars().count() < 3)
                || first_clean
                    .chars()
                    .all(|c| c.is_uppercase() || !c.is_alphabetic())
                || (!is_honorific && stopwords.contains(first_clean))
            {
                continue;
            }

            // Greedily combine up to 3 consecutive capitalized words (handling "Mr. Darcy", "Kaladin Stormblessed")
            let mut phrase_end = i;
            let mut words_in_phrase = 1usize;
            let mut look = i;
            if is_honorific && look < bytes.len() && bytes[look] == b'.' {
                look += 1;
            }
            while words_in_phrase < 3 && look < bytes.len() && bytes[look] == b' ' {
                let next_start = look + 1;
                if next_start >= bytes.len() {
                    break;
                }
                let mut next_end = next_start;
                while next_end < bytes.len() {
                    let b = bytes[next_end];
                    if b < 0x80 {
                        if b.is_ascii_alphabetic() || b == b'-' || b == b'\'' {
                            next_end += 1;
                        } else {
                            break;
                        }
                    } else {
                        let ch = text[next_end..].chars().next().unwrap();
                        if ch.is_alphabetic() || ch == '\u{2019}' {
                            next_end += ch.len_utf8();
                        } else {
                            break;
                        }
                    }
                }
                let next_raw = &text[next_start..next_end];
                let next_clean = strip_possessive(next_raw.trim_matches(['\'', '-', '\u{2019}']));
                if next_clean.chars().count() >= 2
                    && next_clean.chars().next().is_some_and(char::is_uppercase)
                    && !stopwords.contains(next_clean)
                {
                    phrase_end = next_end;
                    look = next_end;
                    words_in_phrase += 1;
                } else {
                    break;
                }
            }
            i = phrase_end;

            // Skip bare honorific with no following name (e.g. "Doctor" alone at sentence start)
            if is_honorific && words_in_phrase == 1 {
                continue;
            }
            // Skip isolated single-word mentions at the start of a sentence (too noisy unless seen mid-sentence)
            if words_in_phrase == 1 && at_sentence_start {
                continue;
            }

            let raw_phrase = &text[word_start..phrase_end];
            let trimmed = strip_possessive(raw_phrase.trim_matches(['\'', '-', '\u{2019}']));
            // Zero-alloc fast path when whitespace is already canonical single spaces!
            let needs_norm = trimmed.as_bytes().iter().enumerate().any(|(idx, &b)| {
                (b.is_ascii_whitespace() && b != b' ')
                    || (b == b' ' && trimmed.as_bytes().get(idx + 1) == Some(&b' '))
            });
            let label: std::borrow::Cow<'_, str> = if needs_norm {
                std::borrow::Cow::Owned(trimmed.split_whitespace().collect::<Vec<_>>().join(" "))
            } else {
                std::borrow::Cow::Borrowed(trimmed)
            };
            if label.chars().count() < 3 {
                continue;
            }

            // Inspect immediate following word to detect dialogue/action verbs ("Kaladin said", "Elizabeth smiled")
            let mut after_ws = phrase_end;
            while after_ws < bytes.len() && bytes[after_ws].is_ascii_whitespace() {
                after_ws += 1;
            }
            let mut next_tok_end = after_ws;
            while next_tok_end < bytes.len() && bytes[next_tok_end].is_ascii_alphabetic() {
                next_tok_end += 1;
            }
            let next_word = &text[after_ws..next_tok_end];
            let followed_by_action = if !next_word.is_empty() && next_word.len() <= 24 {
                let mut lb = [0u8; 24];
                for (dst, &b) in lb.iter_mut().zip(next_word.as_bytes()) {
                    *dst = b.to_ascii_lowercase();
                }
                let lower = std::str::from_utf8(&lb[..next_word.len()]).unwrap_or("");
                dialogue_verbs.contains(lower)
            } else {
                false
            };

            // Check preceding preposition ("in Roshar", "to Arrakis", "from Gondor")
            let prev_slice = text[sentence_start..word_start].trim_end();
            let prev_word = prev_slice
                .rsplit_once(char::is_whitespace)
                .map_or(prev_slice, |(_, w)| w);
            let preceded_by_loc_prep = [
                "in", "into", "across", "through", "toward", "towards", "inside", "within",
            ]
            .iter()
            .any(|p| prev_word.eq_ignore_ascii_case(p));

            let has_place_marker = label
                .split_whitespace()
                .any(|w| place_markers.contains(w.trim_end_matches('.')));

            let occ_start = run.start_pid + char_offset_for_byte(text, word_start);
            let occ_len = label.chars().count().max(1) as i64;

            let entry = if let Some(e) = stats.get_mut(label.as_ref()) {
                e
            } else {
                stats
                    .entry(label.into_owned())
                    .or_insert_with(|| RawEntityStats {
                        occurrences: Vec::new(),
                        first_ctx: (text, run.start_pid, sentence_start, phrase_end),
                        person_votes: 0,
                        term_votes: 0,
                    })
            };
            entry.occurrences.push((occ_start, occ_len));
            if is_honorific {
                entry.person_votes += 3;
            }
            if followed_by_action {
                entry.person_votes += 2;
            }
            if words_in_phrase >= 2 && !has_place_marker {
                entry.person_votes += 1;
            }
            if has_place_marker {
                entry.term_votes += 4;
            }
            if preceded_by_loc_prep && words_in_phrase == 1 {
                entry.term_votes += 1;
            }
        }
        if let Some(p) = progress {
            p.inc();
        }
    }

    // Merge unambiguous single-word mentions into their canonical multi-word person name
    // (e.g. "Kaladin" -> "Kaladin Stormblessed" when only one multi-word entity starts/ends with "Kaladin").
    let multi_word_keys: Vec<String> = stats
        .iter()
        .filter(|(k, v)| k.contains(' ') && v.occurrences.len() >= 2)
        .map(|(k, _)| k.clone())
        .collect();
    let single_word_keys: Vec<String> =
        stats.keys().filter(|k| !k.contains(' ')).cloned().collect();

    let mut merge_targets: Vec<(String, String)> = Vec::new();
    for single in single_word_keys {
        let mut matches = multi_word_keys.iter().filter(|multi| {
            multi
                .split_whitespace()
                .any(|part| part.eq_ignore_ascii_case(&single))
        });
        if let Some(first_match) = matches.next()
            && matches.next().is_none()
        {
            // Only fold into person-like multi-word names, not places like "Tower" -> "Dark Tower"
            if let Some(target_stats) = stats.get(first_match)
                && target_stats.person_votes >= target_stats.term_votes
            {
                merge_targets.push((single, first_match.clone()));
            }
        }
    }
    for (single, target) in merge_targets {
        if let Some(single_stats) = stats.remove(&single)
            && let Some(target_stats) = stats.get_mut(&target)
        {
            target_stats.occurrences.extend(single_stats.occurrences);
            target_stats.person_votes += single_stats.person_votes;
            target_stats.term_votes += single_stats.term_votes;
        }
    }

    let min_occ = if runs.iter().map(|r| r.text.len()).sum::<usize>() < 6_000 {
        2usize
    } else {
        3usize
    };

    let mut ranked: Vec<(String, RawEntityStats<'_>)> = stats
        .into_iter()
        .filter(|(_, s)| s.occurrences.len() >= min_occ)
        .collect();
    ranked.sort_by(|a, b| {
        b.1.occurrences
            .len()
            .cmp(&a.1.occurrences.len())
            .then_with(|| a.0.cmp(&b.0))
    });
    ranked.truncate(80);

    ranked
        .into_iter()
        .enumerate()
        .map(|(idx, (label, mut st))| {
            st.occurrences.sort_unstable_by_key(|&(start, _)| start);
            st.occurrences.dedup();
            let has_place = label
                .split_whitespace()
                .any(|w| place_markers.contains(w.trim_end_matches('.')));
            let kind = if !has_place && (st.person_votes > st.term_votes || label.contains(' ')) {
                1 // Person
            } else {
                2 // Term / Place
            };

            let (run_text, run_start_pid, sentence_start, phrase_end) = st.first_ctx;
            let s_start = sentence_start.min(run_text.len());
            let mut trim_start = s_start;
            while trim_start < run_text.len()
                && run_text.as_bytes()[trim_start].is_ascii_whitespace()
            {
                trim_start += 1;
            }
            let s_end = run_text[phrase_end.min(run_text.len())..]
                .find(['.', '!', '?', '\n'])
                .map(|rel| phrase_end + rel + 1)
                .unwrap_or_else(|| (phrase_end + 160).min(run_text.len()));
            let mut end = s_end.min(trim_start + 260).min(run_text.len());
            while end > trim_start && !run_text.is_char_boundary(end) {
                end -= 1;
            }
            let excerpt_slice = &run_text[trim_start.min(end)..end];
            let description = excerpt_slice
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let description = if description.is_empty() {
                format!("Mentioned {} times in this book.", st.occurrences.len())
            } else {
                description
            };
            let excerpt_char_len = excerpt_slice.chars().count() as i64;
            let first_excerpt = if excerpt_char_len >= 8 {
                Some((
                    run_start_pid + char_offset_for_byte(run_text, trim_start),
                    excerpt_char_len,
                ))
            } else {
                None
            };

            XRayEntityInput {
                id: (idx + 1) as i64,
                label,
                kind,
                description,
                occurrences: st.occurrences,
                first_excerpt,
            }
        })
        .collect()
}
