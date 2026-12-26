//! Streamed response bodies: files, and the output of blocking writers (the zip and tree
//! walkers). Data travels in [`CHUNK`] pieces whose buffers are used again within the
//! response: a fresh 256 KiB buffer per piece would cost more (the kernel maps and clears
//! its pages each time) than the copying itself.

use super::limits::DownloadGuard;
use axum::body::Body;
use bytes::Bytes;
use futures_util::StreamExt;
use rustix::buffer::spare_capacity;
use rustix::io::{Errno, pread};
use std::io::{self, Write};
use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

pub const CHUNK: usize = 256 * 1024;
/// Idle buffers a response keeps.
const SPARE: usize = 4;
/// Pieces of a file read at a time: the next one is ready when the client took the last.
const READ_AHEAD: usize = 2;

/// The buffers of one response.
#[derive(Clone, Default)]
struct Buffers(Arc<Mutex<Vec<Vec<u8>>>>);

/// A filled buffer on its way to the client; dropped, it goes back to its response.
struct Lent {
    buf: Vec<u8>,
    home: Buffers,
}

impl AsRef<[u8]> for Lent {
    fn as_ref(&self) -> &[u8] {
        &self.buf
    }
}

impl Drop for Lent {
    fn drop(&mut self) {
        let mut buf = std::mem::take(&mut self.buf);
        buf.clear();
        let mut spare = self.home.0.lock().unwrap_or_else(|e| e.into_inner());
        if spare.len() < SPARE {
            spare.push(buf);
        }
    }
}

impl Buffers {
    /// An empty buffer with room for `size` bytes.
    fn take(&self, size: usize) -> Vec<u8> {
        let spare = self.0.lock().unwrap_or_else(|e| e.into_inner()).pop();
        let mut buf = spare.unwrap_or_default();
        buf.reserve(size);
        buf
    }

    fn lend(&self, buf: Vec<u8>) -> Bytes {
        Bytes::from_owner(Lent {
            buf,
            home: self.clone(),
        })
    }
}

/// `len` bytes of `file` from `start`. The guard (if any) is released when the body is done
/// or dropped.
pub fn file_body(file: OwnedFd, start: u64, len: u64, guard: Option<DownloadGuard>) -> Body {
    let (file, buffers) = (Arc::new(file), Buffers::default());
    let pieces = futures_util::stream::iter(0..len.div_ceil(CHUNK as u64))
        .map(move |i| {
            let _slot = &guard;
            let (file, buffers) = (file.clone(), buffers.clone());
            let from = i * CHUNK as u64;
            let size = (len - from).min(CHUNK as u64) as usize;
            async move {
                tokio::task::spawn_blocking(move || {
                    let mut buf = buffers.take(size);
                    read_exact_at(&file, &mut buf, start + from, size)?;
                    Ok(buffers.lend(buf))
                })
                .await
                .unwrap_or_else(|e| Err(io::Error::other(e)))
            }
        })
        .buffered(READ_AHEAD);
    Body::from_stream(pieces)
}

/// Append exactly `size` bytes at `offset` to the empty `buf`. A file that got shorter
/// fails, so the client sees a broken download instead of a short one.
fn read_exact_at(file: &OwnedFd, buf: &mut Vec<u8>, offset: u64, size: usize) -> io::Result<()> {
    while buf.len() < size {
        let at = offset + buf.len() as u64;
        match pread(file, spare_capacity(buf), at) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(_) | Err(Errno::INTR) => {}
            Err(e) => return Err(e.into()),
        }
    }
    // A used buffer may have more room than asked for.
    buf.truncate(size);
    Ok(())
}

/// A `Write` that sends 256 KiB chunks into a bounded channel. Blocks when the client reads
/// slowly; fails with BrokenPipe once the client is gone.
pub struct ChannelWriter {
    tx: mpsc::Sender<io::Result<Bytes>>,
    buf: Vec<u8>,
    buffers: Buffers,
}

impl ChannelWriter {
    pub fn new(tx: mpsc::Sender<io::Result<Bytes>>) -> Self {
        let buffers = Buffers::default();
        ChannelWriter {
            tx,
            buf: buffers.take(CHUNK),
            buffers,
        }
    }

    fn send_buf(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let next = self.buffers.take(CHUNK);
        let chunk = self.buffers.lend(std::mem::replace(&mut self.buf, next));
        self.tx
            .blocking_send(Ok(chunk))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "client went away"))
    }
}

impl Write for ChannelWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        // Never past the chunk size, so a used buffer always fits.
        let n = data.len().min(CHUNK - self.buf.len());
        self.buf.extend_from_slice(&data[..n]);
        if self.buf.len() == CHUNK {
            self.send_buf()?;
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.send_buf()
    }
}

impl Drop for ChannelWriter {
    fn drop(&mut self) {
        let _ = self.send_buf();
    }
}

/// A response body fed by a channel. The guard (if any) is released when the body is done
/// or dropped.
pub fn body_from_channel(
    rx: mpsc::Receiver<io::Result<Bytes>>,
    guard: Option<DownloadGuard>,
) -> Body {
    let stream = futures_util::stream::unfold((rx, guard), |(mut rx, guard)| async move {
        rx.recv().await.map(|item| (item, (rx, guard)))
    });
    Body::from_stream(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(data: &[u8]) -> OwnedFd {
        let mut f = tempfile::tempfile().unwrap();
        f.write_all(data).unwrap();
        f.into()
    }

    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 31 % 251) as u8).collect()
    }

    #[tokio::test]
    async fn files_arrive_whole_and_in_order() {
        let data = pattern(5 * CHUNK + 777);
        for (start, len) in [
            (0, data.len()),
            (0, 1),
            (3, CHUNK),
            (CHUNK - 1, 2 * CHUNK + 5),
            (data.len() - 1, 1),
            (10, 0),
        ] {
            let body = file_body(file(&data), start as u64, len as u64, None);
            let got = axum::body::to_bytes(body, usize::MAX).await.unwrap();
            assert!(got == data[start..start + len], "{start}+{len}");
        }
    }

    #[tokio::test]
    async fn a_file_that_got_shorter_breaks_the_download() {
        let body = file_body(file(&pattern(1000)), 0, 2000, None);
        assert!(axum::body::to_bytes(body, usize::MAX).await.is_err());
    }

    #[tokio::test]
    async fn the_writer_sends_what_was_written() {
        let data = pattern(3 * CHUNK + 5);
        let (tx, rx) = mpsc::channel(2);
        let copy = data.clone();
        let writer = tokio::task::spawn_blocking(move || {
            let mut w = ChannelWriter::new(tx);
            for piece in copy.chunks(70_001) {
                w.write_all(piece).unwrap();
            }
            w.flush().unwrap();
        });
        let got = axum::body::to_bytes(body_from_channel(rx, None), usize::MAX)
            .await
            .unwrap();
        writer.await.unwrap();
        assert!(got == data);
    }
}
