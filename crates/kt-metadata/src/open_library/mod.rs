//! Open Library metadata lookup, work-edition ASIN verification, and search provider.

pub(crate) mod editions;
pub(crate) mod lookup;
pub(crate) mod search;

pub use lookup::{
    AsinLookupEndpoints, AsinLookupMatch, lookup_kindle_asin_match_with_base,
    lookup_kindle_asin_match_with_endpoints, lookup_open_library,
};
pub(crate) use search::query_open_library_candidates;
