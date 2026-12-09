//! Book deletion with cached sibling `.sdr` cleanup on the connected Kindle.

use super::{
    KindleDevice,
    scanner::{collect_all_book_locations, delete_folder_recursive, find_matching_location},
    session::is_kindle_book_filename,
};
use anyhow::{Result, bail};
use rustc_hash::FxHashSet;
use std::path::Path;

impl KindleDevice {
    /// Delete one or more book files from `documents/` (matching `documents_path`, `relative_path`,
    /// or `filename`) along with any unshared sibling `.sdr` folder.
    pub fn delete_books(&mut self, targets: &[String]) -> Result<usize> {
        if targets.is_empty() {
            return Ok(0);
        }
        self.connect()?;
        let res = (|| -> Result<usize> {
            let session = self
                .session
                .as_deref_mut()
                .ok_or_else(|| anyhow::anyhow!("Kindle session is not connected."))?;
            let (locations, mut siblings_by_folder) = collect_all_book_locations(session)?;

            let mut deleted_handles: FxHashSet<u64> = FxHashSet::default();
            let mut deleted_count = 0usize;
            for target in targets {
                let Some(matched) = find_matching_location(&locations, &deleted_handles, target)
                else {
                    if targets.len() == 1 {
                        bail!("Couldn't find '{target}' on your Kindle.");
                    }
                    continue;
                };
                let parent_folder = matched.parent_folder;
                let book_handle = matched.handle;
                let matched_filename = matched.filename.clone();
                session.delete_object(book_handle)?;
                deleted_handles.insert(book_handle);
                deleted_count += 1;

                let stem = Path::new(&matched_filename)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&matched_filename);
                let sdr_name = format!("{stem}.sdr");

                // Best-effort cleanup of matching .sdr sidecar folder using cached parent
                // siblings (updated in-place), ONLY if no other remaining book file in the
                // same folder shares the same stem (e.g., Book.kfx + Book.epub).
                if let Some(siblings) = siblings_by_folder.get_mut(&parent_folder) {
                    siblings.retain(|(h, _, _)| *h != book_handle);
                    let another_book_shares_stem = siblings.iter().any(|(_, name, is_dir)| {
                        !*is_dir
                            && !name.eq_ignore_ascii_case(&matched_filename)
                            && Path::new(name)
                                .file_stem()
                                .and_then(|s| s.to_str())
                                .is_some_and(|s| s.eq_ignore_ascii_case(stem))
                            && is_kindle_book_filename(name)
                    });
                    if !another_book_shares_stem {
                        let sdr_handles: Vec<u64> = siblings
                            .iter()
                            .filter(|(_, name, is_dir)| {
                                *is_dir && name.eq_ignore_ascii_case(&sdr_name)
                            })
                            .map(|(h, _, _)| *h)
                            .collect();
                        if !sdr_handles.is_empty() {
                            siblings.retain(|(h, _, _)| !sdr_handles.contains(h));
                            for handle in sdr_handles {
                                delete_folder_recursive(session, handle, 0);
                            }
                        }
                    }
                }
            }
            self.storage = session.storage_info().ok().flatten();
            Ok(deleted_count)
        })();
        if res.is_err() {
            let _ = self.disconnect();
        }
        res
    }

    /// Delete a book file from `documents/` (matching `documents_path`, `relative_path`, or
    /// `filename`) along with its unshared sibling `.sdr` folder.
    pub fn delete_book(&mut self, target: &str) -> Result<()> {
        self.delete_books(&[target.to_owned()])?;
        Ok(())
    }
}
