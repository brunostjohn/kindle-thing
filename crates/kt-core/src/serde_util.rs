//! Shared `serde` default and deserialization helpers.

use serde::{Deserialize, Deserializer};

pub fn default_true() -> bool {
    true
}

pub fn default_gamma_pct() -> u16 {
    100
}

pub fn default_wordwise_difficulty() -> u8 {
    5
}

/// Deserialize a JSON value that may explicitly be `null` into `T::default()`.
pub fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: Deserializer<'de>,
{
    let opt = Option::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}
