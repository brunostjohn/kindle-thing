use super::{
    EntityPayload, KfxContainer, SID_CHUNK_SIZE, SID_COMPR_TYPE, SID_CONTAINER_ID, SID_DOC_SYM_LEN,
    SID_DOC_SYM_OFFSET, SID_DRM_SCHEME, SID_EMPTY_ID, SID_FORMAT_CAPS, SID_FORMAT_CAPS_LEN,
    SID_FORMAT_CAPS_OFFSET, SID_INDEX_LEN, SID_INDEX_OFFSET, escape_ion_text,
};
use anyhow::{Context, Result, bail};
use kt_ion::{IonEncoder, IonValue};
use kt_media::images::MediaBlob;
use sha1::{Digest as _, Sha1};
use std::{
    fs::{self, File},
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

impl KfxContainer {
    /// Stream this CONT v2 KFX container straight to a `Write + Seek` destination in a single
    /// pass without buffering the full payload or container in RAM, computing `kfxgen_payload_sha1`
    /// on the fly and backpatching the fixed-length header at offset 0.
    pub fn write_to_writer<W: Write + Seek>(&mut self, writer: &mut W) -> Result<(u64, String)> {
        self.write_to_writer_with_progress(writer, |_, _| {})
    }

    /// Stream this CONT v2 KFX container with throttled byte-level progress callbacks
    /// `on_progress(written_bytes, estimated_total_bytes)` (100% byte-identical to [`Self::write_to_writer`]).
    pub fn write_to_writer_with_progress<W: Write + Seek, F>(
        &mut self,
        writer: &mut W,
        mut on_progress: F,
    ) -> Result<(u64, String)>
    where
        F: FnMut(u64, u64),
    {
        let mut ion_encoder = IonEncoder::with_capacity(4096);

        let entity_info = ion_encoder.encode_doc(&IonValue::Struct(vec![
            (SID_COMPR_TYPE, IonValue::Int(0)),
            (SID_DRM_SCHEME, IonValue::Int(0)),
        ]));
        let entity_header_len = u32::try_from(4 + 2 + 4 + entity_info.len())
            .context("KFX entity header length overflow")?;

        let index_offset: u32 = 18;
        let index_len = u32::try_from(self.entities.len().saturating_mul(24))
            .context("KFX entity index exceeds 4 GiB header limit")?;

        let doc_symbols_bytes = self.symtab.encode_ion_doc(&mut ion_encoder);
        let doc_symbols_offset = index_offset
            .checked_add(index_len)
            .context("KFX header offset overflow")?;
        let doc_symbols_len = u32::try_from(doc_symbols_bytes.len())
            .context("KFX symbol table exceeds 4 GiB header limit")?;

        let mut format_caps_bytes = Vec::new();
        ion_encoder.encode_annotated_doc_into(
            &[SID_FORMAT_CAPS],
            &self.format_capabilities,
            &mut format_caps_bytes,
        );
        let format_caps_offset = doc_symbols_offset
            .checked_add(doc_symbols_len)
            .context("KFX header offset overflow")?;
        let format_caps_len = u32::try_from(format_caps_bytes.len())
            .context("KFX format capabilities exceed 4 GiB header limit")?;

        let container_info_val = IonValue::Struct(vec![
            (
                SID_CONTAINER_ID,
                IonValue::String(self.container_id.clone()),
            ),
            (SID_COMPR_TYPE, IonValue::Int(0)),
            (SID_DRM_SCHEME, IonValue::Int(0)),
            (SID_INDEX_OFFSET, IonValue::Int(index_offset as i128)),
            (SID_INDEX_LEN, IonValue::Int(index_len as i128)),
            (
                SID_DOC_SYM_OFFSET,
                IonValue::Int(doc_symbols_offset as i128),
            ),
            (SID_DOC_SYM_LEN, IonValue::Int(doc_symbols_len as i128)),
            (SID_CHUNK_SIZE, IonValue::Int(4096)),
            (
                SID_FORMAT_CAPS_OFFSET,
                IonValue::Int(format_caps_offset as i128),
            ),
            (SID_FORMAT_CAPS_LEN, IonValue::Int(format_caps_len as i128)),
        ]);
        let container_info_bytes = ion_encoder.encode_doc(&container_info_val);
        let container_info_offset = format_caps_offset
            .checked_add(format_caps_len)
            .context("KFX header offset overflow")?;
        let container_info_len = u32::try_from(container_info_bytes.len())
            .context("KFX container info exceeds 4 GiB header limit")?;

        let format_trailer = |sha1_hex: &str| {
            format!(
                "[{{key:\"kfxgen_package_version\",value:\"{}\"}},{{key:\"kfxgen_application_version\",value:\"{}\"}},{{key:\"kfxgen_payload_sha1\",value:\"{}\"}},{{key:\"kfxgen_acr\",value:\"{}\"}}]",
                escape_ion_text(&self.creator_version),
                escape_ion_text(&self.creator_app),
                sha1_hex,
                escape_ion_text(&self.container_id),
            )
        };
        let placeholder_trailer = format_trailer(&"0".repeat(40));
        let trailer_len = u32::try_from(placeholder_trailer.len())
            .context("KFX trailer exceeds 4 GiB header limit")?;
        let header_len = container_info_offset
            .checked_add(container_info_len)
            .and_then(|v| v.checked_add(trailer_len))
            .context("KFX header length overflow")?;

        // Reserve space for the fixed-length header and stream ENTY payloads starting at header_len
        writer.seek(SeekFrom::Start(header_len as u64))?;

        let mut index_table = Vec::with_capacity(self.entities.len() * 24);
        let mut hasher = Sha1::new();
        let mut payload_offset: u64 = 0;
        let mut enty_prefix = Vec::with_capacity(entity_header_len as usize);
        enty_prefix.extend_from_slice(b"ENTY");
        enty_prefix.extend_from_slice(&1u16.to_le_bytes());
        enty_prefix.extend_from_slice(&entity_header_len.to_le_bytes());
        enty_prefix.extend_from_slice(&entity_info);

        const MAX_SPOOL_HANDLES: usize = 8;
        let mut spool_handles: Vec<(PathBuf, File, u64)> = Vec::with_capacity(MAX_SPOOL_HANDLES);
        let mut copy_buf: Vec<u8> = Vec::new();

        // Compute total byte estimate in O(entities) so streaming progress tracks MB accurately.
        let est_total_bytes: u64 = (header_len as u64)
            .saturating_add(
                self.entities
                    .iter()
                    .map(|e| {
                        let body = match &e.payload {
                            EntityPayload::Ion(_) => 512u64,
                            EntityPayload::EncodedIon(b) | EntityPayload::Raw(b) => b.len() as u64,
                            EntityPayload::RawBlob(MediaBlob::Memory(b)) => b.len() as u64,
                            EntityPayload::RawBlob(MediaBlob::Spool { len, .. }) => *len,
                        };
                        (entity_header_len as u64).saturating_add(body)
                    })
                    .sum::<u64>(),
            )
            .max(1);
        let mut streamed_bytes: u64 = 0;
        let mut progress_throttler = kt_core::progress::ProgressThrottler::default_cadence();
        let total_entities = self.entities.len();

        for (ent_idx, entity) in self.entities.iter_mut().enumerate() {
            let offset = payload_offset;
            writer.write_all(&enty_prefix)?;
            hasher.update(&enty_prefix);
            streamed_bytes = streamed_bytes.saturating_add(entity_header_len as u64);

            let body_len: u64 = match &mut entity.payload {
                EntityPayload::Ion(v) => {
                    let bytes = ion_encoder.encode_doc_slice(v);
                    writer.write_all(bytes)?;
                    hasher.update(bytes);
                    let len = bytes.len() as u64;
                    streamed_bytes = streamed_bytes.saturating_add(len);
                    // Release the Ion AST immediately after encoding so RAM declines as entities stream out.
                    *v = IonValue::Null(0);
                    len
                }
                EntityPayload::EncodedIon(b) => {
                    let bytes = std::mem::take(b);
                    writer.write_all(&bytes)?;
                    hasher.update(&bytes);
                    let len = bytes.len() as u64;
                    streamed_bytes = streamed_bytes.saturating_add(len);
                    len
                }
                EntityPayload::Raw(b) => {
                    let bytes = std::mem::take(b);
                    writer.write_all(&bytes)?;
                    hasher.update(&bytes);
                    let len = bytes.len() as u64;
                    streamed_bytes = streamed_bytes.saturating_add(len);
                    len
                }
                EntityPayload::RawBlob(blob) => match blob {
                    MediaBlob::Memory(b) => {
                        let bytes = std::mem::take(b);
                        writer.write_all(&bytes)?;
                        hasher.update(&bytes);
                        let len = bytes.len() as u64;
                        streamed_bytes = streamed_bytes.saturating_add(len);
                        len
                    }
                    MediaBlob::Spool {
                        path,
                        offset: file_off,
                        len,
                    } => {
                        if copy_buf.is_empty() {
                            copy_buf = vec![0u8; 1024 * 1024];
                        }
                        let handle_idx = if let Some(idx) = spool_handles
                            .iter()
                            .position(|(p, _, _)| p.as_path() == path.as_path())
                        {
                            idx
                        } else {
                            let f = File::open(&*path).with_context(|| {
                                format!("Couldn't read media spool {}", path.display())
                            })?;
                            if spool_handles.len() >= MAX_SPOOL_HANDLES {
                                spool_handles.remove(0);
                            }
                            spool_handles.push((path.clone(), f, 0));
                            spool_handles.len() - 1
                        };
                        let (_, file, cur_off) = &mut spool_handles[handle_idx];
                        if *cur_off != *file_off {
                            file.seek(SeekFrom::Start(*file_off))?;
                            *cur_off = *file_off;
                        }
                        let mut remaining = *len;
                        while remaining > 0 {
                            let to_read = (remaining as usize).min(copy_buf.len());
                            file.read_exact(&mut copy_buf[..to_read])?;
                            *cur_off += to_read as u64;
                            writer.write_all(&copy_buf[..to_read])?;
                            hasher.update(&copy_buf[..to_read]);
                            remaining -= to_read as u64;
                            streamed_bytes = streamed_bytes.saturating_add(to_read as u64);
                            if progress_throttler.should_emit_u64(streamed_bytes, est_total_bytes) {
                                on_progress(streamed_bytes.min(est_total_bytes), est_total_bytes);
                            }
                        }
                        *len
                    }
                },
            };

            let total_len = entity_header_len as u64 + body_len;
            let fid_sid = entity.fid.unwrap_or(SID_EMPTY_ID);
            index_table.extend_from_slice(&fid_sid.to_le_bytes());
            index_table.extend_from_slice(&entity.ftype.to_le_bytes());
            index_table.extend_from_slice(&offset.to_le_bytes());
            index_table.extend_from_slice(&total_len.to_le_bytes());
            payload_offset += total_len;

            if ((ent_idx + 1).is_multiple_of(32) || ent_idx + 1 == total_entities)
                && progress_throttler.should_emit_u64(streamed_bytes, est_total_bytes)
            {
                on_progress(streamed_bytes.min(est_total_bytes), est_total_bytes);
            }
        }
        drop(spool_handles);

        let payload_sha1 = hex::encode(hasher.finalize());
        let real_trailer = format_trailer(&payload_sha1);
        debug_assert_eq!(real_trailer.len(), placeholder_trailer.len());

        // Seek back to offset 0 and write the finalized CONT v2 header
        writer.seek(SeekFrom::Start(0))?;
        writer.write_all(b"CONT")?;
        writer.write_all(&2u16.to_le_bytes())?;
        writer.write_all(&header_len.to_le_bytes())?;
        writer.write_all(&container_info_offset.to_le_bytes())?;
        writer.write_all(&container_info_len.to_le_bytes())?;
        writer.write_all(&index_table)?;
        writer.write_all(&doc_symbols_bytes)?;
        writer.write_all(&format_caps_bytes)?;
        writer.write_all(&container_info_bytes)?;
        writer.write_all(real_trailer.as_bytes())?;
        writer.flush()?;

        let final_len = header_len as u64 + payload_offset;
        on_progress(final_len, final_len);
        Ok((final_len, payload_sha1))
    }

    pub fn write_to_file(&mut self, output: &Path) -> Result<(u64, String)> {
        self.write_to_file_with_progress(output, |_, _| {})
    }

    /// Stream this CONT v2 KFX container to `output` with throttled byte progress callbacks.
    pub fn write_to_file_with_progress<F>(
        &mut self,
        output: &Path,
        on_progress: F,
    ) -> Result<(u64, String)>
    where
        F: FnMut(u64, u64),
    {
        let file = File::create(output)
            .with_context(|| format!("Couldn't create KFX output {}", output.display()))?;
        let mut writer = BufWriter::with_capacity(2 * 1024 * 1024, file);
        let (expected_len, payload_sha1) =
            self.write_to_writer_with_progress(&mut writer, on_progress)?;
        writer.flush()?;
        drop(writer);
        if fs::metadata(output)?.len() != expected_len {
            bail!("The KFX file size on disk did not match what was written.");
        }
        Ok((expected_len, payload_sha1))
    }
}
