//! Cache Module
//!
//! Multi-layer caching system for VeloServe.

use crate::config::{CacheConfig, CacheStorage};
use dashmap::DashMap;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use lru::LruCache;
use parking_lot::Mutex;
use redis::{Client, Commands, Connection};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashSet;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::{debug, info, warn};

/// When a page was made and from which files, to notice that it is outdated.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PageOrigin {
    /// Start of the request, in milliseconds since 1970. Not the end, so that a
    /// file changed while the page was being made counts as changed.
    made_at: u64,
    /// The file the page came from. `None` for entries that no file belongs to.
    file: Option<PathBuf>,
    /// Files that would have been used instead, had they existed.
    preferred: Vec<PathBuf>,
}

impl PageOrigin {
    pub fn starting_now() -> Self {
        Self {
            made_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
            ..Self::default()
        }
    }

    pub fn from_files(&self, file: &Path, preferred: Vec<PathBuf>) -> Self {
        Self {
            made_at: self.made_at,
            file: Some(file.to_path_buf()),
            preferred,
        }
    }

    /// Whether the same request could give another page now. Only looks at the
    /// files above, not at what a PHP script includes or reads from a database.
    fn is_outdated(&self) -> bool {
        let Some(file) = &self.file else {
            return false;
        };
        changed_at(file).is_none_or(|changed| changed >= self.made_at)
            || self.preferred.iter().any(|path| path.exists())
    }

    fn memory_size(&self) -> usize {
        self.file
            .iter()
            .chain(&self.preferred)
            .map(|path| path.as_os_str().len() + std::mem::size_of::<PathBuf>())
            .sum()
    }
}

/// The latest moment the file can have changed, in milliseconds since 1970.
/// `None` if it is gone.
///
/// On Unix this is the time of the last change of any kind. Unlike the
/// modification time, tools that copy or unpack files cannot set it to the past.
fn changed_at(path: &Path) -> Option<u64> {
    /// The kernel's clock for files lags behind by up to a timer tick.
    const CLOCK_LAG_MILLIS: u64 = 20;

    let metadata = fs::metadata(path).ok()?;
    #[cfg(unix)]
    let changed = {
        use std::os::unix::fs::MetadataExt;
        Duration::new(
            u64::try_from(metadata.ctime()).unwrap_or(0),
            u32::try_from(metadata.ctime_nsec()).unwrap_or(0),
        )
    };
    #[cfg(not(unix))]
    let changed = metadata
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();

    // Some file systems store whole seconds only.
    let uncertainty = if changed.subsec_nanos() == 0 {
        1000
    } else {
        CLOCK_LAG_MILLIS
    };
    Some(changed.as_millis() as u64 + uncertainty)
}

#[derive(Clone)]
struct CacheEntry {
    data: Vec<u8>,
    content_type: String,
    /// Response headers replayed verbatim on a hit. The writer is responsible
    /// for stripping hop-by-hop and per-response headers before storing them.
    headers: Vec<(String, String)>,
    tags: Vec<String>,
    created_at_epoch_secs: u64,
    ttl: Duration,
    stale_after: Duration,
    origin: PageOrigin,
}

impl CacheEntry {
    fn new(
        data: Vec<u8>,
        content_type: String,
        headers: Vec<(String, String)>,
        tags: Vec<String>,
        ttl: Duration,
        stale_after: Duration,
        origin: PageOrigin,
    ) -> Self {
        Self {
            data,
            content_type,
            headers,
            tags,
            created_at_epoch_secs: now_epoch_secs(),
            ttl,
            stale_after,
            origin,
        }
    }

    fn from_persisted(persisted: PersistedEntry) -> Self {
        Self {
            data: persisted.data,
            content_type: persisted.content_type,
            headers: persisted.headers,
            tags: persisted.tags,
            created_at_epoch_secs: persisted.created_at_epoch_secs,
            ttl: Duration::from_secs(persisted.ttl_seconds),
            stale_after: Duration::from_secs(persisted.stale_after_seconds),
            origin: persisted.origin,
        }
    }

    fn to_persisted(&self) -> PersistedEntry {
        PersistedEntry {
            key: String::new(),
            data: self.data.clone(),
            content_type: self.content_type.clone(),
            tags: self.tags.clone(),
            created_at_epoch_secs: self.created_at_epoch_secs,
            ttl_seconds: self.ttl.as_secs(),
            stale_after_seconds: self.stale_after.as_secs(),
            headers: self.headers.clone(),
            origin: self.origin.clone(),
        }
    }

    fn age_seconds(&self) -> u64 {
        now_epoch_secs().saturating_sub(self.created_at_epoch_secs)
    }

    fn is_expired(&self) -> bool {
        self.age_seconds() > self.ttl.as_secs()
    }

    fn is_stale(&self) -> bool {
        self.age_seconds() > self.stale_after.as_secs()
    }

    /// About how much memory the entry takes in L1 under `key`.
    ///
    /// Includes the copies of the key and tags in the LRU list and the tag
    /// index, so that many small pages cannot outgrow the limit unnoticed.
    fn memory_size(&self, key: &str) -> u64 {
        /// Struct fields, allocations and hash table slots of one entry.
        const ENTRY_OVERHEAD: usize = 512;
        /// The same for one header or tag.
        const ITEM_OVERHEAD: usize = 64;

        let headers: usize = self
            .headers
            .iter()
            .map(|(name, value)| name.len() + value.len() + ITEM_OVERHEAD)
            .sum();
        let tags: usize = self
            .tags
            .iter()
            .map(|tag| 2 * tag.len() + key.len() + ITEM_OVERHEAD)
            .sum();
        (self.data.len()
            + self.content_type.len()
            + 2 * key.len()
            + headers
            + tags
            + self.origin.memory_size()
            + ENTRY_OVERHEAD) as u64
    }
}

/// A cache hit: the stored body plus everything needed to rebuild the response
/// the application produced when the entry was written.
#[derive(Debug, Clone)]
pub struct CachedResponse {
    pub data: Vec<u8>,
    pub content_type: String,
    /// Extra response headers to replay, already filtered by the writer.
    pub headers: Vec<(String, String)>,
}

#[derive(Debug, Clone, Copy)]
pub struct CacheLifetime {
    pub ttl: Duration,
    pub stale_after: Duration,
}

impl CacheLifetime {
    pub fn new(ttl: Duration, stale_after: Duration) -> Self {
        let stale_after = stale_after.min(ttl);
        Self { ttl, stale_after }
    }

    pub fn from_ttl(ttl: Duration) -> Self {
        Self {
            ttl,
            stale_after: ttl,
        }
    }
}

#[derive(Default)]
struct LayerStats {
    hits: AtomicU64,
    misses: AtomicU64,
    writes: AtomicU64,
    evictions: AtomicU64,
    stale: AtomicU64,
    errors: AtomicU64,
    fallbacks: AtomicU64,
    ops: AtomicU64,
    op_latency_micros: AtomicU64,
}

#[derive(Default)]
struct CacheStats {
    l1: LayerStats,
    l2: LayerStats,
    size_bytes: AtomicU64,
}

const REDIS_ENTRY_VERSION: u8 = 4;

/// Start of every disk cache file. Files of older releases have a different
/// encoding; without this they could be misread instead of ignored.
const DISK_ENTRY_MAGIC: &[u8] = b"VSC3";

const REDIS_COMPRESSION_THRESHOLD_BYTES: usize = 1024;
const REDIS_RETRY_ATTEMPTS: u32 = 2;
const REDIS_TAG_INDEX_TTL_GRACE_SECS: u64 = 300;

#[derive(Serialize, Deserialize)]
struct RedisPersistedEntry {
    version: u8,
    content_type: String,
    tags: Vec<String>,
    created_at_epoch_secs: u64,
    ttl_seconds: u64,
    stale_after_seconds: u64,
    compressed: bool,
    data: Vec<u8>,
    /// Appended last for the same reason as `PersistedEntry::headers`: a v1
    /// payload ends after `data` and fails here instead of mis-parsing.
    headers: Vec<(String, String)>,
    origin: PageOrigin,
}

/// L2 layers are synchronous by design (`std::fs` on disk, the blocking redis
/// client over the network), so every call must be handed to the blocking pool
/// via [`run_l2`]. `'static` is what lets the layer be moved into that task.
trait PersistentCacheLayer: Send + Sync + 'static {
    fn get(&self, key: &str) -> Option<CacheEntry>;
    fn set(&self, key: &str, entry: &CacheEntry) -> std::io::Result<()>;
    fn remove(&self, key: &str) -> std::io::Result<()>;
    fn purge_by_tag(&self, tag: &str) -> std::io::Result<usize>;
    fn purge_by_prefix(&self, prefix: &str) -> std::io::Result<usize>;
    fn purge_all(&self) -> std::io::Result<usize>;
}

#[derive(Serialize, Deserialize)]
struct PersistedEntry {
    #[serde(default)]
    key: String,
    data: Vec<u8>,
    content_type: String,
    tags: Vec<String>,
    created_at_epoch_secs: u64,
    ttl_seconds: u64,
    stale_after_seconds: u64,
    /// Appended last on purpose: postcard is positional, so an entry written by
    /// an older build runs out of bytes here and is rejected as a miss rather
    /// than being mis-parsed into a different field.
    headers: Vec<(String, String)>,
    origin: PageOrigin,
}

/// Number of independent locks guarding the disk cache directory.
///
/// A single process-wide mutex serialized every L2 operation regardless of core
/// count. Sharding by key keeps same-key reads and writes mutually exclusive
/// while letting unrelated keys proceed in parallel.
const DISK_CACHE_LOCK_SHARDS: usize = 32;

struct DiskCacheLayer {
    root: PathBuf,
    io_locks: Vec<Mutex<()>>,
}

impl DiskCacheLayer {
    fn new(path: impl AsRef<Path>) -> std::io::Result<Self> {
        let root = path.as_ref().to_path_buf();
        fs::create_dir_all(&root)?;
        Ok(Self {
            root,
            io_locks: (0..DISK_CACHE_LOCK_SHARDS)
                .map(|_| Mutex::new(()))
                .collect(),
        })
    }

    fn shard_index(&self, key: &str) -> usize {
        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        (hasher.finish() % self.io_locks.len() as u64) as usize
    }

    /// Lock guarding a single key. Per-key operations take exactly one shard and
    /// never nest, so there is no lock order to violate.
    fn lock_key(&self, key: &str) -> parking_lot::MutexGuard<'_, ()> {
        self.io_locks[self.shard_index(key)].lock()
    }

    /// Lock the whole directory for a scan-and-delete pass. Always acquired in
    /// shard order, which is the only place more than one shard is held.
    fn lock_all(&self) -> Vec<parking_lot::MutexGuard<'_, ()>> {
        self.io_locks.iter().map(|lock| lock.lock()).collect()
    }

    fn key_path(&self, key: &str) -> PathBuf {
        self.root
            .join(format!("{}.bin", filesystem_safe_key(key.as_bytes())))
    }

    fn entry_paths(&self) -> std::io::Result<Vec<PathBuf>> {
        let mut files = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_file() {
                files.push(path);
            }
        }
        Ok(files)
    }

    fn read_entry(&self, path: &Path) -> Option<PersistedEntry> {
        let bytes = fs::read(path).ok()?;
        postcard::from_bytes(bytes.strip_prefix(DISK_ENTRY_MAGIC)?).ok()
    }

    fn write_entry(&self, path: &Path, entry: &PersistedEntry) -> std::io::Result<()> {
        let bytes = postcard::to_extend(entry, DISK_ENTRY_MAGIC.to_vec())
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
        fs::write(path, bytes)
    }
}

impl PersistentCacheLayer for DiskCacheLayer {
    fn get(&self, key: &str) -> Option<CacheEntry> {
        let _guard = self.lock_key(key);
        let path = self.key_path(key);
        let persisted = self.read_entry(&path)?;
        Some(CacheEntry::from_persisted(persisted))
    }

    fn set(&self, key: &str, entry: &CacheEntry) -> std::io::Result<()> {
        let _guard = self.lock_key(key);
        let path = self.key_path(key);
        let mut persisted = entry.to_persisted();
        persisted.key = key.to_string();
        self.write_entry(&path, &persisted)
    }

    fn remove(&self, key: &str) -> std::io::Result<()> {
        let _guard = self.lock_key(key);
        let path = self.key_path(key);
        if path.exists() {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    fn purge_by_tag(&self, tag: &str) -> std::io::Result<usize> {
        let _guards = self.lock_all();
        let mut removed = 0;
        for path in self.entry_paths()? {
            if let Some(entry) = self.read_entry(&path) {
                if entry.tags.iter().any(|current| current == tag) {
                    fs::remove_file(path)?;
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }

    fn purge_by_prefix(&self, prefix: &str) -> std::io::Result<usize> {
        let _guards = self.lock_all();
        let mut removed = 0;
        for path in self.entry_paths()? {
            if let Some(entry) = self.read_entry(&path) {
                if entry.key.starts_with(prefix) {
                    fs::remove_file(path)?;
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }

    fn purge_all(&self) -> std::io::Result<usize> {
        let _guards = self.lock_all();
        let mut removed = 0;
        for path in self.entry_paths()? {
            fs::remove_file(path)?;
            removed += 1;
        }
        Ok(removed)
    }
}

struct RedisCacheLayer {
    client: Client,
    pool: Mutex<Vec<Connection>>,
    max_pool_size: usize,
    namespace: String,
}

impl RedisCacheLayer {
    fn new(redis_url: &str) -> std::io::Result<Self> {
        let client = Client::open(redis_url).map_err(to_io_error)?;

        Ok(Self {
            client,
            pool: Mutex::new(Vec::new()),
            max_pool_size: 8,
            namespace: "veloserve:v1".to_string(),
        })
    }

    fn entry_key(&self, key: &str) -> String {
        format!("{}:entry:{}", self.namespace, key)
    }

    fn tag_key(&self, tag: &str) -> String {
        format!("{}:tag:{}", self.namespace, normalize_cache_key(tag))
    }

    fn key_index_key(&self) -> String {
        format!("{}:keys", self.namespace)
    }

    fn acquire_connection(&self) -> std::io::Result<Connection> {
        if let Some(conn) = self.pool.lock().pop() {
            return Ok(conn);
        }
        self.client
            .get_connection()
            .map_err(|err| to_io_error(format!("redis connection failed: {}", err)))
    }

    fn release_connection(&self, conn: Connection) {
        let mut pool = self.pool.lock();
        if pool.len() < self.max_pool_size {
            pool.push(conn);
        }
    }

    fn with_conn<T, F>(&self, mut op: F) -> std::io::Result<T>
    where
        F: FnMut(&mut Connection) -> redis::RedisResult<T>,
    {
        for attempt in 0..=REDIS_RETRY_ATTEMPTS {
            let mut conn = self.acquire_connection()?;
            match op(&mut conn) {
                Ok(value) => {
                    self.release_connection(conn);
                    return Ok(value);
                }
                Err(err) => {
                    drop(conn);
                    if attempt == REDIS_RETRY_ATTEMPTS {
                        return Err(to_io_error(err));
                    }
                }
            }
        }

        Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "redis retry budget exhausted",
        ))
    }

    fn serialize_entry(entry: &CacheEntry) -> std::io::Result<Vec<u8>> {
        let (compressed, data) = if entry.data.len() >= REDIS_COMPRESSION_THRESHOLD_BYTES {
            let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
            encoder.write_all(&entry.data)?;
            let compressed = encoder.finish()?;
            if compressed.len() < entry.data.len() {
                (true, compressed)
            } else {
                (false, entry.data.clone())
            }
        } else {
            (false, entry.data.clone())
        };

        let persisted = RedisPersistedEntry {
            version: REDIS_ENTRY_VERSION,
            content_type: entry.content_type.clone(),
            tags: entry.tags.clone(),
            created_at_epoch_secs: entry.created_at_epoch_secs,
            ttl_seconds: entry.ttl.as_secs(),
            stale_after_seconds: entry.stale_after.as_secs(),
            compressed,
            data,
            headers: entry.headers.clone(),
            origin: entry.origin.clone(),
        };

        postcard::to_stdvec(&persisted)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err.to_string()))
    }

    fn deserialize_entry(raw: &[u8]) -> Option<CacheEntry> {
        let persisted: RedisPersistedEntry = postcard::from_bytes(raw).ok()?;
        if persisted.version != REDIS_ENTRY_VERSION {
            return None;
        }

        let data = if persisted.compressed {
            let mut decoder = GzDecoder::new(persisted.data.as_slice());
            let mut out = Vec::new();
            decoder.read_to_end(&mut out).ok()?;
            out
        } else {
            persisted.data
        };

        Some(CacheEntry {
            data,
            content_type: persisted.content_type,
            headers: persisted.headers,
            tags: persisted.tags,
            created_at_epoch_secs: persisted.created_at_epoch_secs,
            ttl: Duration::from_secs(persisted.ttl_seconds),
            stale_after: Duration::from_secs(persisted.stale_after_seconds),
            origin: persisted.origin,
        })
    }

    fn remove_internal(&self, conn: &mut Connection, key: &str) -> redis::RedisResult<bool> {
        let entry_key = self.entry_key(key);
        let key_index_key = self.key_index_key();

        let raw: Option<Vec<u8>> = conn.get(&entry_key)?;
        let mut removed = false;

        if let Some(raw) = raw {
            if let Some(entry) = Self::deserialize_entry(&raw) {
                for tag in entry.tags {
                    let _: usize = conn.srem(self.tag_key(&tag), key)?;
                }
            }
            let deleted: usize = conn.del(&entry_key)?;
            removed = deleted > 0;
        }

        let _: usize = conn.srem(key_index_key, key)?;
        Ok(removed)
    }
}

impl PersistentCacheLayer for RedisCacheLayer {
    fn get(&self, key: &str) -> Option<CacheEntry> {
        let entry_key = self.entry_key(key);
        let raw = self
            .with_conn(|conn| conn.get::<_, Option<Vec<u8>>>(&entry_key))
            .ok()?;
        raw.and_then(|bytes| Self::deserialize_entry(&bytes))
    }

    fn set(&self, key: &str, entry: &CacheEntry) -> std::io::Result<()> {
        let entry_key = self.entry_key(key);
        let key_index_key = self.key_index_key();
        let payload = Self::serialize_entry(entry)?;
        let ttl_secs = entry.ttl.as_secs().max(1);
        let tag_ttl = ttl_secs.saturating_add(REDIS_TAG_INDEX_TTL_GRACE_SECS);

        self.with_conn(|conn| {
            let _: () = conn.set_ex(&entry_key, payload.clone(), ttl_secs)?;
            let _: usize = conn.sadd(&key_index_key, key)?;
            for tag in &entry.tags {
                let tag_key = self.tag_key(tag);
                let _: usize = conn.sadd(&tag_key, key)?;
                let _: bool = conn.expire(&tag_key, tag_ttl as i64)?;
            }
            Ok(())
        })
    }

    fn remove(&self, key: &str) -> std::io::Result<()> {
        self.with_conn(|conn| self.remove_internal(conn, key).map(|_| ()))
    }

    fn purge_by_tag(&self, tag: &str) -> std::io::Result<usize> {
        let tag_key = self.tag_key(tag);
        self.with_conn(|conn| {
            let keys: Vec<String> = conn.smembers(&tag_key)?;
            let mut removed = 0usize;
            for key in &keys {
                if self.remove_internal(conn, key)? {
                    removed += 1;
                }
            }
            let _: usize = conn.del(&tag_key)?;
            Ok(removed)
        })
    }

    fn purge_by_prefix(&self, prefix: &str) -> std::io::Result<usize> {
        let key_index_key = self.key_index_key();
        self.with_conn(|conn| {
            let keys: Vec<String> = conn.smembers(&key_index_key)?;
            let mut removed = 0usize;
            for key in keys {
                if key.starts_with(prefix) && self.remove_internal(conn, &key)? {
                    removed += 1;
                }
            }
            Ok(removed)
        })
    }

    fn purge_all(&self) -> std::io::Result<usize> {
        let key_index_key = self.key_index_key();
        self.with_conn(|conn| {
            let keys: Vec<String> = conn.smembers(&key_index_key)?;
            let mut removed = 0usize;
            for key in keys {
                if self.remove_internal(conn, &key)? {
                    removed += 1;
                }
            }
            let _: usize = conn.del(&key_index_key)?;
            Ok(removed)
        })
    }
}

/// Outcome of a single L2 lookup, resolved entirely on the blocking pool so an
/// expired or stale entry is evicted without a second round trip.
enum L2Lookup {
    Hit(CacheEntry),
    Expired,
    Stale,
    Miss,
}

/// Run one L2 cache operation on tokio's blocking pool.
///
/// Both layers do synchronous I/O, so calling them straight from a request
/// future parks a runtime worker for the whole operation. Returns `None` when
/// the blocking task itself could not be completed.
async fn run_l2<T, F>(layer: &Arc<dyn PersistentCacheLayer>, op: F) -> Option<T>
where
    F: FnOnce(&dyn PersistentCacheLayer) -> T + Send + 'static,
    T: Send + 'static,
{
    let layer = Arc::clone(layer);
    match tokio::task::spawn_blocking(move || op(layer.as_ref())).await {
        Ok(value) => Some(value),
        Err(err) => {
            warn!("L2 cache operation did not complete: {}", err);
            None
        }
    }
}

/// Cache manager
///
/// Every key in `l1_cache` is also in `l1_lru`, and in `tag_index` under each
/// of its tags. An entry missing from the LRU list could never be evicted, one
/// missing from the tag index could not be purged by tag. To keep it that way,
/// all changes to the three happen while holding the `l1_lru` lock, which is
/// taken first: never lock it while holding a reference into either map.
pub struct CacheManager {
    l1_cache: DashMap<String, CacheEntry>,
    /// Unbounded, because `max_memory` is what limits L1.
    l1_lru: Mutex<LruCache<String, ()>>,
    tag_index: DashMap<String, HashSet<String>>,
    config: CacheConfig,
    stats: CacheStats,
    max_memory: u64,
    l2_cache: Option<Arc<dyn PersistentCacheLayer>>,
}

impl CacheManager {
    /// Create a new cache manager
    pub fn new(config: &CacheConfig) -> Self {
        let l2_cache = Self::build_l2_layer(config);
        Self::with_l2_layer(config, l2_cache)
    }

    fn build_l2_layer(config: &CacheConfig) -> Option<Arc<dyn PersistentCacheLayer>> {
        if !config.l2_enabled {
            return None;
        }

        match config.storage {
            CacheStorage::Redis => {
                let Some(redis_url) = config.redis_url.as_deref() else {
                    warn!(
                        "Redis cache storage selected but cache.redis_url is not set; disabling L2"
                    );
                    return None;
                };

                match RedisCacheLayer::new(redis_url) {
                    Ok(layer) => Some(Arc::new(layer) as Arc<dyn PersistentCacheLayer>),
                    Err(err) => {
                        warn!("Failed to initialize Redis cache layer: {}", err);
                        None
                    }
                }
            }
            CacheStorage::Memory | CacheStorage::Disk => {
                match DiskCacheLayer::new(&config.disk_path) {
                    Ok(layer) => Some(Arc::new(layer) as Arc<dyn PersistentCacheLayer>),
                    Err(err) => {
                        warn!(
                            "Failed to initialize L2 disk cache at {}: {}",
                            config.disk_path, err
                        );
                        None
                    }
                }
            }
        }
    }

    fn with_l2_layer(
        config: &CacheConfig,
        l2_cache: Option<Arc<dyn PersistentCacheLayer>>,
    ) -> Self {
        let max_memory = parse_size(&config.memory_limit);

        info!(
            "Initializing cache: l1_enabled={}, l2_enabled={}, storage={:?}, max_memory={}",
            config.l1_enabled,
            l2_cache.is_some(),
            config.storage,
            config.memory_limit
        );

        Self {
            l1_cache: DashMap::new(),
            l1_lru: Mutex::new(LruCache::unbounded()),
            tag_index: DashMap::new(),
            config: config.clone(),
            stats: CacheStats::default(),
            max_memory,
            l2_cache,
        }
    }

    /// Get an entry from cache
    pub async fn get(&self, key: &str) -> Option<Vec<u8>> {
        self.get_with_metadata(key).await.map(|hit| hit.data)
    }

    /// Get an entry together with the response metadata needed to rebuild the
    /// reply the application originally produced.
    pub async fn get_with_metadata(&self, key: &str) -> Option<CachedResponse> {
        if !self.config.enable {
            return None;
        }

        let key = normalize_cache_key(key);

        if self.config.l1_enabled {
            if let Some(entry) = self.l1_cache.get(&key) {
                if entry.is_expired() {
                    drop(entry);
                    self.remove_l1(&key);
                    self.stats.l1.misses.fetch_add(1, Ordering::Relaxed);
                } else if entry.is_stale() || entry.origin.is_outdated() {
                    drop(entry);
                    self.remove_l1(&key);
                    self.stats.l1.stale.fetch_add(1, Ordering::Relaxed);
                    self.stats.l1.misses.fetch_add(1, Ordering::Relaxed);
                } else {
                    let hit = CachedResponse {
                        data: entry.data.clone(),
                        content_type: entry.content_type.clone(),
                        headers: entry.headers.clone(),
                    };
                    drop(entry);
                    self.l1_lru.lock().promote(&key);
                    self.stats.l1.hits.fetch_add(1, Ordering::Relaxed);
                    debug!("L1 cache hit: {}", key);
                    return Some(hit);
                }
            } else {
                self.stats.l1.misses.fetch_add(1, Ordering::Relaxed);
            }
        }

        if let Some(l2) = &self.l2_cache {
            let started = Instant::now();
            let lookup_key = key.clone();
            // Lookup and the eviction it may imply run as one blocking task, so
            // an expired entry costs one hop off the runtime rather than two.
            let lookup = run_l2(l2, move |layer| match layer.get(&lookup_key) {
                Some(entry) if entry.is_expired() => {
                    let _ = layer.remove(&lookup_key);
                    L2Lookup::Expired
                }
                Some(entry) if entry.is_stale() || entry.origin.is_outdated() => {
                    let _ = layer.remove(&lookup_key);
                    L2Lookup::Stale
                }
                Some(entry) => L2Lookup::Hit(entry),
                None => L2Lookup::Miss,
            })
            .await;

            match lookup {
                Some(L2Lookup::Hit(entry)) => {
                    self.record_l2_op(started, true);
                    self.stats.l2.hits.fetch_add(1, Ordering::Relaxed);
                    debug!("L2 cache hit: {}", key);

                    if self.config.l1_enabled {
                        self.write_l1(&key, entry.clone());
                    }

                    return Some(CachedResponse {
                        data: entry.data,
                        content_type: entry.content_type,
                        headers: entry.headers,
                    });
                }
                Some(L2Lookup::Expired) => {
                    self.record_l2_op(started, true);
                    self.stats.l2.misses.fetch_add(1, Ordering::Relaxed);
                    return None;
                }
                Some(L2Lookup::Stale) => {
                    self.record_l2_op(started, true);
                    self.stats.l2.stale.fetch_add(1, Ordering::Relaxed);
                    self.stats.l2.misses.fetch_add(1, Ordering::Relaxed);
                    return None;
                }
                Some(L2Lookup::Miss) => {
                    self.record_l2_op(started, true);
                    self.stats.l2.misses.fetch_add(1, Ordering::Relaxed);
                }
                None => {
                    self.record_l2_op(started, false);
                    self.stats.l2.misses.fetch_add(1, Ordering::Relaxed);
                }
            }
        }

        None
    }

    /// Store an entry in cache using default layer policy, replaying no extra
    /// headers on a hit.
    pub async fn set(&self, key: &str, data: Vec<u8>, content_type: &str, tags: Vec<String>) {
        if !self.config.enable {
            return;
        }

        let ttl = Duration::from_secs(self.config.default_ttl);
        self.set_with_ttl(
            key,
            data,
            content_type,
            Vec::new(),
            tags,
            ttl,
            PageOrigin::default(),
        )
        .await;
    }

    /// Store an entry with custom ttl and default stale policy.
    #[allow(clippy::too_many_arguments)]
    pub async fn set_with_ttl(
        &self,
        key: &str,
        data: Vec<u8>,
        content_type: &str,
        headers: Vec<(String, String)>,
        tags: Vec<String>,
        ttl: Duration,
        origin: PageOrigin,
    ) {
        self.set_with_lifetime(
            key,
            data,
            content_type,
            headers,
            tags,
            CacheLifetime::from_ttl(ttl),
            origin,
        )
        .await;
    }

    /// Store an entry with explicit ttl/stale policy.
    ///
    /// `headers` are replayed verbatim on every hit, so the caller must have
    /// already stripped hop-by-hop and per-response headers from them.
    #[allow(clippy::too_many_arguments)]
    pub async fn set_with_lifetime(
        &self,
        key: &str,
        data: Vec<u8>,
        content_type: &str,
        headers: Vec<(String, String)>,
        tags: Vec<String>,
        lifetime: CacheLifetime,
        origin: PageOrigin,
    ) {
        if !self.config.enable {
            return;
        }

        let key = normalize_cache_key(key);
        let entry = CacheEntry::new(
            data,
            content_type.to_string(),
            headers,
            tags,
            lifetime.ttl,
            lifetime.stale_after,
            origin,
        );

        // Captured before `entry` is handed to the blocking pool below, so the
        // L2 write does not need a second copy of the body just to log its size.
        let entry_len = entry.data.len();
        let entry_ttl = entry.ttl;
        let entry_stale_after = entry.stale_after;

        if self.config.l1_enabled {
            self.write_l1(&key, entry.clone());
        }

        if let Some(l2) = &self.l2_cache {
            let started = Instant::now();
            let write_key = key.clone();
            match run_l2(l2, move |layer| layer.set(&write_key, &entry)).await {
                Some(Ok(())) => {
                    self.record_l2_op(started, true);
                    self.stats.l2.writes.fetch_add(1, Ordering::Relaxed);
                }
                Some(Err(err)) => {
                    self.record_l2_op(started, false);
                    warn!("Failed to write L2 cache key {}: {}", key, err);
                }
                None => {
                    self.record_l2_op(started, false);
                    warn!("Failed to write L2 cache key {}: blocking task failed", key);
                }
            }
        }

        debug!(
            "Cache set: {} ({} bytes, ttl={:?}, stale_after={:?})",
            key, entry_len, entry_ttl, entry_stale_after
        );
    }

    /// Remove an entry from all cache layers.
    pub async fn remove(&self, key: &str) {
        let _ = self.remove_with_count(key).await;
    }

    /// Remove an entry from all cache layers and return affected entry count.
    pub async fn remove_with_count(&self, key: &str) -> usize {
        let key = normalize_cache_key(key);
        let mut affected = 0usize;
        if self.remove_l1(&key) {
            affected += 1;
        }

        if let Some(l2) = &self.l2_cache {
            let started = Instant::now();
            let remove_key = key.clone();
            let outcome = run_l2(l2, move |layer| {
                let existed = layer.get(&remove_key).is_some();
                (existed, layer.remove(&remove_key))
            })
            .await;

            match outcome {
                Some((existed_in_l2, Ok(()))) => {
                    self.record_l2_op(started, true);
                    if existed_in_l2 {
                        affected += 1;
                    }
                }
                Some((_, Err(err))) => {
                    self.record_l2_op(started, false);
                    warn!("Failed to remove L2 cache key {}: {}", key, err);
                }
                None => {
                    self.record_l2_op(started, false);
                    warn!(
                        "Failed to remove L2 cache key {}: blocking task failed",
                        key
                    );
                }
            }
        }

        affected
    }

    /// Purge all entries with a specific tag
    pub async fn purge_by_tag(&self, tag: &str) {
        let _ = self.purge_by_tag_count(tag).await;
    }

    /// Purge all entries with a specific tag and return affected entry count.
    pub async fn purge_by_tag_count(&self, tag: &str) -> usize {
        info!("Purging cache entries with tag: {}", tag);
        let mut affected = 0usize;

        if let Some((_, keys)) = self.tag_index.remove(tag) {
            for key in keys {
                if self.remove_l1(&key) {
                    affected += 1;
                }
            }
        }

        if let Some(l2) = &self.l2_cache {
            let started = Instant::now();
            let purge_tag = tag.to_string();
            match run_l2(l2, move |layer| layer.purge_by_tag(&purge_tag)).await {
                Some(Ok(removed)) => {
                    self.record_l2_op(started, true);
                    affected += removed;
                }
                Some(Err(err)) => {
                    self.record_l2_op(started, false);
                    warn!("Failed to purge L2 tag {}: {}", tag, err);
                }
                None => {
                    self.record_l2_op(started, false);
                    warn!("Failed to purge L2 tag {}: blocking task failed", tag);
                }
            }
        }

        affected
    }

    /// Purge all entries whose key starts with a prefix.
    pub async fn purge_by_prefix(&self, prefix: &str) {
        let _ = self.purge_by_prefix_count(prefix).await;
    }

    /// Purge all entries whose key starts with a prefix and return affected entry count.
    pub async fn purge_by_prefix_count(&self, prefix: &str) -> usize {
        let prefix = normalize_cache_key(prefix);
        let mut affected = 0usize;
        let keys: Vec<String> = self
            .l1_cache
            .iter()
            .filter(|entry| entry.key().starts_with(&prefix))
            .map(|entry| entry.key().clone())
            .collect();

        for key in keys {
            if self.remove_l1(&key) {
                affected += 1;
            }
        }

        if let Some(l2) = &self.l2_cache {
            let started = Instant::now();
            let purge_prefix = prefix.clone();
            match run_l2(l2, move |layer| layer.purge_by_prefix(&purge_prefix)).await {
                Some(Ok(removed)) => {
                    self.record_l2_op(started, true);
                    affected += removed;
                }
                Some(Err(err)) => {
                    self.record_l2_op(started, false);
                    warn!("Failed to purge L2 key prefix {}: {}", prefix, err);
                }
                None => {
                    self.record_l2_op(started, false);
                    warn!(
                        "Failed to purge L2 key prefix {}: blocking task failed",
                        prefix
                    );
                }
            }
        }

        affected
    }

    /// Purge all cache entries.
    pub async fn purge_all(&self) {
        info!("Purging all cache entries");

        {
            let mut lru = self.l1_lru.lock();
            while let Some((key, ())) = lru.pop_lru() {
                self.forget_l1(&key);
            }
        }

        self.stats.l1.evictions.fetch_add(1, Ordering::Relaxed);

        if let Some(l2) = &self.l2_cache {
            let started = Instant::now();
            match run_l2(l2, |layer| layer.purge_all()).await {
                Some(Ok(removed)) => {
                    self.record_l2_op(started, true);
                    if removed > 0 {
                        self.stats
                            .l2
                            .evictions
                            .fetch_add(removed as u64, Ordering::Relaxed);
                    }
                }
                Some(Err(err)) => {
                    self.record_l2_op(started, false);
                    warn!("Failed to purge all L2 entries: {}", err)
                }
                None => {
                    self.record_l2_op(started, false);
                    warn!("Failed to purge all L2 entries: blocking task failed")
                }
            }
        }
    }

    /// Get cache statistics
    pub fn stats(&self) -> serde_json::Value {
        let l1_hits = self.stats.l1.hits.load(Ordering::Relaxed);
        let l1_misses = self.stats.l1.misses.load(Ordering::Relaxed);
        let l2_hits = self.stats.l2.hits.load(Ordering::Relaxed);
        let l2_misses = self.stats.l2.misses.load(Ordering::Relaxed);

        json!({
            "enabled": self.config.enable,
            "entries": self.l1_cache.len(),
            "size_bytes": self.stats.size_bytes.load(Ordering::Relaxed),
            "max_memory": self.max_memory,
            "l1": {
                "enabled": self.config.l1_enabled,
                "hits": l1_hits,
                "misses": l1_misses,
                "writes": self.stats.l1.writes.load(Ordering::Relaxed),
                "evictions": self.stats.l1.evictions.load(Ordering::Relaxed),
                "stale": self.stats.l1.stale.load(Ordering::Relaxed)
            },
            "l2": {
                "enabled": self.l2_cache.is_some(),
                "hits": l2_hits,
                "misses": l2_misses,
                "writes": self.stats.l2.writes.load(Ordering::Relaxed),
                "evictions": self.stats.l2.evictions.load(Ordering::Relaxed),
                "stale": self.stats.l2.stale.load(Ordering::Relaxed),
                "errors": self.stats.l2.errors.load(Ordering::Relaxed),
                "fallbacks": self.stats.l2.fallbacks.load(Ordering::Relaxed),
                "ops": self.stats.l2.ops.load(Ordering::Relaxed),
                "latency_ms_avg": avg_latency_ms(
                    self.stats.l2.op_latency_micros.load(Ordering::Relaxed),
                    self.stats.l2.ops.load(Ordering::Relaxed)
                )
            },
            "hit_rate": hit_rate(l1_hits + l2_hits, l1_misses + l2_misses),
        })
    }

    fn record_l2_op(&self, started: Instant, ok: bool) {
        self.stats.l2.ops.fetch_add(1, Ordering::Relaxed);
        self.stats
            .l2
            .op_latency_micros
            .fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        if !ok {
            self.stats.l2.errors.fetch_add(1, Ordering::Relaxed);
            self.stats.l2.fallbacks.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn remove_l1(&self, key: &str) -> bool {
        let mut lru = self.l1_lru.lock();
        lru.pop(key);
        self.forget_l1(key)
    }

    /// Take an entry out of the map and the tag index. The caller holds the
    /// `l1_lru` lock and has removed, or is about to replace, the key there.
    fn forget_l1(&self, key: &str) -> bool {
        let Some((_, entry)) = self.l1_cache.remove(key) else {
            return false;
        };

        self.stats
            .size_bytes
            .fetch_sub(entry.memory_size(key), Ordering::Relaxed);

        for tag in &entry.tags {
            if let Some(mut keys) = self.tag_index.get_mut(tag) {
                keys.remove(key);
            }
            self.tag_index.remove_if(tag, |_, keys| keys.is_empty());
        }

        true
    }

    fn write_l1(&self, key: &str, entry: CacheEntry) {
        let entry_size = entry.memory_size(key);
        let mut lru = self.l1_lru.lock();

        self.forget_l1(key);

        if entry_size > self.max_memory {
            lru.pop(key);
            return;
        }

        for tag in &entry.tags {
            self.tag_index
                .entry(tag.clone())
                .or_default()
                .insert(key.to_string());
        }
        self.l1_cache.insert(key.to_string(), entry);
        lru.put(key.to_string(), ());
        self.stats.l1.writes.fetch_add(1, Ordering::Relaxed);

        let used = self
            .stats
            .size_bytes
            .fetch_add(entry_size, Ordering::Relaxed)
            + entry_size;
        if used > self.max_memory {
            self.evict_l1(&mut lru);
        }
    }

    /// Drop the least recently used entries until L1 is at 80% of its limit,
    /// always keeping the newest one.
    fn evict_l1(&self, lru: &mut LruCache<String, ()>) {
        let target = self.max_memory / 10 * 8;
        let mut evicted = 0;

        while lru.len() > 1 && self.stats.size_bytes.load(Ordering::Relaxed) > target {
            let Some((key, ())) = lru.pop_lru() else {
                break;
            };
            self.forget_l1(&key);
            evicted += 1;
        }

        debug!("Evicted {} L1 cache entries", evicted);
        self.stats
            .l1
            .evictions
            .fetch_add(evicted, Ordering::Relaxed);
    }
}

/// Normalize cache key to a deterministic file-safe representation.
pub fn normalize_cache_key(raw: &str) -> String {
    let raw = raw.trim();
    let mut key = String::with_capacity(raw.len());

    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, ':' | '/' | '_' | '-' | '.') {
            key.push(ch);
        } else {
            key.push('_');
        }
    }

    key
}

fn filesystem_safe_key(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let ch = *byte as char;
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            out.push(ch);
        } else {
            out.push_str(&format!("{:02x}", byte));
        }
    }
    out
}

/// Build deterministic cache key for page responses.
pub fn build_page_cache_key(host: &str, path_and_query: &str) -> String {
    let normalized_host = host
        .trim()
        .split(':')
        .next()
        .unwrap_or("localhost")
        .to_ascii_lowercase();

    let path = percent_encoding::percent_decode_str(path_and_query)
        .decode_utf8_lossy()
        .to_string();
    let path = normalize_path(&path);

    normalize_cache_key(&format!("page:{}:{}", normalized_host, path))
}

/// Build scoped cache key that avoids collisions across app/site/store/variant dimensions.
///
/// `is_https` scopes the key by scheme. PHP output depends on it — WordPress
/// builds `http://` or `https://` URLs from `$_SERVER['HTTPS']` — so an entry
/// rendered for a plain-HTTP request must not be served to a TLS client.
/// The scheme is appended after the `page:<host>:<path>` prefix that
/// `purge_by_prefix` matches on, so invalidation still reaches both schemes.
pub fn build_page_cache_key_scoped(
    host: &str,
    site: Option<&str>,
    store: Option<&str>,
    variant: Option<&str>,
    path_and_query: &str,
    is_https: bool,
) -> String {
    let base = build_page_cache_key(host, path_and_query);
    let site = normalize_cache_key_part(site.unwrap_or(host));
    let store = normalize_cache_key_part(store.unwrap_or("default"));
    let variant = normalize_cache_key_part(variant.unwrap_or("default"));
    let scheme = if is_https { "https" } else { "http" };
    normalize_cache_key(&format!(
        "{}:site:{}:store:{}:variant:{}:scheme:{}",
        base, site, store, variant, scheme
    ))
}

/// Normalize a single request header value for use in the vary dimension of a cache key.
///
/// Lowercases and trims the value, then sorts its comma-separated tokens, so that
/// `gzip, deflate` and `deflate,gzip` map to one cache entry instead of two.
/// Token parameters such as `;q=0` are kept, because they change what the
/// application returns and must therefore stay separate variants.
pub fn normalize_vary_value(raw: &str) -> String {
    let mut tokens: Vec<String> = raw
        .split(',')
        .map(|token| token.trim().to_ascii_lowercase())
        .filter(|token| !token.is_empty())
        .collect();
    tokens.sort();
    tokens.dedup();
    tokens.join(",")
}

/// Append the vary dimension to a scoped page cache key.
///
/// `values` pairs each header name from the vhost's `[virtualhost.cache] vary`
/// list with the value that header had on the request, or `None` when it was
/// absent. Absent and present-but-empty are kept distinct so a client that sends
/// no `Accept-Encoding` never receives a response negotiated for one that did.
///
/// Returns `scoped_key` unchanged when no vary headers are configured, so vhosts
/// without the setting keep the keys they already have on disk. It is taken by
/// value so that case costs a move rather than a copy on every cacheable request.
pub fn build_page_cache_key_with_vary(
    scoped_key: String,
    values: &[(String, Option<String>)],
) -> String {
    if values.is_empty() {
        return scoped_key;
    }

    let mut parts: Vec<String> = values
        .iter()
        .map(|(name, value)| match value {
            Some(value) => format!(
                "{}={}",
                name.to_ascii_lowercase(),
                normalize_vary_value(value)
            ),
            None => format!("{}!", name.to_ascii_lowercase()),
        })
        .collect();
    parts.sort();
    parts.dedup();

    // Hashed rather than inlined: header values are unbounded, and the L2 disk
    // layer hex-expands the key into a filename. Truncating instead would merge
    // distinct variants into one entry.
    //
    // SHA-256 rather than `DefaultHasher`: these keys outlive the process on
    // disk and in Redis, and std makes no promise that `DefaultHasher` output
    // stays the same across Rust releases. A collision-resistant hash also
    // keeps a client from crafting a header value whose key lands on another
    // variant's entry.
    let digest = ring::digest::digest(&ring::digest::SHA256, parts.join("\u{1f}").as_bytes());
    let hex: String = digest.as_ref()[..16]
        .iter()
        .map(|byte| format!("{:02x}", byte))
        .collect();

    format!("{}:vary:{}", scoped_key, hex)
}

fn normalize_cache_key_part(raw: &str) -> String {
    let normalized = normalize_cache_key(raw);
    if normalized.is_empty() {
        "default".to_string()
    } else if normalized.len() > 64 {
        normalized[..64].to_string()
    } else {
        normalized
    }
}

fn normalize_path(path: &str) -> String {
    let path = if path.is_empty() { "/" } else { path };
    let mut normalized = String::with_capacity(path.len());
    let mut last_was_slash = false;

    for ch in path.chars() {
        if ch == '/' {
            if !last_was_slash {
                normalized.push('/');
            }
            last_was_slash = true;
        } else {
            normalized.push(ch);
            last_was_slash = false;
        }
    }

    if normalized.is_empty() {
        "/".to_string()
    } else if normalized != "/" {
        normalized.trim_end_matches('/').to_string()
    } else {
        normalized
    }
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn to_io_error(err: impl std::fmt::Display) -> std::io::Error {
    std::io::Error::other(err.to_string())
}

fn hit_rate(hits: u64, misses: u64) -> f64 {
    let total = hits + misses;
    if total == 0 {
        0.0
    } else {
        (hits as f64 / total as f64) * 100.0
    }
}

fn avg_latency_ms(total_micros: u64, ops: u64) -> f64 {
    if ops == 0 {
        0.0
    } else {
        (total_micros as f64 / ops as f64) / 1000.0
    }
}

/// Parse size string (e.g., "512M", "2G") to bytes
fn parse_size(s: &str) -> u64 {
    let s = s.trim().to_uppercase();

    if let Some(num) = s.strip_suffix('G') {
        num.parse::<u64>().unwrap_or(1) * 1024 * 1024 * 1024
    } else if let Some(num) = s.strip_suffix('M') {
        num.parse::<u64>().unwrap_or(512) * 1024 * 1024
    } else if let Some(num) = s.strip_suffix('K') {
        num.parse::<u64>().unwrap_or(1) * 1024
    } else {
        s.parse::<u64>().unwrap_or(512 * 1024 * 1024)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_parse_size() {
        assert_eq!(parse_size("512M"), 512 * 1024 * 1024);
        assert_eq!(parse_size("2G"), 2 * 1024 * 1024 * 1024);
        assert_eq!(parse_size("1024K"), 1024 * 1024);
        assert_eq!(parse_size("1048576"), 1_048_576);
    }

    #[test]
    fn test_build_page_cache_key() {
        assert_eq!(
            build_page_cache_key("Example.com:8080", "//shop///products/"),
            "page:example.com:/shop/products"
        );
    }

    #[test]
    fn test_build_page_cache_key_scoped() {
        assert_eq!(
            build_page_cache_key_scoped(
                "Example.com:8080",
                Some("site-a"),
                Some("store-en"),
                Some("mobile"),
                "/catalog/a.html",
                false
            ),
            "page:example.com:/catalog/a.html:site:site-a:store:store-en:variant:mobile:scheme:http"
        );
    }

    #[test]
    fn test_build_page_cache_key_scoped_separates_schemes() {
        let plain = build_page_cache_key_scoped("example.com", None, None, None, "/a.html", false);
        let tls = build_page_cache_key_scoped("example.com", None, None, None, "/a.html", true);

        assert_ne!(plain, tls);
        // Both stay under the prefix `purge_by_prefix` matches on, so a purge of
        // the page reaches the HTTP and HTTPS renderings alike.
        let prefix = build_page_cache_key("example.com", "/a.html");
        assert!(plain.starts_with(&prefix));
        assert!(tls.starts_with(&prefix));
    }

    #[test]
    fn test_normalize_vary_value_sorts_and_folds_case() {
        assert_eq!(normalize_vary_value("gzip, deflate"), "deflate,gzip");
        assert_eq!(normalize_vary_value(" DEFLATE ,gzip "), "deflate,gzip");
        assert_eq!(normalize_vary_value("gzip,,gzip"), "gzip");
        assert_eq!(normalize_vary_value(""), "");
    }

    #[test]
    fn test_normalize_vary_value_keeps_parameters() {
        // `gzip;q=0` means "do not send gzip"; it is a different variant from `gzip`.
        assert_ne!(
            normalize_vary_value("br, gzip;q=0"),
            normalize_vary_value("br, gzip")
        );
    }

    #[test]
    fn test_build_page_cache_key_with_vary_is_identity_when_unconfigured() {
        let scoped = build_page_cache_key_scoped("example.com", None, None, None, "/a.html", false);
        assert_eq!(build_page_cache_key_with_vary(scoped.clone(), &[]), scoped);
    }

    #[test]
    fn test_build_page_cache_key_with_vary_separates_values() {
        let scoped = build_page_cache_key_scoped("example.com", None, None, None, "/a.html", false);
        let gzip = build_page_cache_key_with_vary(
            scoped.clone(),
            &[("Accept-Encoding".to_string(), Some("gzip".to_string()))],
        );
        let br = build_page_cache_key_with_vary(
            scoped.clone(),
            &[("Accept-Encoding".to_string(), Some("br".to_string()))],
        );
        let absent = build_page_cache_key_with_vary(
            scoped.clone(),
            &[("Accept-Encoding".to_string(), None)],
        );
        let empty = build_page_cache_key_with_vary(
            scoped.clone(),
            &[("Accept-Encoding".to_string(), Some(String::new()))],
        );

        assert_ne!(gzip, br);
        assert_ne!(gzip, absent);
        assert_ne!(
            absent, empty,
            "absent and empty must stay distinct variants"
        );
        for key in [&gzip, &br, &absent, &empty] {
            assert!(
                key.starts_with(&format!("{}:", scoped)),
                "vary keys must extend the scoped key so prefix purge still matches: {}",
                key
            );
        }
    }

    /// The vary suffix is persisted in L2 and Redis keys, so it must not
    /// change between builds or toolchains.
    #[test]
    fn test_build_page_cache_key_with_vary_is_stable_across_builds() {
        assert_eq!(
            build_page_cache_key_with_vary(
                "page:example.com:/a.html".to_string(),
                &[("Accept-Encoding".to_string(), Some("gzip".to_string()))],
            ),
            // First 16 bytes of SHA-256("accept-encoding=gzip").
            "page:example.com:/a.html:vary:70e5a92db46cd35748cd502e3d00e05f"
        );
    }

    #[test]
    fn test_build_page_cache_key_with_vary_is_order_independent() {
        let scoped = build_page_cache_key_scoped("example.com", None, None, None, "/a.html", false);
        let one = build_page_cache_key_with_vary(
            scoped.clone(),
            &[
                (
                    "Accept-Encoding".to_string(),
                    Some("gzip, deflate".to_string()),
                ),
                ("Accept-Language".to_string(), Some("en".to_string())),
            ],
        );
        let two = build_page_cache_key_with_vary(
            scoped.clone(),
            &[
                ("accept-language".to_string(), Some("EN".to_string())),
                (
                    "accept-encoding".to_string(),
                    Some("deflate,gzip".to_string()),
                ),
            ],
        );
        assert_eq!(one, two);
    }

    #[test]
    fn test_redis_payload_roundtrip_with_compression() {
        let entry = CacheEntry::new(
            vec![b'x'; 4096],
            "text/html".to_string(),
            vec![("x-frame-options".to_string(), "SAMEORIGIN".to_string())],
            vec!["domain:example.test".to_string()],
            Duration::from_secs(300),
            Duration::from_secs(120),
            PageOrigin::starting_now().from_files(Path::new("/www/b"), vec!["/www/a".into()]),
        );

        let encoded = RedisCacheLayer::serialize_entry(&entry).unwrap();
        let decoded = RedisCacheLayer::deserialize_entry(&encoded).unwrap();

        assert_eq!(decoded.data, entry.data);
        assert_eq!(decoded.content_type, entry.content_type);
        assert_eq!(decoded.headers, entry.headers);
        assert_eq!(decoded.tags, entry.tags);
        assert_eq!(decoded.ttl, entry.ttl);
        assert_eq!(decoded.stale_after, entry.stale_after);
        assert_eq!(decoded.origin, entry.origin);
    }

    #[test]
    fn test_disk_files_of_other_releases_are_ignored() {
        let dir = tempdir().unwrap();
        let layer = DiskCacheLayer::new(dir.path()).unwrap();
        let entry = CacheEntry::new(
            b"page".to_vec(),
            "text/html".to_string(),
            vec![],
            vec![],
            Duration::from_secs(300),
            Duration::from_secs(300),
            PageOrigin::default(),
        );
        layer.set("page", &entry).unwrap();
        assert!(layer.get("page").is_some());

        let path = layer.key_path("page");
        let stored = fs::read(&path).unwrap();
        fs::write(&path, &stored[DISK_ENTRY_MAGIC.len()..]).unwrap();
        assert!(layer.get("page").is_none());

        // And replaced as soon as the page is stored again.
        layer.set("page", &entry).unwrap();
        assert!(layer.get("page").is_some());
    }

    #[tokio::test]
    async fn test_write_through_and_l1_hit() {
        let dir = tempdir().unwrap();
        let config = CacheConfig {
            disk_path: dir.path().to_string_lossy().to_string(),
            l1_enabled: true,
            l2_enabled: true,
            ..CacheConfig::default()
        };

        let cache = CacheManager::new(&config);

        cache
            .set(
                "page:example.com:/",
                b"payload".to_vec(),
                "text/html",
                vec![],
            )
            .await;

        let first = cache.get("page:example.com:/").await;
        let second = cache.get("page:example.com:/").await;

        assert_eq!(first, Some(b"payload".to_vec()));
        assert_eq!(second, Some(b"payload".to_vec()));

        let stats = cache.stats();
        assert!(stats["l1"]["hits"].as_u64().unwrap_or(0) >= 2);
        assert!(stats["l2"]["writes"].as_u64().unwrap_or(0) >= 1);
    }

    #[tokio::test]
    async fn test_l2_fallback_promotes_to_l1() {
        let dir = tempdir().unwrap();
        let config = CacheConfig {
            disk_path: dir.path().to_string_lossy().to_string(),
            l1_enabled: true,
            l2_enabled: true,
            ..CacheConfig::default()
        };

        let writer = CacheManager::new(&config);
        writer
            .set(
                "page:example.com:/l2",
                b"disk".to_vec(),
                "text/html",
                vec![],
            )
            .await;

        let reader = CacheManager::new(&config);
        let first = reader.get("page:example.com:/l2").await;
        let second = reader.get("page:example.com:/l2").await;

        assert_eq!(first, Some(b"disk".to_vec()));
        assert_eq!(second, Some(b"disk".to_vec()));

        let stats = reader.stats();
        assert!(stats["l2"]["hits"].as_u64().unwrap_or(0) >= 1);
        assert!(stats["l1"]["hits"].as_u64().unwrap_or(0) >= 1);
    }

    #[tokio::test]
    async fn test_headers_survive_both_cache_layers() {
        let dir = tempdir().unwrap();
        let config = CacheConfig {
            disk_path: dir.path().to_string_lossy().to_string(),
            l1_enabled: true,
            l2_enabled: true,
            ..CacheConfig::default()
        };

        let headers = vec![
            ("x-frame-options".to_string(), "SAMEORIGIN".to_string()),
            ("cache-control".to_string(), "max-age=600".to_string()),
        ];

        let writer = CacheManager::new(&config);
        writer
            .set_with_ttl(
                "page:example.com:/headers",
                b"body".to_vec(),
                "text/html",
                headers.clone(),
                vec![],
                Duration::from_secs(300),
                PageOrigin::default(),
            )
            .await;

        // L1, from the same process that wrote it.
        let l1 = writer
            .get_with_metadata("page:example.com:/headers")
            .await
            .expect("l1 hit");
        assert_eq!(l1.headers, headers);
        assert_eq!(l1.content_type, "text/html");

        // L2, through a postcard round-trip on disk.
        let reader = CacheManager::new(&config);
        let l2 = reader
            .get_with_metadata("page:example.com:/headers")
            .await
            .expect("l2 hit");
        assert_eq!(l2.headers, headers);
        assert_eq!(l2.data, b"body".to_vec());
    }

    #[tokio::test]
    async fn test_stale_entry_is_not_served() {
        let dir = tempdir().unwrap();
        let config = CacheConfig {
            disk_path: dir.path().to_string_lossy().to_string(),
            l1_enabled: true,
            l2_enabled: true,
            ..CacheConfig::default()
        };

        let cache = CacheManager::new(&config);
        cache
            .set_with_lifetime(
                "page:example.com:/stale",
                b"stale".to_vec(),
                "text/html",
                vec![],
                vec![],
                CacheLifetime::new(Duration::from_secs(10), Duration::from_secs(1)),
                PageOrigin::default(),
            )
            .await;

        tokio::time::sleep(Duration::from_secs(2)).await;

        let stale = cache.get("page:example.com:/stale").await;
        assert!(stale.is_none());

        let stats = cache.stats();
        assert!(
            stats["l1"]["stale"].as_u64().unwrap_or(0) >= 1
                || stats["l2"]["stale"].as_u64().unwrap_or(0) >= 1
        );
    }

    #[tokio::test]
    async fn test_layer_toggles() {
        let dir = tempdir().unwrap();
        let l1_only = CacheConfig {
            disk_path: dir.path().to_string_lossy().to_string(),
            l1_enabled: true,
            l2_enabled: false,
            ..CacheConfig::default()
        };

        let cache = CacheManager::new(&l1_only);
        cache
            .set("page:example.com:/l1", b"l1".to_vec(), "text/html", vec![])
            .await;
        assert_eq!(
            cache.get("page:example.com:/l1").await,
            Some(b"l1".to_vec())
        );

        let l2_only = CacheConfig {
            disk_path: dir.path().to_string_lossy().to_string(),
            l1_enabled: false,
            l2_enabled: true,
            ..CacheConfig::default()
        };

        let cache = CacheManager::new(&l2_only);
        cache
            .set(
                "page:example.com:/l2-only",
                b"l2".to_vec(),
                "text/html",
                vec![],
            )
            .await;
        assert_eq!(
            cache.get("page:example.com:/l2-only").await,
            Some(b"l2".to_vec())
        );
    }

    #[tokio::test]
    async fn test_remove_invalidates_l1_and_l2() {
        let dir = tempdir().unwrap();
        let config = CacheConfig {
            disk_path: dir.path().to_string_lossy().to_string(),
            l1_enabled: true,
            l2_enabled: true,
            ..CacheConfig::default()
        };

        let cache = CacheManager::new(&config);
        cache
            .set(
                "page:example.com:/remove",
                b"gone".to_vec(),
                "text/html",
                vec![],
            )
            .await;
        assert_eq!(
            cache.get("page:example.com:/remove").await,
            Some(b"gone".to_vec())
        );

        cache.remove("page:example.com:/remove").await;
        assert!(cache.get("page:example.com:/remove").await.is_none());

        // New manager verifies L2 state on disk was also invalidated.
        let fresh_cache = CacheManager::new(&config);
        assert!(fresh_cache.get("page:example.com:/remove").await.is_none());
    }

    #[tokio::test]
    async fn test_purge_by_tag_evicts_only_matching_entries() {
        let dir = tempdir().unwrap();
        let config = CacheConfig {
            disk_path: dir.path().to_string_lossy().to_string(),
            l1_enabled: true,
            l2_enabled: true,
            ..CacheConfig::default()
        };

        let cache = CacheManager::new(&config);
        cache
            .set(
                "page:example.com:/products/1",
                b"p1".to_vec(),
                "text/html",
                vec![
                    "domain:example.com".to_string(),
                    "category:shoes".to_string(),
                ],
            )
            .await;
        cache
            .set(
                "page:example.com:/products/2",
                b"p2".to_vec(),
                "text/html",
                vec!["domain:example.com".to_string()],
            )
            .await;
        cache
            .set(
                "page:other.com:/",
                b"other".to_vec(),
                "text/html",
                vec!["domain:other.com".to_string()],
            )
            .await;

        cache.purge_by_tag("category:shoes").await;

        assert!(cache.get("page:example.com:/products/1").await.is_none());
        assert_eq!(
            cache.get("page:example.com:/products/2").await,
            Some(b"p2".to_vec())
        );
        assert_eq!(cache.get("page:other.com:/").await, Some(b"other".to_vec()));
    }

    #[tokio::test]
    async fn test_purge_by_prefix_evicts_matching_keys() {
        let dir = tempdir().unwrap();
        let config = CacheConfig {
            disk_path: dir.path().to_string_lossy().to_string(),
            l1_enabled: true,
            l2_enabled: true,
            ..CacheConfig::default()
        };

        let cache = CacheManager::new(&config);
        cache
            .set("page:example.com:/", b"home".to_vec(), "text/html", vec![])
            .await;
        cache
            .set(
                "page:example.com:/shop",
                b"shop".to_vec(),
                "text/html",
                vec![],
            )
            .await;
        cache
            .set("page:other.com:/", b"other".to_vec(), "text/html", vec![])
            .await;

        cache.purge_by_prefix("page:example.com:").await;

        assert!(cache.get("page:example.com:/").await.is_none());
        assert!(cache.get("page:example.com:/shop").await.is_none());
        assert_eq!(cache.get("page:other.com:/").await, Some(b"other".to_vec()));
    }

    /// L2 layer that records which thread each operation ran on.
    #[derive(Default)]
    struct ThreadRecordingLayer {
        threads: Mutex<Vec<std::thread::ThreadId>>,
    }

    impl ThreadRecordingLayer {
        fn record(&self) {
            self.threads.lock().push(std::thread::current().id());
        }

        fn recorded(&self) -> Vec<std::thread::ThreadId> {
            self.threads.lock().clone()
        }
    }

    impl PersistentCacheLayer for ThreadRecordingLayer {
        fn get(&self, _key: &str) -> Option<CacheEntry> {
            self.record();
            None
        }

        fn set(&self, _key: &str, _entry: &CacheEntry) -> std::io::Result<()> {
            self.record();
            Ok(())
        }

        fn remove(&self, _key: &str) -> std::io::Result<()> {
            self.record();
            Ok(())
        }

        fn purge_by_tag(&self, _tag: &str) -> std::io::Result<usize> {
            self.record();
            Ok(0)
        }

        fn purge_by_prefix(&self, _prefix: &str) -> std::io::Result<usize> {
            self.record();
            Ok(0)
        }

        fn purge_all(&self) -> std::io::Result<usize> {
            self.record();
            Ok(0)
        }
    }

    /// The L2 layers are synchronous, so they must never execute on the thread
    /// driving the async runtime. A `current_thread` runtime makes that precise:
    /// there is exactly one runtime thread to compare against.
    #[tokio::test(flavor = "current_thread")]
    async fn test_l2_operations_never_run_on_the_runtime_thread() {
        let layer = Arc::new(ThreadRecordingLayer::default());
        let config = CacheConfig {
            l1_enabled: false,
            l2_enabled: true,
            ..CacheConfig::default()
        };

        let cache = CacheManager::with_l2_layer(
            &config,
            Some(Arc::clone(&layer) as Arc<dyn PersistentCacheLayer>),
        );

        cache
            .set(
                "page:example.com:/off-thread",
                b"body".to_vec(),
                "text/html",
                vec![],
            )
            .await;
        cache.get("page:example.com:/off-thread").await;
        cache.remove("page:example.com:/off-thread").await;
        cache.purge_by_tag("domain:example.com").await;
        cache.purge_by_prefix("page:example.com:").await;
        cache.purge_all().await;

        let runtime_thread = std::thread::current().id();
        let recorded = layer.recorded();

        assert!(
            recorded.len() >= 6,
            "expected every L2 operation to reach the layer, saw {}",
            recorded.len()
        );
        assert!(
            recorded.iter().all(|thread| *thread != runtime_thread),
            "an L2 operation ran on the runtime thread"
        );
    }

    #[test]
    fn test_disk_cache_locks_are_sharded_by_key() {
        let dir = tempdir().unwrap();
        let layer = DiskCacheLayer::new(dir.path()).unwrap();

        assert_eq!(layer.io_locks.len(), DISK_CACHE_LOCK_SHARDS);

        let shards: std::collections::HashSet<usize> = (0..256)
            .map(|i| layer.shard_index(&format!("page:example.com:/{}", i)))
            .collect();

        assert!(
            shards.len() > 1,
            "all keys landed on one shard, which serializes L2 the way a single lock did"
        );

        // Same key must always take the same lock, or same-key reads and writes
        // stop being mutually exclusive.
        assert_eq!(
            layer.shard_index("page:example.com:/stable"),
            layer.shard_index("page:example.com:/stable")
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_concurrent_l2_writes_and_reads_stay_correct() {
        let dir = tempdir().unwrap();
        let config = CacheConfig {
            disk_path: dir.path().to_string_lossy().to_string(),
            l1_enabled: false,
            l2_enabled: true,
            ..CacheConfig::default()
        };

        let cache = Arc::new(CacheManager::new(&config));
        let mut handles = Vec::new();

        for i in 0..32 {
            let cache = Arc::clone(&cache);
            handles.push(tokio::spawn(async move {
                let key = format!("page:example.com:/concurrent/{}", i);
                let body = format!("body-{}", i).into_bytes();
                cache.set(&key, body.clone(), "text/html", vec![]).await;
                (key, body)
            }));
        }

        for handle in handles {
            let (key, body) = handle.await.unwrap();
            assert_eq!(cache.get(&key).await, Some(body));
        }
    }

    /// Storing, replacing and purging one page at the same time must leave the
    /// size counter equal to what is stored. It once went below zero, which
    /// made the cache look full forever.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_concurrent_writes_and_purges_keep_the_size_exact() {
        let config = CacheConfig {
            l2_enabled: false,
            ..CacheConfig::default()
        };
        let cache = Arc::new(CacheManager::new(&config));

        let tasks: Vec<_> = (0..8)
            .map(|task| {
                let cache = cache.clone();
                tokio::spawn(async move {
                    for round in 0..2_000 {
                        match (task + round) % 8 {
                            0 => cache.remove("page").await,
                            1 => cache.purge_all().await,
                            size => {
                                let tags = vec![format!("tag:{size}")];
                                cache.set("page", vec![0; size * 100], "", tags).await
                            }
                        }
                        tokio::task::yield_now().await;
                    }
                })
            })
            .collect();
        for task in tasks {
            task.await.expect("cache operation panicked");
        }

        assert_l1_is_consistent(&cache);
    }

    fn memory_only(memory_limit: &str) -> CacheManager {
        CacheManager::new(&CacheConfig {
            l2_enabled: false,
            memory_limit: memory_limit.to_string(),
            ..CacheConfig::default()
        })
    }

    /// Check what the comment on `CacheManager` promises.
    fn assert_l1_is_consistent(cache: &CacheManager) {
        let stored: u64 = cache
            .l1_cache
            .iter()
            .map(|entry| entry.memory_size(entry.key()))
            .sum();
        assert_eq!(cache.stats.size_bytes.load(Ordering::Relaxed), stored);

        let lru = cache.l1_lru.lock();
        assert_eq!(lru.len(), cache.l1_cache.len());
        let mut tagged = 0;
        for entry in cache.l1_cache.iter() {
            assert!(lru.contains(entry.key()));
            for tag in &entry.tags {
                assert!(cache.tag_index.get(tag).unwrap().contains(entry.key()));
                tagged += 1;
            }
        }
        let indexed: usize = cache.tag_index.iter().map(|keys| keys.len()).sum();
        assert_eq!(indexed, tagged);
        assert!(cache.tag_index.iter().all(|keys| !keys.is_empty()));
    }

    /// The LRU list held 10,000 keys, and forgot older ones without removing
    /// their pages. Those could then never be evicted.
    #[tokio::test]
    async fn test_memory_limit_holds_past_ten_thousand_entries() {
        let cache = memory_only("16M");
        for page in 0..30_000 {
            let tags = vec!["domain:a.test".to_string(), format!("path:{page}")];
            cache
                .set(&format!("page:{page}"), vec![0; 100], "text/html", tags)
                .await;
        }

        assert!(cache.stats.size_bytes.load(Ordering::Relaxed) <= cache.max_memory);
        assert!(
            cache.l1_cache.len() > 10_000,
            "the limit is bytes, not keys"
        );
        assert!(cache.get("page:0").await.is_none());
        assert!(cache.get("page:29999").await.is_some());
        assert_l1_is_consistent(&cache);

        cache.purge_by_tag("domain:a.test").await;
        assert!(cache.l1_cache.is_empty() && cache.tag_index.is_empty());
        assert_l1_is_consistent(&cache);
    }

    #[tokio::test]
    async fn test_recently_read_entries_survive_eviction() {
        let cache = memory_only("1M");
        cache.set("popular", vec![0; 1000], "", vec![]).await;
        for page in 0..2_000 {
            cache
                .set(&page.to_string(), vec![0; 1000], "", vec![])
                .await;
            assert!(cache.get("popular").await.is_some(), "page {page}");
        }
        assert!(cache.get("0").await.is_none());
    }

    #[tokio::test]
    async fn test_an_entry_over_the_limit_is_not_kept_in_memory() {
        let cache = memory_only("100K");
        cache.set("small", vec![0; 10], "", vec![]).await;
        cache.set("big", vec![0; 10], "", vec![]).await;
        cache.set("big", vec![0; 200 * 1024], "", vec![]).await;

        // Not the previous version either.
        assert!(cache.get("big").await.is_none());
        assert!(cache.get("small").await.is_some());
        assert_l1_is_consistent(&cache);
    }

    /// Pages that came back from disk were not indexed, so a purge left them in
    /// memory and visitors kept getting the old page.
    #[tokio::test]
    async fn test_purge_by_tag_reaches_pages_loaded_from_disk() {
        let dir = tempdir().unwrap();
        let config = CacheConfig {
            l2_enabled: true,
            disk_path: dir.path().to_string_lossy().to_string(),
            ..CacheConfig::default()
        };
        CacheManager::new(&config)
            .set("page", b"old".to_vec(), "", vec!["shop".to_string()])
            .await;

        let restarted = CacheManager::new(&config);
        assert!(restarted.get("page").await.is_some());
        restarted.purge_by_tag("shop").await;

        assert!(restarted.get("page").await.is_none());
    }
}
