//! Decides when file contents are downloaded, and makes sure each one is
//! downloaded at most once however many programs ask for it at the same time.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use tokio::sync::watch;

use crate::gitstore::{BlobReader, GitStore};

type Outcome = Option<Result<(), String>>;

enum BlobState {
    /// In the store.
    Present,
    /// Part of a download that is under way; the channel yields its result.
    InFlight(watch::Receiver<Outcome>),
}

/// How much file content is kept in memory for repeat reads.
const MEMORY_CACHE_BYTES: usize = 256 * 1024 * 1024;

#[derive(Default)]
struct ContentCache {
    entries: HashMap<String, Arc<Vec<u8>>>,
    order: VecDeque<String>,
    bytes: usize,
}

impl ContentCache {
    fn insert(&mut self, sha: &str, content: Arc<Vec<u8>>) {
        if content.len() > MEMORY_CACHE_BYTES / 4 || self.entries.contains_key(sha) {
            return;
        }
        self.bytes += content.len();
        self.entries.insert(sha.to_string(), content);
        self.order.push_back(sha.to_string());
        while self.bytes > MEMORY_CACHE_BYTES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(dropped) = self.entries.remove(&oldest) {
                self.bytes -= dropped.len();
            }
        }
    }
}

#[derive(Default)]
pub struct Stats {
    /// Requests made to GitHub for file contents.
    pub requests: AtomicU64,
    /// File contents downloaded.
    pub blobs: AtomicU64,
    /// Total time spent waiting on GitHub, in milliseconds.
    pub fetch_ms: AtomicU64,
    /// First opens answered from what was already downloaded.
    pub hits: AtomicU64,
    /// First opens that had to wait for a download.
    pub misses: AtomicU64,
}

pub struct Fetcher {
    store: Arc<GitStore>,
    reader: BlobReader,
    state: Mutex<HashMap<String, BlobState>>,
    cache: Mutex<ContentCache>,
    pub stats: Stats,
}

impl Fetcher {
    pub fn new(store: Arc<GitStore>, already_downloaded: HashSet<String>) -> Arc<Self> {
        Arc::new(Fetcher {
            reader: store.reader(),
            store,
            state: Mutex::new(
                already_downloaded
                    .into_iter()
                    .map(|sha| (sha, BlobState::Present))
                    .collect(),
            ),
            cache: Mutex::new(ContentCache::default()),
            stats: Stats::default(),
        })
    }

    /// Records contents that reached the store some other way (git in the
    /// folder created or fetched them).
    pub fn mark_present(&self, shas: impl IntoIterator<Item = String>) {
        let mut state = self.state.lock().unwrap();
        for sha in shas {
            state.entry(sha).or_insert(BlobState::Present);
        }
    }

    /// Puts contents that exist on this device into the store, so they can
    /// be read back later without a download. Blocks briefly.
    pub fn keep(&self, sha: &str, bytes: &[u8]) -> Result<(), String> {
        if self.is_present(sha) {
            return Ok(());
        }
        let written = self.store.write_blob_blocking(bytes)?;
        if written != sha {
            return Err(format!(
                "the store filed the contents as {written}, not {sha}"
            ));
        }
        self.mark_present([written]);
        Ok(())
    }

    pub fn is_present(&self, sha: &str) -> bool {
        matches!(
            self.state.lock().unwrap().get(sha),
            Some(BlobState::Present)
        )
    }

    /// Starts one download for every id in `shas` that is neither in the
    /// store nor already being downloaded. Returns how many that was.
    pub fn start_batch(self: &Arc<Self>, shas: Vec<String>, reason: String) -> usize {
        let mut state = self.state.lock().unwrap();
        self.start_batch_locked(&mut state, shas, reason)
            .map_or(0, |(count, _)| count)
    }

    fn start_batch_locked(
        self: &Arc<Self>,
        state: &mut HashMap<String, BlobState>,
        shas: Vec<String>,
        reason: String,
    ) -> Option<(usize, watch::Receiver<Outcome>)> {
        let mut seen = HashSet::new();
        let batch: Vec<String> = shas
            .into_iter()
            .filter(|sha| !state.contains_key(sha) && seen.insert(sha.clone()))
            .collect();
        if batch.is_empty() {
            return None;
        }
        let (tx, rx) = watch::channel(None);
        for sha in &batch {
            state.insert(sha.clone(), BlobState::InFlight(rx.clone()));
        }
        let count = batch.len();
        let this = Arc::clone(self);
        // A task of its own, so the download completes even if the program
        // that triggered it gives up waiting.
        tokio::spawn(async move {
            let started = Instant::now();
            let result = this.store.fetch_blobs(&batch).await;
            let ms = started.elapsed().as_millis() as u64;
            this.stats.requests.fetch_add(1, Ordering::Relaxed);
            this.stats.fetch_ms.fetch_add(ms, Ordering::Relaxed);
            {
                let mut state = this.state.lock().unwrap();
                match &result {
                    Ok(()) => {
                        this.stats.blobs.fetch_add(count as u64, Ordering::Relaxed);
                        for sha in &batch {
                            state.insert(sha.clone(), BlobState::Present);
                        }
                    }
                    // Forget the attempt so the next open tries again.
                    Err(_) => {
                        for sha in &batch {
                            state.remove(sha);
                        }
                    }
                }
            }
            match &result {
                Ok(()) => log::info!("downloaded {count} file(s) in {ms}ms ({reason})"),
                Err(error) => log::error!(
                    "download of {count} file(s) failed after {ms}ms ({reason}): {error}"
                ),
            }
            let _ = tx.send(Some(result));
        });
        Some((count, rx))
    }

    /// Returns once `sha` is in the store. If it is not there and nobody is
    /// downloading it, one download is started for it together with whatever
    /// `read_ahead` proposes.
    ///
    /// The returned flag is true when the caller had to wait.
    pub async fn ensure(
        self: &Arc<Self>,
        sha: &str,
        path: &str,
        read_ahead: impl FnOnce() -> Vec<String>,
    ) -> Result<bool, String> {
        let under_way = match self.state.lock().unwrap().get(sha) {
            Some(BlobState::Present) => return Ok(false),
            Some(BlobState::InFlight(rx)) => Some(rx.clone()),
            None => None,
        };
        let mut rx = match under_way {
            Some(rx) => rx,
            None => {
                // Worked out with the lock released: `read_ahead` asks this
                // fetcher which files are present, which takes the lock.
                let mut wanted = vec![sha.to_string()];
                wanted.extend(read_ahead());
                let mut state = self.state.lock().unwrap();
                // Someone else may have got here in the meantime.
                match state.get(sha) {
                    Some(BlobState::Present) => return Ok(false),
                    Some(BlobState::InFlight(rx)) => rx.clone(),
                    None => {
                        self.start_batch_locked(&mut state, wanted, format!("needed for {path}"))
                            .expect("the batch contains at least the requested file")
                            .1
                    }
                }
            }
        };
        let outcome = rx
            .wait_for(Option::is_some)
            .await
            .map_err(|_| "the download was abandoned".to_string())?
            .clone();
        outcome.expect("checked by wait_for").map(|()| true)
    }

    /// The contents of a file that `ensure` has already returned for.
    pub async fn content(&self, sha: &str) -> Result<Arc<Vec<u8>>, String> {
        if let Some(found) = self.cache.lock().unwrap().entries.get(sha) {
            return Ok(Arc::clone(found));
        }
        let content = Arc::new(self.reader.read(sha).await?);
        self.cache.lock().unwrap().insert(sha, Arc::clone(&content));
        Ok(content)
    }
}
