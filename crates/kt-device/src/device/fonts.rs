//! Custom font installation and reader-notes (`My Clippings.txt`, `vocab.db`) reads on Kindle.

use super::KindleDevice;
use anyhow::{Context, Result, bail};
use kt_core::text::decode_text_bytes;
use std::{
    fs::{self, File},
    io::Read,
    path::PathBuf,
};

impl KindleDevice {
    /// Install custom `.ttf` or `.otf` reading fonts into the Kindle's root `fonts/` folder.
    pub fn install_fonts(&mut self, font_paths: &[PathBuf]) -> Result<usize> {
        if font_paths.is_empty() {
            return Ok(0);
        }
        self.connect()?;
        let res = (|| -> Result<usize> {
            let session = self
                .session
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("Kindle session is not connected."))?;
            let Some(fonts_folder) = session.ensure_root_folder("fonts")? else {
                bail!("Couldn't access or create the Kindle fonts/ folder.");
            };

            let mut installed = 0usize;
            for path in font_paths {
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_default();
                if ext != "ttf" && ext != "otf" {
                    continue;
                }
                let raw_head = {
                    let mut f = File::open(path)
                        .with_context(|| format!("Couldn't read font {}", path.display()))?;
                    let mut head = [0u8; 4];
                    if f.read_exact(&mut head).is_err() {
                        continue;
                    }
                    head
                };
                // Verify TTF (\x00\x01\x00\x00 / "true") or OTF ("OTTO") magic header
                if !matches!(&raw_head, b"\x00\x01\x00\x00" | b"OTTO" | b"true") {
                    continue;
                }
                let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let size = fs::metadata(path)?.len();
                if size == 0 || size > 64 * 1024 * 1024 {
                    continue;
                }
                if session.find_file(fonts_folder, fname)?.is_some() {
                    continue;
                }
                let mut noop = |_, _| {};
                session.put_file(fonts_folder, fname, path, size, &mut noop)?;
                installed += 1;
            }
            self.storage = session.storage_info().ok().flatten();
            Ok(installed)
        })();
        if res.is_err() {
            let _ = self.disconnect();
        }
        res
    }

    /// Read `documents/My Clippings.txt` from the connected Kindle.
    pub fn read_clippings_text(&mut self) -> Result<Option<String>> {
        self.connect()?;
        let res = (|| -> Result<Option<String>> {
            let session = self
                .session
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("Kindle session is not connected."))?;
            let Some(bytes) = session.download_documents_file("My Clippings.txt")? else {
                return Ok(None);
            };
            Ok(Some(decode_text_bytes(&bytes)))
        })();
        if res.is_err() {
            let _ = self.disconnect();
        }
        res
    }

    /// Read `system/vocabulary/vocab.db` and optional `vocab.db-wal` from the connected Kindle.
    #[allow(clippy::type_complexity)]
    pub fn read_vocab_db_with_wal(&mut self) -> Result<Option<(Vec<u8>, Option<Vec<u8>>)>> {
        self.connect()?;
        let res = (|| -> Result<_> {
            let session = self
                .session
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("Kindle session is not connected."))?;
            let Some(db) = session.download_system_file(&["vocabulary", "vocab.db"])? else {
                return Ok(None);
            };
            let wal = session
                .download_system_file(&["vocabulary", "vocab.db-wal"])
                .ok()
                .flatten();
            Ok(Some((db, wal)))
        })();
        if res.is_err() {
            let _ = self.disconnect();
        }
        res
    }

    /// Read `system/vocabulary/vocab.db` from the connected Kindle.
    pub fn read_vocab_db_bytes(&mut self) -> Result<Option<Vec<u8>>> {
        Ok(self.read_vocab_db_with_wal()?.map(|(db, _)| db))
    }
}
