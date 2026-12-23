//! `librqbit`-backed torrent engine.
//!
//! This replaces the Node `hayase-torrent-client` utility process with an
//! in-process Rust engine. It implements the core flows used by the UI:
//! add magnet/torrent, file listing, local HTTP streaming with Range support,
//! stats/peers/trackers, library persistence, cached list, rescan/delete,
//! available-space checks and runtime speed limits.
//!
//! Not yet ported (tracked in `documentation/BACKEND_PARITY_PLAN.md`): NZB/HTTP
//! webseeds, Chromecast/DLNA, remote host. (DoH lives in `crate::net`; NAT/DHT
//! probing lives in `crate::net`.)

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr};
use std::num::NonZeroU32;
#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::SubtitleSubscription;

use async_trait::async_trait;
use librqbit::api::TorrentIdOrHash;
use librqbit::http_api_types::PeerStatsFilter;
use librqbit::limits::LimitsConfig;
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, ConnectionOptions, ListenerOptions,
    Session, SessionOptions, TorrentStats,
};
use percent_encoding::{percent_decode_str, utf8_percent_encode, NON_ALPHANUMERIC};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio::net::TcpListener;
use tokio::sync::RwLock;

use crate::net::egress::FilteringSocksProxy;
use crate::net::nat::NatState;
use crate::net::NetHandle;

use super::library::{LibraryStore, TorrentCache};
use super::{sanitize, scrape};
use super::source::{HttpSource, SeekableStream, SourceReader, SourceRegistry};
use super::stream_server;
use super::{
    Attachment, Chapter, ClientSettings, FileInfo, LibraryEntry, PeerCountScrape, PeerCounts,
    PeerInfo, PieceStats, ProtocolStatus, SizeStats, SpeedStats, SubtitleTrack, TimeStats,
    TorrentBackend, TorrentFile, TorrentInfo, TorrentSource, TrackerStats,
};

const METADATA_TIMEOUT: Duration = Duration::from_secs(120);
const RESCAN_TIMEOUT: Duration = Duration::from_secs(90);

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn random_token() -> String {
    let bytes: [u8; 16] = rand::random();
    let mut out = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn validate_hash(hash: &str) -> Result<(), String> {
    let ok = (hash.len() == 40 || hash.len() == 64) && hash.bytes().all(|b| b.is_ascii_hexdigit());
    if ok {
        Ok(())
    } else {
        Err("Invalid infohash".into())
    }
}

fn normalize_peer_ip(ip: &str) -> String {
    // Strip IPv4-mapped IPv6 prefix for parity with WebTorrent peer formatting.
    if let Some(stripped) = ip.strip_prefix("[::ffff:") {
        if let Some(end) = stripped.find(']') {
            return format!("{}{}", &stripped[..end], &stripped[end + 1..]);
        }
    }
    if let Some(stripped) = ip.strip_prefix("::ffff:") {
        return stripped.to_string();
    }
    ip.to_string()
}

fn download_limit(settings: &ClientSettings) -> Option<NonZeroU32> {
    let bps = settings.download_bps();
    if bps == 0 {
        None
    } else {
        NonZeroU32::new(bps.min(u32::MAX as u64) as u32)
    }
}

fn upload_limit(settings: &ClientSettings) -> Option<NonZeroU32> {
    let bps = settings.upload_bps();
    if bps == 0 {
        None
    } else {
        NonZeroU32::new(bps.min(u32::MAX as u64) as u32)
    }
}

/// Upper bound on files exposed per torrent.
const MAX_TORRENT_FILES: usize = 10_000;

/// `torrent_streamed_download` starts foreground torrents deselected;
/// librqbit then selects pieces on demand when the streaming server opens a
/// file. Background downloads always select all files.
fn should_stream(background: bool, streamed_download: bool) -> bool {
    !background && streamed_download
}

/// Whether a file should be handed to the Matroska parser.
///
/// Checks the extension first, then falls back to the EBML magic bytes so
/// torrents with unusual/missing extensions still get their tracks parsed.
#[cfg(test)]
fn looks_like_matroska(path: &Path) -> bool {
    const EBML_MAGIC: [u8; 4] = [0x1A, 0x45, 0xDF, 0xA3];

    if let Some(ext) = path.extension().and_then(|ext| ext.to_str()) {
        let ext = ext.to_ascii_lowercase();
        if matches!(ext.as_str(), "mkv" | "webm" | "mka" | "mk3d") {
            return true;
        }
    }

    let mut magic = [0u8; 4];
    std::fs::File::open(path)
        .and_then(|mut file| std::io::Read::read_exact(&mut file, &mut magic))
        .map(|_| magic == EBML_MAGIC)
        .unwrap_or(false)
}

#[derive(Clone)]
pub struct CachedAttachment {
    pub name: String,
    pub mime: String,
    pub data: Vec<u8>,
}

#[derive(Clone, Default)]
struct CachedMediaMeta {
    tracks: Vec<SubtitleTrack>,
    chapters: Vec<Chapter>,
    attachment_ids: Vec<usize>,
    /// Nanoseconds per Matroska timestamp tick (normally 1_000_000).
    timestamp_scale: u64,
    /// Whether the media file was successfully parsed. Failed/partial
    /// parses are not cached so they can be retried once more data is available.
    parsed: bool,
}

type MediaMetaLocks = std::sync::Mutex<HashMap<(String, usize), Arc<tokio::sync::Mutex<()>>>>;

pub struct RqbitBackend {
    session: Arc<Session>,
    download_dir: RwLock<PathBuf>,
    library: LibraryStore,
    cache: TorrentCache,
    stream_port: u16,
    stream_token: String,
    settings: RwLock<ClientSettings>,
    /// Extracted MKV attachments keyed by (hash, file_id, attachment_index).
    attachments: RwLock<HashMap<(String, usize, usize), CachedAttachment>>,
    /// Parsed media metadata keyed by (hash, file_id).
    media_meta: RwLock<HashMap<(String, usize), CachedMediaMeta>>,
    /// Serialises metadata parsing per file so tracks/attachments/chapters
    /// do not each open a separate torrent stream.
    media_meta_locks: MediaMetaLocks,
    /// Live subtitle tap shared with the HTTP stream server.
    subtitle_taps: super::subtitles::SubtitleTapRegistry,
    /// External (HTTP) file sources layered in front of the librqbit stream.
    sources: SourceRegistry,
    /// Weak handle used by the tap extractor task.
    self_weak: std::sync::Weak<RqbitBackend>,
    /// Current foreground (UI playback) torrent hash for the implicit desktop session.
    foreground_hash: RwLock<Option<String>>,
    /// Hashes added in streamed-download (deselected) mode. Cleared when the
    /// torrent leaves the session so `protocolStatus.streaming` stays honest.
    streaming_hashes: RwLock<HashSet<String>>,
    /// Shared DoH-aware HTTP clients for tracker scrape.
    net: NetHandle,
    /// Loopback SOCKS5 egress filter wired into the librqbit session. Kept
    /// alive for the lifetime of the backend; dropping it stops the proxy.
    _egress_proxy: FilteringSocksProxy,
    /// Latest NAT-PMP/UPnP mapping state.
    nat_state: NatState,
    /// Serialize reachability probes; each one binds a public test port.
    probe_lock: tokio::sync::Mutex<()>,
}

impl RqbitBackend {
    pub async fn get_attachment(
        &self,
        hash: &str,
        file_id: usize,
        att_id: usize,
    ) -> Option<CachedAttachment> {
        self.attachments
            .read()
            .await
            .get(&(hash.to_string(), file_id, att_id))
            .cloned()
    }

    async fn ensure_media_meta(
        &self,
        hash: &str,
        file_id: usize,
    ) -> Result<CachedMediaMeta, String> {
        let key = (hash.to_string(), file_id);
        if let Some(meta) = self.media_meta.read().await.get(&key).cloned() {
            // Only reuse successfully parsed metadata. Entries that were
            // created while the file was missing/partial are retried.
            if meta.parsed {
                return Ok(meta);
            }
        }

        // One parse per file: tracks(), attachments() and chapters() are
        // normally requested together and each would otherwise open its own
        // torrent stream.
        let lock = {
            let mut locks = self
                .media_meta_locks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            locks
                .entry(key.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        let _guard = lock.lock().await;

        if let Some(meta) = self.media_meta.read().await.get(&key).cloned() {
            if meta.parsed {
                return Ok(meta);
            }
        }

        let handle = self.handle(hash)?;
        let rel = handle
            .with_metadata(|m| {
                m.file_infos
                    .get(file_id)
                    .map(|fi| fi.relative_filename.clone())
            })
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("File id out of range: {file_id}"))?;

        let is_mkv = super::media::is_matroska_name(&rel);
        let mut parsed = None;

        if is_mkv {
            // A completed file can be parsed directly. Partial files are read
            // from the torrent stream instead: a sparse/partial file can fail
            // or return garbage, especially when attachments/chapters sit at
            // the end of the container.
            let complete = handle.stats().finished;
            let download_dir = self.download_dir.read().await.clone();
            let disk_path = download_dir.join(&rel);
            if complete && disk_path.exists() {
                match tokio::task::spawn_blocking(move || super::media::parse_mkv_file(&disk_path))
                    .await
                {
                    Ok(Ok(meta)) => parsed = Some(meta),
                    Ok(Err(e)) => {
                        log::debug!("MKV parse failed for {hash}/{file_id} on disk: {e}")
                    }
                    Err(e) => log::debug!("MKV parse task failed for {hash}/{file_id}: {e}"),
                }
            }

            if parsed.is_none() {
                match self.parse_stream_metadata(hash, file_id).await {
                    Ok(meta) => parsed = Some(meta),
                    Err(e) => log::debug!("MKV stream parse failed for {hash}/{file_id}: {e}"),
                }
            }
        }

        let mut cached = CachedMediaMeta::default();
        if let Some(meta) = parsed {
            let mut att_ids = Vec::with_capacity(meta.attachments.len());
            {
                let mut map = self.attachments.write().await;
                for (idx, att) in meta.attachments.into_iter().enumerate() {
                    map.insert(
                        (hash.to_string(), file_id, idx),
                        CachedAttachment {
                            name: att.filename,
                            mime: att.mimetype,
                            data: att.data,
                        },
                    );
                    att_ids.push(idx);
                }
            }
            cached = CachedMediaMeta {
                tracks: meta.tracks,
                chapters: meta.chapters,
                attachment_ids: att_ids,
                timestamp_scale: meta.timestamp_scale,
                parsed: true,
            };
        }

        // Cache only successful parses. Missing/partial files and parser
        // failures are retried on the next call, so tracks/chapters/attachments
        // appear once more data is available.
        if cached.parsed {
            self.media_meta.write().await.insert(key, cached.clone());
        }
        Ok(cached)
    }

    /// Read `Info`/`Tracks`/`Attachments`/`Chapters` through a ranged torrent
    /// stream. Only the metadata elements are fetched, not the whole file.
    async fn parse_stream_metadata(
        &self,
        hash: &str,
        file_id: usize,
    ) -> Result<super::media::MediaMetadata, String> {
        let (_, len) = self.file_meta(hash, file_id)?;
        let stream = self.open_seekable_file_stream(hash, file_id).await?;
        let handle = tokio::runtime::Handle::current();
        let task = tokio::task::spawn_blocking(move || {
            let reader = super::media::SyncStreamReader::new(handle, stream, len);
            super::media::parse_mkv_owned(reader)
        });

        match tokio::time::timeout(Duration::from_secs(30), task).await {
            Ok(Ok(result)) => result,
            Ok(Err(e)) => Err(format!("metadata task failed: {e}")),
            Err(_) => Err("timed out reading metadata from torrent stream".into()),
        }
    }

    /// Mirror a player read chunk into the subtitle tap.
    pub fn publish_subtitle_tap(
        &self,
        hash: &str,
        file_id: usize,
        chunk: super::subtitles::TapChunk,
    ) {
        self.subtitle_taps.publish(hash, file_id, chunk);
    }

    /// Start the live subtitle extractor for a file, if it is not running.
    pub fn ensure_subtitle_extractor(&self, hash: &str, file_id: usize) {
        if !self.is_matroska_file(hash, file_id) {
            return;
        }
        if !self.subtitle_taps.claim_extractor(hash, file_id) {
            return;
        }

        let Some(this) = self.self_weak.upgrade() else {
            self.subtitle_taps.release_extractor(hash, file_id);
            return;
        };
        let hash = hash.to_string();
        tokio::spawn(async move {
            if let Err(e) = this.run_subtitle_extractor(&hash, file_id).await {
                log::debug!("subtitle extractor for {hash}/{file_id} stopped: {e}");
            }
            this.subtitle_taps.release_extractor(&hash, file_id);
        });
    }

    fn is_matroska_file(&self, hash: &str, file_id: usize) -> bool {
        self.handle(hash)
            .ok()
            .and_then(|handle| {
                handle
                    .with_metadata(|m| {
                        m.file_infos
                            .get(file_id)
                            .map(|fi| fi.relative_filename.clone())
                    })
                    .ok()
                    .flatten()
            })
            .map(|path| super::media::is_matroska_name(&path))
            .unwrap_or(false)
    }

    async fn run_subtitle_extractor(&self, hash: &str, file_id: usize) -> Result<(), String> {
        let mut meta = None;
        for attempt in 0..4 {
            match self.ensure_media_meta(hash, file_id).await {
                Ok(m) if m.parsed => {
                    meta = Some(m);
                    break;
                }
                Ok(_) => {}
                Err(e) => log::debug!("subtitle metadata for {hash}/{file_id}: {e}"),
            }
            if attempt < 3 {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
        let Some(meta) = meta else {
            return Err("media metadata unavailable".into());
        };

        let tracks: HashMap<u64, bool> = meta
            .tracks
            .iter()
            .filter(|t| t.number > 0)
            .map(|t| (t.number as u64, t.compressed))
            .collect();
        if tracks.is_empty() {
            return Ok(());
        }

        let mut extractor = super::subtitles::SubtitleExtractor::new(tracks, meta.timestamp_scale);

        // Read the whole file sequentially so every cue is extracted. Relying
        // on the player's read stream alone misses cues in ranges the player
        // never reads (or reads out of order), which is what caused only the
        // first few subtitles to appear. The extractor ignores already-parsed
        // bytes, so this never duplicates work.
        let (_, len) = self.file_meta(hash, file_id)?;
        let mut stream = self.open_seekable_file_stream(hash, file_id).await?;
        use tokio::io::AsyncReadExt;
        let mut buf = vec![0u8; 256 * 1024];
        let mut offset = 0u64;
        while offset < len {
            let n = stream.read(&mut buf).await.map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            let chunk = super::subtitles::TapChunk {
                offset,
                data: buf[..n].to_vec(),
            };
            let cues = extractor.push(chunk);
            self.subtitle_taps.publish_cues(hash, file_id, cues);
            offset += n as u64;
        }

        Ok(())
    }

    fn handle(&self, hash: &str) -> Result<Arc<librqbit::ManagedTorrent>, String> {
        validate_hash(hash)?;
        if hash.len() == 40 {
            if let Ok(id) = TorrentIdOrHash::try_from(hash) {
                if let Some(handle) = self.session.get(id) {
                    return Ok(handle);
                }
            }
        }
        Err(format!("Torrent not found: {hash}"))
    }

    fn is_active(&self, hash: &str) -> bool {
        self.handle(hash).is_ok()
    }

    fn build_info(&self, handle: &Arc<librqbit::ManagedTorrent>, hash: &str) -> TorrentInfo {
        let stats: TorrentStats = handle.stats();
        let total = stats.total_bytes;
        let downloaded = stats.progress_bytes;
        let uploaded = stats.uploaded_bytes;

        let (down, up, seeders, leechers, wires, remaining) = if let Some(live) = &stats.live {
            // librqbit exposes Speed with mbps (f64) and helper as_bytes(); prefer as_bytes() for precision.
            let down_bps = live.download_speed.as_bytes();
            let up_bps = live.upload_speed.as_bytes();
            let peers = &live.snapshot.peer_stats;
            let seeders = peers.live_seeders as u64;
            let leechers = (peers.live.saturating_sub(peers.live_seeders)) as u64;
            let wires = (peers.live + peers.connecting) as u64;
            let remaining = if down_bps > 0 {
                ((total.saturating_sub(downloaded) as f64 / down_bps as f64) * 1000.0) as u64
            } else {
                0
            };
            (down_bps, up_bps, seeders, leechers, wires, remaining)
        } else {
            (0, 0, 0, 0, 0, 0)
        };

        let (piece_size, piece_total) = handle
            .with_metadata(|m| {
                let size = m.info.info().piece_length as u64;
                let total = if size > 0 {
                    m.info.lengths().total_pieces() as u64
                } else {
                    0
                };
                (size, total)
            })
            .unwrap_or((0, 0));

        TorrentInfo {
            name: handle.name().unwrap_or_default(),
            progress: if total > 0 {
                downloaded as f64 / total as f64
            } else {
                0.0
            },
            size: SizeStats {
                total,
                downloaded,
                uploaded,
            },
            speed: SpeedStats { down, up },
            time: TimeStats {
                remaining,
                elapsed: 0,
            },
            peers: PeerCounts {
                seeders,
                leechers,
                wires,
            },
            pieces: PieceStats {
                total: piece_total,
                size: piece_size,
            },
            hash: hash.to_string(),
        }
    }

    fn build_files(&self, handle: &Arc<librqbit::ManagedTorrent>, hash: &str) -> Vec<TorrentFile> {
        let port = self.stream_port;
        let token = &self.stream_token;
        handle
            .with_metadata(|m| {
                m.file_infos
                    .iter()
                    .enumerate()
                    .take(MAX_TORRENT_FILES)
                    .map(|(id, fi)| {
                        let name = fi
                            .relative_filename
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| fi.relative_filename.to_string_lossy().into_owned());
                        let path = format!(
                            "/{}",
                            fi.relative_filename.to_string_lossy().replace('\\', "/")
                        );
                        let encoded = utf8_percent_encode(&name, NON_ALPHANUMERIC).to_string();
                        let suffix = format!("/stream/{token}/{hash}/{id}/{encoded}");
                        let url = format!("http://127.0.0.1:{port}{suffix}");
                        /* The server is loopback-only; never advertise the
                           stream token on a LAN address. */
                        let lan = String::new();
                        TorrentFile {
                            name,
                            hash: hash.to_string(),
                            file_type: mime_guess::from_path(&fi.relative_filename)
                                .first_or_octet_stream()
                                .to_string(),
                            size: fi.len,
                            path,
                            url,
                            lan,
                            id,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Metadata for a file: display name + length. Does not open a stream.
    pub fn file_meta(&self, hash: &str, file_id: usize) -> Result<(String, u64), String> {
        let handle = self.handle(hash)?;
        handle
            .with_metadata(|m| {
                m.file_infos.get(file_id).map(|fi| {
                    let name = fi
                        .relative_filename
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| fi.relative_filename.to_string_lossy().into_owned());
                    (name, fi.len)
                })
            })
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("File id out of range: {file_id}"))
    }

    /// Open a raw seekable streaming reader for a file.
    ///
    /// A registered external source (HTTP webseed) takes precedence over the
    /// librqbit reader, which is what allows peerless playback. Torrent streams
    /// remain the fallback for everything else.
    pub async fn open_seekable_file_stream(
        &self,
        hash: &str,
        file_id: usize,
    ) -> Result<Box<dyn SeekableStream>, String> {
        let (_, len) = self.file_meta(hash, file_id)?;
        if let Some(source) = self.sources.get(hash, file_id).await {
            return Ok(Box::new(SourceReader::new(source, len)));
        }
        let handle = self.handle(hash)?;
        let stream = handle
            .stream(file_id)
            .await
            .map_err(|e| format!("Failed to open torrent stream: {e}"))?;
        Ok(Box::new(stream))
    }

    /// Open a streaming reader for a file, optionally seeking to `range.0`
    /// and limiting to `range.1 - range.0` bytes.
    pub async fn open_file_stream(
        &self,
        hash: &str,
        file_id: usize,
        range: Option<(u64, u64)>,
    ) -> Result<Box<dyn AsyncRead + Send + Unpin>, String> {
        let mut stream = self.open_seekable_file_stream(hash, file_id).await?;
        match range {
            Some((start, end)) => {
                stream
                    .seek(SeekFrom::Start(start))
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(Box::new(stream.take(end.saturating_sub(start))))
            }
            None => Ok(Box::new(stream)),
        }
    }

    fn save_library_entry(
        &self,
        handle: &Arc<librqbit::ManagedTorrent>,
        media_id: i64,
        episode: i64,
        background: bool,
    ) {
        let hash = handle.info_hash().as_string();
        let stats = handle.stats();
        let files = handle.with_metadata(|m| m.file_infos.len()).unwrap_or(0);
        let entry = LibraryEntry {
            media_id,
            episode,
            files,
            hash: hash.clone(),
            progress: if stats.total_bytes > 0 {
                stats.progress_bytes as f64 / stats.total_bytes as f64
            } else {
                0.0
            },
            date: now_ms(),
            size: stats.total_bytes,
            name: handle.name().unwrap_or_default(),
            background,
        };
        self.library.upsert(entry);

        if let Ok(bytes) = handle.with_metadata(|m| m.torrent_bytes.to_vec()) {
            if let Err(e) = self.cache.write(&hash, &bytes) {
                log::warn!("Failed to cache torrent metadata for {hash}: {e}");
            }
        }
    }

    async fn evict_foreground_orphan(&self, old_hash: &str) {
        if validate_hash(old_hash).is_err() {
            return;
        }

        // Do not evict background-managed torrents or torrents still marked as background in library.
        if let Some(entry) = self.library.get(old_hash) {
            if entry.background {
                return;
            }
        }

        let persist = self.settings.read().await.torrent_persist;

        if let Ok(handle) = self.handle(old_hash) {
            // Match original intent: when persisting, keep files/store metadata but remove active torrent;
            // when not persisting, destroy stored data for the evicted foreground torrent.
            let delete_files = !persist;
            if let Err(e) = self
                .session
                .delete(handle.info_hash().into(), delete_files)
                .await
            {
                log::warn!("Failed to evict foreground torrent {old_hash}: {e}");
            }
        }

        if !persist {
            self.library.remove(old_hash);
            self.cache.remove(old_hash);
        }
        self.streaming_hashes.write().await.remove(old_hash);
        self.sources.remove_hash(old_hash).await;
        self.media_meta
            .write()
            .await
            .retain(|(h, _), _| h != old_hash);
        if let Ok(mut locks) = self.media_meta_locks.lock() {
            locks.retain(|(h, _), _| h != old_hash);
        }
        self.subtitle_taps.clear(old_hash);
        self.attachments
            .write()
            .await
            .retain(|(h, _, _), _| h != old_hash);
    }
}

#[async_trait]
impl TorrentBackend for RqbitBackend {
    async fn add_torrent(
        &self,
        source: TorrentSource,
        media_id: i64,
        episode: i64,
        background: bool,
    ) -> Result<Vec<TorrentFile>, String> {
        let output_folder = self.download_dir.read().await.clone();
        let settings = self.settings.read().await.clone();
        let streamed = should_stream(background, settings.torrent_streamed_download);

        let opts = AddTorrentOptions {
            overwrite: true,
            output_folder: Some(output_folder.to_string_lossy().into_owned()),
            peer_limit: Some(settings.max_conns.max(1)),
            ratelimits: LimitsConfig {
                download_bps: download_limit(&settings),
                upload_bps: upload_limit(&settings),
            },
            // An empty list starts the torrent deselected. librqbit's streaming
            // reader selects pieces on demand for the file being played.
            only_files: if streamed { Some(Vec::new()) } else { None },
            ..Default::default()
        };

        let add = match source {
            TorrentSource::Url(url) => {
                if !url.starts_with("magnet:?") {
                    return Err("Unsupported torrent identifier; only magnet links are accepted".into());
                }
                // Strip UDP/DHT trackers and unknown parameters before
                // librqbit sees the URI.
                AddTorrent::from_url(sanitize::sanitize_magnet(&url)?)
            }
            TorrentSource::Bytes(bytes) => {
                // Rewrite announce/announce-list to HTTP(S)-only trackers
                // while copying `info` verbatim so the infohash is unchanged.
                AddTorrent::from_bytes(sanitize::sanitize_torrent_bytes(&bytes)?)
            }
        };

        let response =
            tokio::time::timeout(METADATA_TIMEOUT, self.session.add_torrent(add, Some(opts)))
                .await
                .map_err(|_| "Timed out resolving torrent metadata".to_string())?
                .map_err(|e| format!("Failed to add torrent: {e}"))?;

        let (handle, already_managed) = match response {
            AddTorrentResponse::Added(_, handle) => (handle, false),
            AddTorrentResponse::AlreadyManaged(_, handle) => (handle, true),
            AddTorrentResponse::ListOnly(_) => {
                return Err("Torrent was not started".to_string());
            }
        };

        // `add_torrent` resolves magnet metadata, but ensure storage is ready
        // before exposing file URLs.
        let _ =
            tokio::time::timeout(Duration::from_secs(30), handle.wait_until_initialized()).await;

        let hash = handle.info_hash().as_string();

        // Preserve background status if this torrent was already managed as a background download.
        let existing_background = self
            .library
            .get(&hash)
            .map(|e| e.background)
            .unwrap_or(false);
        let effective_background = background || existing_background;

        // A torrent keeps the deselected mode it was created with. Re-adding an
        // existing torrent does not apply `only_files`, so only report
        // `streaming` for a new add or one that was already streaming.
        let was_streaming = self.streaming_hashes.read().await.contains(&hash);
        let streaming = !effective_background
            && if already_managed {
                was_streaming
            } else {
                streamed
            };

        // If this is a background torrent and it was created deselected, select
        // all files now so it can download unattended.
        if effective_background && (streamed || was_streaming) {
            if let Ok(count) = handle.with_metadata(|m| m.file_infos.len()) {
                let all: HashSet<usize> = (0..count).collect();
                if let Err(error) = self.session.update_only_files(&handle, &all).await {
                    log::warn!("Failed to select all files for background torrent {hash}: {error}");
                }
            }
        }
        {
            let mut hashes = self.streaming_hashes.write().await;
            if streaming {
                hashes.insert(hash.clone());
            } else {
                hashes.remove(&hash);
            }
        }

        // Single-session foreground behavior (Electron preload uses a fixed session):
        // switching foreground playback evicts the previous foreground torrent if appropriate.
        if !background {
            let old = {
                let mut fg = self.foreground_hash.write().await;
                let old = fg.clone();
                *fg = Some(hash.clone());
                old
            };
            if let Some(old_hash) = old {
                if !old_hash.eq_ignore_ascii_case(&hash) {
                    self.evict_foreground_orphan(&old_hash).await;
                }
            }
        } else {
            // Background adds should not displace the current foreground playback session.
        }

        self.save_library_entry(&handle, media_id, episode, effective_background);
        Ok(self.build_files(&handle, &hash))
    }

    async fn active_torrents(&self) -> Result<Vec<TorrentInfo>, String> {
        let out = self.session.with_torrents(|torrents| {
            let mut out = Vec::new();
            for (_, handle) in torrents {
                let hash = handle.info_hash().as_string();
                out.push(self.build_info(handle, &hash));
            }
            out
        });
        Ok(out)
    }

    async fn torrent_info(&self, hash: &str) -> Result<TorrentInfo, String> {
        let handle = self.handle(hash)?;
        Ok(self.build_info(&handle, hash))
    }

    async fn file_info(&self, hash: &str) -> Result<Vec<FileInfo>, String> {
        let handle = self.handle(hash)?;
        let stats = handle.stats();
        let selected = handle.only_files();
        handle
            .with_metadata(|m| {
                m.file_infos
                    .iter()
                    .enumerate()
                    .take(MAX_TORRENT_FILES)
                    .map(|(id, fi)| {
                        let downloaded = stats.file_progress.get(id).copied().unwrap_or(0);
                        FileInfo {
                            name: fi
                                .relative_filename
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| {
                                    fi.relative_filename.to_string_lossy().into_owned()
                                }),
                            size: fi.len,
                            progress: if fi.len > 0 {
                                (downloaded as f64 / fi.len as f64).min(1.0)
                            } else {
                                0.0
                            },
                            selections: if selected
                                .as_ref()
                                .map(|v| v.contains(&id))
                                .unwrap_or(false)
                            {
                                1
                            } else {
                                0
                            },
                        }
                    })
                    .collect::<Vec<_>>()
            })
            .map_err(|e| e.to_string())
    }

    async fn peer_info(&self, hash: &str) -> Result<Vec<PeerInfo>, String> {
        let handle = self.handle(hash)?;
        let Some(live) = handle.live() else {
            return Ok(vec![]);
        };
        let total_pieces = handle
            .with_metadata(|m| m.info.lengths().total_pieces() as f64)
            .unwrap_or(0.0);
        let snapshot = live.per_peer_stats_snapshot(PeerStatsFilter::default());
        let peers = snapshot
            .peers
            .into_iter()
            .map(|(addr, p)| {
                let mut flags = Vec::with_capacity(2);
                if p.counters.incoming_connections > 0 {
                    flags.push("incoming".to_string());
                } else {
                    flags.push("outgoing".to_string());
                }
                if let Some(kind) = p.conn_kind {
                    let kind = kind.to_string();
                    if kind.contains("utp") {
                        flags.push("utp".to_string());
                    }
                }
                let progress = if total_pieces > 0.0 {
                    (p.counters.downloaded_and_checked_pieces as f64 / total_pieces).min(1.0)
                } else {
                    0.0
                };
                PeerInfo {
                    ip: normalize_peer_ip(&addr),
                    seeder: progress >= 1.0,
                    client: p.client_name.unwrap_or_default(),
                    progress,
                    size: SizeStats {
                        total: 0,
                        downloaded: p.counters.fetched_bytes,
                        uploaded: p.counters.uploaded_bytes,
                    },
                    speed: SpeedStats::default(),
                    flags,
                    time: 0,
                }
            })
            .collect();
        Ok(peers)
    }

    async fn trackers(&self, hash: &str) -> Result<BTreeMap<String, TrackerStats>, String> {
        let handle = self.handle(hash)?;
        let announce_urls: Vec<String> = handle
            .shared()
            .trackers
            .iter()
            .map(ToString::to_string)
            .collect();

        let Some(info_hash) = scrape::parse_info_hash(hash) else {
            return Ok(announce_urls
                .into_iter()
                .map(|url| {
                    (
                        url,
                        TrackerStats {
                            failed: true,
                            ..Default::default()
                        },
                    )
                })
                .collect());
        };

        let clients = self.net.clients();
        Ok(scrape::scrape_trackers(&clients.proxy, &clients, &announce_urls, info_hash).await)
    }

    async fn protocol_status(&self, hash: &str) -> Result<ProtocolStatus, String> {
        let handle = self.handle(hash)?;
        let persist = self.settings.read().await.torrent_persist;
        let is_private = handle
            .with_metadata(|m| m.info.info().private)
            .unwrap_or(false);
        let has_incoming = handle
            .live()
            .map(|live| {
                live.per_peer_stats_snapshot(PeerStatsFilter::default())
                    .peers
                    .values()
                    .any(|peer| peer.counters.incoming_connections > 0)
            })
            .unwrap_or(false);
        let nat = self.nat_state.snapshot().await.enabled();
        let streaming = self
            .streaming_hashes
            .read()
            .await
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(hash));
        Ok(ProtocolStatus {
            dht: self.session.get_dht().is_some(),
            // Local service discovery is disabled in the session options.
            lsd: false,
            // librqbit enables PEX for non-private torrents unconditionally;
            // there is no public option to disable it. Report the truth
            // instead of mirroring the (currently ineffective) setting.
            pex: !is_private,
            nat,
            // A live peer with at least one accepted inbound connection is the
            // only trustworthy evidence that forwarding works; a bound port is
            // not enough.
            forwarding: has_incoming,
            persisting: persist,
            streaming,
        })
    }

    async fn library(&self) -> Result<Vec<LibraryEntry>, String> {
        let mut entries = self.library.list();
        for entry in &mut entries {
            if let Ok(handle) = self.handle(&entry.hash) {
                let stats = handle.stats();
                entry.size = stats.total_bytes;
                entry.progress = if stats.total_bytes > 0 {
                    stats.progress_bytes as f64 / stats.total_bytes as f64
                } else {
                    0.0
                };
                if let Some(name) = handle.name() {
                    entry.name = name;
                }
            }
        }
        // Original store iteration order is filesystem-dependent; UI primarily keys by hash/id.
        // Keep a stable, recency-biased order for deterministic results.
        entries.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| a.hash.cmp(&b.hash)));
        Ok(entries)
    }

    async fn cached_torrents(&self) -> Result<Vec<String>, String> {
        // Return hashes of cached `.torrent` metadata files available for rescan/load.
        let dir = self.cache.dir_path();
        let mut hashes = Vec::new();
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Ok(self.library.list().into_iter().map(|e| e.hash).collect());
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("torrent") {
                continue;
            }
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                if validate_hash(stem).is_ok() {
                    hashes.push(stem.to_string());
                }
            }
        }
        if hashes.is_empty() {
            // Fallback for environments where cache dir listing is unavailable.
            Ok(self.library.list().into_iter().map(|e| e.hash).collect())
        } else {
            Ok(hashes)
        }
    }

    async fn rescan_torrents(&self, hashes: &[String]) -> Result<(), String> {
        let output_folder = self.download_dir.read().await.clone();
        for hash in hashes {
            validate_hash(hash)?;
            if self.is_active(hash) {
                continue;
            }
            let Some(bytes) = self.cache.read(hash) else {
                continue;
            };
            let Ok(bytes) = sanitize::sanitize_torrent_bytes(&bytes) else {
                continue;
            };
            let opts = AddTorrentOptions {
                paused: true,
                overwrite: true,
                output_folder: Some(output_folder.to_string_lossy().into_owned()),
                ..Default::default()
            };
            let result = tokio::time::timeout(
                RESCAN_TIMEOUT,
                self.session
                    .add_torrent(AddTorrent::from_bytes(bytes), Some(opts)),
            )
            .await;
            let Ok(Ok(response)) = result else {
                continue;
            };
            if let Some(handle) = response.into_handle() {
                let stats = handle.stats();
                self.library.update_rescan_state(
                    hash,
                    if stats.total_bytes > 0 {
                        stats.progress_bytes as f64 / stats.total_bytes as f64
                    } else {
                        0.0
                    },
                    stats.total_bytes,
                    now_ms(),
                );
                let _ = self.session.delete(handle.info_hash().into(), false).await;
            }
        }
        Ok(())
    }

    async fn delete_torrents(&self, hashes: &[String]) -> Result<(), String> {
        let foreground = self.foreground_hash.read().await.clone();
        for hash in hashes {
            validate_hash(hash)?;
            // Mirror original behavior: do not delete torrents that are currently in an active session.
            if foreground
                .as_ref()
                .is_some_and(|fg| fg.eq_ignore_ascii_case(hash))
            {
                continue;
            }

            if let Ok(handle) = self.handle(hash) {
                self.session
                    .delete(handle.info_hash().into(), true)
                    .await
                    .map_err(|e| format!("Failed to delete torrent {hash}: {e}"))?;
            }
            self.library.remove(hash);
            self.cache.remove(hash);
            self.streaming_hashes.write().await.remove(hash);
            self.sources.remove_hash(hash).await;
            self.media_meta
                .write()
                .await
                .retain(|(h, _), _| !h.eq_ignore_ascii_case(hash));
            if let Ok(mut locks) = self.media_meta_locks.lock() {
                locks.retain(|(h, _), _| !h.eq_ignore_ascii_case(hash));
            }
            self.subtitle_taps.clear(hash);
            self.attachments
                .write()
                .await
                .retain(|(h, _, _), _| !h.eq_ignore_ascii_case(hash));
        }
        Ok(())
    }

    async fn remove_background_torrents(&self, hashes: &[String]) -> Result<(), String> {
        let foreground = self.foreground_hash.read().await.clone();
        let persist = self.settings.read().await.torrent_persist;
        for hash in hashes {
            validate_hash(hash)?;
            // Mirror original behavior: do not remove torrents currently active in a session.
            if foreground
                .as_ref()
                .is_some_and(|fg| fg.eq_ignore_ascii_case(hash))
            {
                continue;
            }

            let Some(entry) = self.library.get(hash) else {
                continue;
            };
            if !entry.background {
                continue;
            }

            if let Ok(handle) = self.handle(hash) {
                // If persisting, keep stored files; otherwise destroy data for the removed background torrent.
                let delete_files = !persist;
                let _ = self
                    .session
                    .delete(handle.info_hash().into(), delete_files)
                    .await;
            }
            self.sources.remove_hash(hash).await;

            if persist {
                let mut updated = entry;
                updated.background = false;
                self.library.upsert(updated);
            } else {
                self.library.remove(hash);
                self.cache.remove(hash);
                self.streaming_hashes.write().await.remove(hash);
                self.media_meta
                    .write()
                    .await
                    .retain(|(h, _), _| !h.eq_ignore_ascii_case(hash));
                if let Ok(mut locks) = self.media_meta_locks.lock() {
                    locks.retain(|(h, _), _| !h.eq_ignore_ascii_case(hash));
                }
                self.subtitle_taps.clear(hash);
                self.attachments
                    .write()
                    .await
                    .retain(|(h, _, _), _| !h.eq_ignore_ascii_case(hash));
            }
        }
        Ok(())
    }

    async fn check_available_space(&self, path: Option<&str>) -> Result<u64, String> {
        let target = match path {
            Some(p) if !p.is_empty() => PathBuf::from(p),
            _ => self.download_dir.read().await.clone(),
        };
        let canonical = target.canonicalize().unwrap_or_else(|_| target.clone());
        let disks = sysinfo::Disks::new_with_refreshed_list().map_err(|e| e.to_string())?;

        fn normalize_for_match(p: &std::path::Path) -> std::path::PathBuf {
            let s = p.to_string_lossy();
            // Windows extended-length paths (\\?\C:\...) won't prefix-match mount points like C:\.
            let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
            std::path::PathBuf::from(stripped)
        }

        let candidates = [
            normalize_for_match(&canonical),
            normalize_for_match(&target),
        ];
        let mut best: Option<(usize, u64)> = None;
        for disk in disks.iter() {
            let mount = normalize_for_match(disk.mount_point());
            for candidate in &candidates {
                #[cfg(windows)]
                let matches = {
                    let c = candidate.to_string_lossy().to_lowercase();
                    let m = mount.to_string_lossy().to_lowercase();
                    c.starts_with(&m)
                };
                #[cfg(not(windows))]
                let matches = candidate.starts_with(&mount);

                if matches {
                    let len = mount.as_os_str().len();
                    if best.map(|(l, _)| len >= l).unwrap_or(true) {
                        best = Some((len, disk.available_space()));
                    }
                }
            }
        }

        best.map(|(_, space)| space)
            .ok_or_else(|| "Could not determine available disk space".to_string())
    }

    async fn check_incoming_connections(&self, port: u16) -> Result<bool, String> {
        // Serialize: each probe binds its own DHT socket and asks the router
        // for a mapping, so concurrent setup-page checks would fight.
        let _guard = self.probe_lock.lock().await;
        let clients = self.net.clients();
        let outcome = crate::net::probe::check_incoming_connections(
            &clients,
            port,
            crate::net::probe::PROBE_TIMEOUT,
        )
        .await;
        log::debug!(
            "Incoming probe requested port {port}, tested UDP port {}: {}",
            outcome.port,
            outcome.reachable
        );
        Ok(outcome.reachable)
    }

    async fn create_nzb(&self, _hash: &str, _url: &str) -> Result<(), String> {
        warn_once!("createNZB called but NZB support is not implemented");
        Err("NZB support is not implemented in the anesa-core backend yet".into())
    }

    async fn create_http_webseed(
        &self,
        hash: &str,
        url: &str,
        authorization: Option<&str>,
        file_index: Option<usize>,
        rate_limit: Option<u64>,
    ) -> Result<(), String> {
        validate_hash(hash)?;
        let handle = self.handle(hash)?;

        let files = handle
            .with_metadata(|meta| {
                meta.file_infos
                    .iter()
                    .map(|file| (file.relative_filename.clone(), file.len))
                    .collect::<Vec<_>>()
            })
            .map_err(|e| e.to_string())?;
        if files.is_empty() {
            return Err("Torrent has no files".into());
        }

        let file_id = if let Some(index) = file_index {
            if index >= files.len() {
                return Err(format!(
                    "Webseed file index {index} is out of range ({} files)",
                    files.len()
                ));
            }
            index
        } else if files.len() == 1 {
            0
        } else {
            let parsed = url::Url::parse(url).map_err(|_| "Invalid webseed URL".to_string())?;
            let raw_name = parsed
                .path_segments()
                .and_then(|mut segments| segments.next_back())
                .unwrap_or_default();
            let name = percent_decode_str(raw_name).decode_utf8_lossy();
            files
                .iter()
                .position(|(path, _)| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|file_name| file_name == name)
                        || path.to_string_lossy() == name
                })
                .ok_or_else(|| {
                    format!(
                        "Webseed URL does not match any file in the torrent (looking for {name})"
                    )
                })?
        };

        let len = files[file_id].1;
        let source = Arc::new(HttpSource::new(
            self.net.clients().proxy.clone(),
            url,
            authorization
                .filter(|value| !value.trim().is_empty())
                .map(str::to_owned),
            rate_limit,
            len,
        )?);
        self.sources.insert(hash, file_id, source).await;
        log::info!("Registered HTTP webseed for {hash} file {file_id} ({len} bytes)");
        Ok(())
    }

    async fn update_settings(&self, settings: &ClientSettings) -> Result<(), String> {
        self.session
            .ratelimits
            .set_download_bps(download_limit(settings));
        self.session
            .ratelimits
            .set_upload_bps(upload_limit(settings));
        *self.settings.write().await = settings.clone();
        Ok(())
    }

    async fn set_download_dir(&self, path: &str) -> Result<(), String> {
        let path = PathBuf::from(path);
        if !path.is_absolute() {
            return Err("Download path must be absolute".into());
        }
        tokio::fs::create_dir_all(&path)
            .await
            .map_err(|e| format!("Failed to create download directory: {e}"))?;
        *self.download_dir.write().await = path;
        Ok(())
    }

    fn stream_port(&self) -> u16 {
        self.stream_port
    }

    async fn attachments(&self, hash: &str, id: usize) -> Result<Vec<Attachment>, String> {
        validate_hash(hash)?;
        let meta = self.ensure_media_meta(hash, id).await?;
        let port = self.stream_port;
        let token = &self.stream_token;
        let mut out = Vec::with_capacity(meta.attachment_ids.len());
        for att_id in meta.attachment_ids {
            if let Some(att) = self
                .attachments
                .read()
                .await
                .get(&(hash.to_string(), id, att_id))
                .cloned()
            {
                out.push(Attachment {
                    filename: att.name.clone(),
                    mimetype: att.mime.clone(),
                    id: att_id,
                    url: super::media::attachment_url(port, token, hash, id, att_id, &att.name),
                });
            }
        }
        Ok(out)
    }

    async fn tracks(&self, hash: &str, id: usize) -> Result<Vec<SubtitleTrack>, String> {
        validate_hash(hash)?;
        let meta = self.ensure_media_meta(hash, id).await?;
        log::debug!(
            "torrent_tracks: {hash}/{id} -> {} tracks: {:?}",
            meta.tracks.len(),
            meta.tracks
                .iter()
                .map(|t| (t.number, t.track_type.clone(), t.language.clone()))
                .collect::<Vec<_>>()
        );
        Ok(meta.tracks)
    }

    async fn chapters(&self, hash: &str, id: usize) -> Result<Vec<Chapter>, String> {
        validate_hash(hash)?;
        let meta = self.ensure_media_meta(hash, id).await?;
        Ok(meta.chapters)
    }

    async fn subtitle_stream(&self, hash: &str, id: usize) -> Result<SubtitleSubscription, String> {
        validate_hash(hash)?;
        self.ensure_subtitle_extractor(hash, id);
        let (cues, receiver) = self.subtitle_taps.subscribe_cues(hash, id);
        Ok(SubtitleSubscription { cues, receiver })
    }

    async fn update_peer_counts(&self, hashes: &[String]) -> Result<Vec<PeerCountScrape>, String> {
        let clients = self.net.clients();
        let entries = scrape::scrape_public(&clients.proxy, hashes).await;
        Ok(entries
            .into_iter()
            .map(|entry| PeerCountScrape {
                hash: entry.hash,
                complete: entry.complete.to_string(),
                downloaded: entry.downloaded.to_string(),
                incomplete: entry.incomplete.to_string(),
            })
            .collect())
    }
}

/// Bind the BitTorrent peer listener to loopback unless the user explicitly
/// chose a fixed port. The ephemeral default port should not expose the peer
/// protocol to the LAN, while an explicit port keeps inbound peers working for
/// users who forward it on their router.
fn torrent_listen_addr(port: u16) -> SocketAddr {
    let ip = if port == 0 {
        Ipv4Addr::LOCALHOST
    } else {
        Ipv4Addr::UNSPECIFIED
    };
    SocketAddr::from((ip, port))
}

/// Start the librqbit session and the local streaming HTTP server.
pub async fn start_rqbit(
    settings: ClientSettings,
    download_dir: PathBuf,
    library_path: PathBuf,
    cache_dir: PathBuf,
    net: NetHandle,
) -> Result<Arc<RqbitBackend>, String> {
    tokio::fs::create_dir_all(&download_dir)
        .await
        .map_err(|e| format!("Failed to create download directory: {e}"))?;
    tokio::fs::create_dir_all(&cache_dir)
        .await
        .map_err(|e| format!("Failed to create torrent cache directory: {e}"))?;
    let cache_dir = tokio::fs::canonicalize(&cache_dir)
        .await
        .map_err(|e| format!("Failed to resolve torrent cache directory: {e}"))?;

    // Defense-in-depth peer blocklist for librqbit (in addition to the SOCKS5
    // egress filter). Written locally, so no network fetch can substitute it.
    let blocklist_path = cache_dir.join("p2p-blocklist.txt");
    let mut blocklist = String::new();
    {
        use std::fmt::Write as _;
        for (index, (start, end)) in
            crate::security::P2P_BLOCKLIST_RANGES.iter().enumerate()
        {
            let _ = writeln!(blocklist, "range{index}:{start}-{end}");
        }
    }
    tokio::fs::write(&blocklist_path, blocklist)
        .await
        .map_err(|e| format!("Failed to write P2P blocklist: {e}"))?;
    let blocklist_url = url::Url::from_file_path(&blocklist_path)
        .map_err(|_| "Failed to build P2P blocklist URL".to_string())?
        .to_string();

    // Every tracker request and outgoing peer connection goes through this
    // loopback SOCKS5 proxy, which resolves/throttles destinations and rejects
    // any non-public IP. DHT and LSD are disabled entirely because they use
    // UDP/multicast paths outside the proxy.
    let egress_proxy = FilteringSocksProxy::start(net.clone()).await?;

    let opts = SessionOptions {
        dht: None,
        disable_local_service_discovery: true,
        connect: Some(ConnectionOptions {
            proxy_url: Some(egress_proxy.url()),
            ..Default::default()
        }),
        blocklist_url: Some(blocklist_url),
        persistence: None,
        ratelimits: LimitsConfig {
            download_bps: download_limit(&settings),
            upload_bps: upload_limit(&settings),
        },
        peer_limit: Some(settings.max_conns.max(1)),
        listen: Some(ListenerOptions {
            listen_addr: torrent_listen_addr(settings.torrent_port),
            enable_upnp_port_forwarding: false,
            ipv4_only: true,
            ..Default::default()
        }),
        client_name_and_version: Some(format!("AnimeTV/{} (anesa-core)", env!("CARGO_PKG_VERSION"))),
        ..Default::default()
    };

    let session = Session::new_with_opts(download_dir.clone(), opts)
        .await
        .map_err(|e| format!("Failed to start torrent session: {e}"))?;

    let nat_state = NatState::default();

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|e| format!("Failed to bind streaming server: {e}"))?;
    let stream_port = listener
        .local_addr()
        .map_err(|e| format!("Failed to read streaming server address: {e}"))?
        .port();
    let token = random_token();

    let backend = Arc::new_cyclic(|weak| RqbitBackend {
        session,
        download_dir: RwLock::new(download_dir),
        library: LibraryStore::load(library_path),
        cache: TorrentCache::new(cache_dir),
        stream_port,
        stream_token: token.clone(),
        settings: RwLock::new(settings),
        attachments: RwLock::new(HashMap::new()),
        media_meta: RwLock::new(HashMap::new()),
        media_meta_locks: std::sync::Mutex::new(HashMap::new()),
        subtitle_taps: super::subtitles::SubtitleTapRegistry::default(),
        sources: SourceRegistry::new(),
        self_weak: weak.clone(),
        foreground_hash: RwLock::new(None),
        streaming_hashes: RwLock::new(HashSet::new()),
        net,
        _egress_proxy: egress_proxy,
        nat_state,
        probe_lock: tokio::sync::Mutex::new(()),
    });

    let app = stream_server::router(Arc::clone(&backend), token);
    tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            log::error!("Torrent stream server stopped: {e}");
        }
    });

    Ok(backend)
}

#[cfg(test)]
mod tests {
    use super::{looks_like_matroska, should_stream, torrent_listen_addr};
    use std::io::Write;
    use std::net::{Ipv4Addr, SocketAddr};
    use std::path::PathBuf;

    #[test]
    fn default_torrent_port_stays_loopback_only() {
        assert_eq!(
            torrent_listen_addr(0),
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0))
        );
        assert_eq!(
            torrent_listen_addr(6881),
            SocketAddr::from((Ipv4Addr::UNSPECIFIED, 6881))
        );
    }

    #[test]
    fn streaming_only_applies_to_foreground_downloads() {
        assert!(should_stream(false, true));
        assert!(!should_stream(true, true));
        assert!(!should_stream(false, false));
        assert!(!should_stream(true, false));
    }

    fn temp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("anesa-core-{name}-{}.tmp", std::process::id()))
    }

    #[test]
    fn detects_matroska_extensions_case_insensitively() {
        assert!(looks_like_matroska(std::path::Path::new("movie.MKV")));
        assert!(looks_like_matroska(std::path::Path::new("video.webm")));
        assert!(looks_like_matroska(std::path::Path::new("audio.mka")));
        assert!(looks_like_matroska(std::path::Path::new("video.mk3d")));
    }

    #[test]
    fn detects_matroska_by_ebml_magic_with_unusual_extension() {
        let path = temp_path("mkv-magic");
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(&[0x1A, 0x45, 0xDF, 0xA3, 0x00]).unwrap();
        drop(file);

        assert!(looks_like_matroska(&path));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn rejects_non_matroska_files() {
        let path = temp_path("not-mkv");
        std::fs::write(&path, b"definitely not matroska").unwrap();

        assert!(!looks_like_matroska(&path));
        let _ = std::fs::remove_file(&path);
    }
}
