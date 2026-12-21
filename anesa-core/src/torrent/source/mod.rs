//! External file sources layered in front of the librqbit stream.
//!
//! A torrent can be played without peers when an HTTP webseed is registered for
//! one of its files. The source registry is keyed by `(infohash, file_id)`;
//! [`SourceReader`] implements `AsyncRead + AsyncSeek` so the existing stream
//! server, subtitle tap, and metadata parser work unchanged.
//!
//! The librqbit stream remains the fallback: if no source is registered (or a
//! torrent is a hybrid with peers), callers get the normal torrent reader.

pub mod http;

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use async_trait::async_trait;
use bytes::Bytes;
use tokio::io::{AsyncRead, AsyncSeek, ReadBuf, SeekFrom};
use tokio::sync::RwLock;

pub use http::HttpSource;

/// Chunk size used by [`SourceReader`]. Requests are coalesced up to this size
/// so a 64 KiB player read does not produce a 64 KiB HTTP request.
const CHUNK_SIZE: usize = 4 * 1024 * 1024;

/// Combined bound for a boxed, seekable stream. Rust only permits one
/// non-auto trait in a trait object, and both `AsyncRead` and `AsyncSeek` are
/// non-auto, so the public stream API uses this alias instead.
pub trait SeekableStream: AsyncRead + AsyncSeek + Send + Unpin {}

impl<T: AsyncRead + AsyncSeek + Send + Unpin> SeekableStream for T {}

/// A random-access byte source for a single torrent file.
#[async_trait]
pub trait FileSource: Send + Sync {
    /// Read exactly `len` bytes starting at `start`.
    ///
    /// Implementations must return an error rather than a short read.
    async fn read_range(&self, start: u64, len: usize) -> Result<Bytes, String>;
}

fn key(hash: &str) -> String {
    hash.to_ascii_lowercase()
}

/// Registered sources, keyed by `(lowercase infohash, file_id)`.
#[derive(Default)]
pub struct SourceRegistry {
    sources: RwLock<HashMap<(String, usize), Arc<dyn FileSource>>>,
}

impl SourceRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn insert(
        &self,
        hash: &str,
        file_id: usize,
        source: Arc<dyn FileSource>,
    ) -> Option<Arc<dyn FileSource>> {
        self.sources
            .write()
            .await
            .insert((key(hash), file_id), source)
    }

    pub async fn get(&self, hash: &str, file_id: usize) -> Option<Arc<dyn FileSource>> {
        self.sources
            .read()
            .await
            .get(&(key(hash), file_id))
            .cloned()
    }

    pub async fn remove_hash(&self, hash: &str) {
        let hash = key(hash);
        self.sources.write().await.retain(|(h, _), _| *h != hash);
    }
}

struct CacheChunk {
    start: u64,
    data: Bytes,
}

/// In-flight range fetch used by [`SourceReader`].
type PendingFetch = Pin<Box<dyn Future<Output = Result<Bytes, String>> + Send>>;

/// `AsyncRead + AsyncSeek` view over a [`FileSource`] with a one-chunk cache
/// and a pending-fetch state machine.
pub struct SourceReader {
    source: Arc<dyn FileSource>,
    len: u64,
    pos: u64,
    cache: Option<CacheChunk>,
    pending: Option<PendingFetch>,
    pending_start: u64,
    pending_len: usize,
}

impl SourceReader {
    pub fn new(source: Arc<dyn FileSource>, len: u64) -> Self {
        Self {
            source,
            len,
            pos: 0,
            cache: None,
            pending: None,
            pending_start: 0,
            pending_len: 0,
        }
    }

    fn cached(&self, len: usize) -> Option<Bytes> {
        let cache = self.cache.as_ref()?;
        if self.pos < cache.start || self.pos >= cache.start + cache.data.len() as u64 {
            return None;
        }
        let offset = (self.pos - cache.start) as usize;
        let available = (cache.data.len() - offset).min(len);
        if available == 0 {
            return None;
        }
        Some(cache.data.slice(offset..offset + available))
    }

    fn start_fetch(&mut self) {
        let remaining = self.len.saturating_sub(self.pos);
        let len = remaining.min(CHUNK_SIZE as u64) as usize;
        if len == 0 {
            return;
        }
        let source = Arc::clone(&self.source);
        let start = self.pos;
        self.pending_start = start;
        self.pending_len = len;
        self.pending = Some(Box::pin(async move { source.read_range(start, len).await }));
    }
}

impl AsyncRead for SourceReader {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }

        loop {
            if this.pos >= this.len {
                return Poll::Ready(Ok(()));
            }

            // Serve as much as possible from the current chunk.
            let wanted = buf.remaining().min((this.len - this.pos) as usize);
            if let Some(data) = this.cached(wanted) {
                let n = data.len();
                buf.put_slice(&data);
                this.pos += n as u64;
                return Poll::Ready(Ok(()));
            }

            if this.pending.is_none() {
                this.start_fetch();
                if this.pending.is_none() {
                    return Poll::Ready(Ok(()));
                }
            }

            let mut future = this.pending.take().expect("pending fetch exists");
            match future.as_mut().poll(cx) {
                Poll::Pending => {
                    this.pending = Some(future);
                    return Poll::Pending;
                }
                Poll::Ready(Ok(data)) => {
                    if data.len() != this.pending_len {
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            format!(
                                "source returned {} bytes, expected {}",
                                data.len(),
                                this.pending_len
                            ),
                        )));
                    }
                    this.cache = Some(CacheChunk {
                        start: this.pending_start,
                        data,
                    });
                    // Loop and copy into the caller's buffer.
                }
                Poll::Ready(Err(error)) => {
                    return Poll::Ready(Err(io::Error::other(error)));
                }
            }
        }
    }
}

impl AsyncSeek for SourceReader {
    fn start_seek(self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
        let this = self.get_mut();
        let next = match position {
            SeekFrom::Start(offset) => offset as i128,
            SeekFrom::Current(offset) => this.pos as i128 + offset as i128,
            SeekFrom::End(offset) => this.len as i128 + offset as i128,
        };
        if next < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before start of file",
            ));
        }
        this.pos = next as u64;
        // A pending fetch belongs to the old position. Dropping it is correct:
        // the HTTP future is cancelled and no stale bytes are cached.
        this.pending = None;
        Ok(())
    }

    fn poll_complete(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
        Poll::Ready(Ok(self.get_mut().pos))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncSeekExt};

    struct MemorySource {
        data: Bytes,
        reads: std::sync::atomic::AtomicUsize,
    }

    impl MemorySource {
        fn new(data: Bytes) -> Self {
            Self {
                data,
                reads: std::sync::atomic::AtomicUsize::new(0),
            }
        }
    }

    #[async_trait]
    impl FileSource for MemorySource {
        async fn read_range(&self, start: u64, len: usize) -> Result<Bytes, String> {
            self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let start = start as usize;
            if start + len > self.data.len() {
                return Err("out of range".into());
            }
            Ok(self.data.slice(start..start + len))
        }
    }

    #[tokio::test]
    async fn reads_and_seeks_across_chunks() {
        let data: Vec<u8> = (0..(CHUNK_SIZE * 2 + 123))
            .map(|i| (i % 251) as u8)
            .collect();
        let source = Arc::new(MemorySource::new(Bytes::from(data.clone())));
        let mut reader = SourceReader::new(source, data.len() as u64);

        let mut first = vec![0u8; 1024];
        reader.read_exact(&mut first).await.unwrap();
        assert_eq!(first, data[..1024]);

        reader
            .seek(SeekFrom::Start((CHUNK_SIZE - 10) as u64))
            .await
            .unwrap();
        let mut middle = vec![0u8; 64];
        reader.read_exact(&mut middle).await.unwrap();
        assert_eq!(middle, data[CHUNK_SIZE - 10..CHUNK_SIZE + 54]);

        reader.seek(SeekFrom::End(-7)).await.unwrap();
        let mut tail = Vec::new();
        reader.read_to_end(&mut tail).await.unwrap();
        assert_eq!(tail, data[data.len() - 7..]);
    }

    #[tokio::test]
    async fn reads_in_small_pieces_from_cache() {
        let data: Vec<u8> = (0..100_000).map(|i| (i % 255) as u8).collect();
        let source = Arc::new(MemorySource::new(Bytes::from(data.clone())));
        let mut reader = SourceReader::new(source, data.len() as u64);
        let mut out = Vec::new();
        let mut piece = [0u8; 777];
        loop {
            let n = reader.read(&mut piece).await.unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&piece[..n]);
        }
        assert_eq!(out, data);
    }

    #[tokio::test]
    async fn serves_chunk_tail_before_fetching_next_chunk() {
        let data: Vec<u8> = (0..(CHUNK_SIZE * 2 + 5000))
            .map(|i| (i % 251) as u8)
            .collect();
        let source = Arc::new(MemorySource::new(Bytes::from(data.clone())));
        let mut reader = SourceReader::new(
            Arc::clone(&source) as Arc<dyn FileSource>,
            data.len() as u64,
        );

        let mut head = [0u8; 64];
        reader.read_exact(&mut head).await.unwrap();
        assert_eq!(head, data[..64]);
        assert_eq!(source.reads.load(std::sync::atomic::Ordering::SeqCst), 1);

        // Seeking near the end of the cached 4 MiB chunk and reading across the
        // boundary must return the cached tail first without re-fetching.
        reader
            .seek(SeekFrom::Start((CHUNK_SIZE - 200) as u64))
            .await
            .unwrap();
        let mut tail_buf = [0u8; 1024];
        let n = reader.read(&mut tail_buf).await.unwrap();
        assert_eq!(n, 200);
        assert_eq!(&tail_buf[..n], &data[CHUNK_SIZE - 200..CHUNK_SIZE]);
        assert_eq!(source.reads.load(std::sync::atomic::Ordering::SeqCst), 1);

        let mut next = vec![0u8; 824];
        reader.read_exact(&mut next).await.unwrap();
        assert_eq!(next, data[CHUNK_SIZE..CHUNK_SIZE + 824]);
        assert_eq!(source.reads.load(std::sync::atomic::Ordering::SeqCst), 2);
    }
}
