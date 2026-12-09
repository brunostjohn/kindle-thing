//! Overlapped buffered file reader stream for zero-allocation USB MTP uploads.

use super::{MTP_UPLOAD_CHUNK_BYTES, MTP_UPLOAD_POOL_BUFFERS, session::is_cancelled};
use anyhow::Result;
use bytes::Bytes;
use std::{
    io::Read,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

struct RecycledUploadBuffer {
    buf: Option<Vec<u8>>,
    len: usize,
    recycle_tx: async_channel::Sender<Vec<u8>>,
}

impl AsRef<[u8]> for RecycledUploadBuffer {
    fn as_ref(&self) -> &[u8] {
        match &self.buf {
            Some(buf) => &buf[..self.len],
            None => &[],
        }
    }
}

impl Drop for RecycledUploadBuffer {
    fn drop(&mut self) {
        if let Some(buf) = self.buf.take() {
            let _ = self.recycle_tx.try_send(buf);
        }
    }
}

struct ScopeChannelShutdown {
    stop: Arc<AtomicBool>,
    data_rx_close: async_channel::Receiver<std::io::Result<Bytes>>,
    recycle_close: async_channel::Sender<Vec<u8>>,
}

impl Drop for ScopeChannelShutdown {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.data_rx_close.close();
        self.recycle_close.close();
    }
}

fn read_full_chunk(
    reader: &mut impl Read,
    buf: &mut [u8],
    stop: &AtomicBool,
    cancel: Option<&AtomicBool>,
) -> std::io::Result<usize> {
    let mut filled = 0usize;
    while filled < buf.len() {
        if stop.load(Ordering::Relaxed) || is_cancelled(cancel) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "Transfer cancelled.",
            ));
        }
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/// Runs `consume` against an async stream of `Bytes` chunks fed by a scoped background reader
/// thread using a small recycled buffer pool (3 × 512 KiB for large files) so disk reads
/// overlap USB bulk-out transfers without per-chunk allocations or short-read fragmentation.
pub(super) fn with_overlapped_reader_stream<R, T, F>(
    mut reader: R,
    size_hint: u64,
    cancel: Option<&AtomicBool>,
    consume: F,
) -> Result<T>
where
    R: Read + Send,
    F: FnOnce(async_channel::Receiver<std::io::Result<Bytes>>) -> Result<T>,
{
    if size_hint == 0 {
        let (data_tx, data_rx) = async_channel::bounded::<std::io::Result<Bytes>>(1);
        drop(data_tx);
        return consume(data_rx);
    }

    let (chunk_bytes, num_buffers) = if size_hint < MTP_UPLOAD_CHUNK_BYTES as u64 {
        (
            (size_hint as usize)
                .saturating_add(1)
                .min(MTP_UPLOAD_CHUNK_BYTES),
            1,
        )
    } else {
        (MTP_UPLOAD_CHUNK_BYTES, MTP_UPLOAD_POOL_BUFFERS)
    };

    let (data_tx, data_rx) = async_channel::bounded::<std::io::Result<Bytes>>(num_buffers);
    let (recycle_tx, recycle_rx) = async_channel::bounded::<Vec<u8>>(num_buffers);
    for _ in 0..num_buffers {
        let _ = recycle_tx.try_send(vec![0u8; chunk_bytes]);
    }
    let stop = Arc::new(AtomicBool::new(false));

    std::thread::scope(|scope| {
        let shutdown_guard = ScopeChannelShutdown {
            stop: Arc::clone(&stop),
            data_rx_close: data_rx.clone(),
            recycle_close: recycle_tx.clone(),
        };
        let reader_stop = Arc::clone(&stop);
        let reader_recycle_tx = recycle_tx;
        scope.spawn(move || {
            loop {
                if reader_stop.load(Ordering::Relaxed) || is_cancelled(cancel) {
                    let _ = data_tx.send_blocking(Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "Transfer cancelled.",
                    )));
                    break;
                }
                let Ok(mut buf) = recycle_rx.recv_blocking() else {
                    break;
                };
                match read_full_chunk(&mut reader, &mut buf, &reader_stop, cancel) {
                    Ok(0) => break,
                    Ok(filled) => {
                        let hit_eof = filled < buf.len();
                        let chunk = Bytes::from_owner(RecycledUploadBuffer {
                            buf: Some(buf),
                            len: filled,
                            recycle_tx: reader_recycle_tx.clone(),
                        });
                        if data_tx.send_blocking(Ok(chunk)).is_err() {
                            break;
                        }
                        if hit_eof {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = data_tx.send_blocking(Err(e));
                        break;
                    }
                }
            }
        });

        let result = consume(data_rx);
        drop(shutdown_guard);
        result
    })
}
