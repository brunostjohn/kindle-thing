mod codecs;
mod kaleido_v2;
mod nextgen_compress;
mod pipeline;

use std::{fs, path::PathBuf};
use uuid::Uuid;

pub(super) fn make_temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kt-images-{label}-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}
