/// Curated offline Word Wise vocabulary: `(lemma, short_def, pos_type, difficulty)`.
/// - `pos_type`: `1 = noun`, `2 = verb`, `3 = adjective`, `4 = adverb`
/// - `difficulty`: Kindle native Word Wise scale `1..=5` (`1` = rarest/hardest, always shown even
///   at "Fewer Hints"; `5` = accessible literary words shown at "More Hints").
mod chunk_00;
mod chunk_01;
mod chunk_02;
mod chunk_03;
mod chunk_04;
mod chunk_05;

pub(super) static CHUNKS: &[&[(&str, &str, i64, i64)]] = &[
    chunk_00::ENTRIES,
    chunk_01::ENTRIES,
    chunk_02::ENTRIES,
    chunk_03::ENTRIES,
    chunk_04::ENTRIES,
    chunk_05::ENTRIES,
];

pub(super) fn total_len() -> usize {
    CHUNKS.iter().map(|c| c.len()).sum()
}

pub(super) fn entry_at(mut idx: usize) -> (&'static str, &'static str, i64, i64) {
    for chunk in CHUNKS {
        if idx < chunk.len() {
            return chunk[idx];
        }
        idx -= chunk.len();
    }
    panic!("Word Wise glossary index out of bounds")
}

pub(super) fn iter_all() -> impl Iterator<Item = &'static (&'static str, &'static str, i64, i64)> {
    CHUNKS.iter().flat_map(|c| c.iter())
}
