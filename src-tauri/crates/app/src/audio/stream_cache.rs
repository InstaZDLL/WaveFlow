//! On-disk cache for remote audio streams (lot 3 of the unified library).
//!
//! Until now a remote track was re-downloaded in full on every play: the
//! projection caches metadata, and [`artwork`](super::artwork) caches covers,
//! but the audio itself was fetched from the server each time. On a laptop
//! that plays the same album twice in an evening that is the whole album,
//! twice.
//!
//! ## Filled from what playback already reads
//!
//! The cache is not a downloader. Playback proceeds from the network exactly
//! as before, and every block the decoder reads is written **at its absolute
//! offset** into a sparse working file. Nothing is fetched that would not have
//! been fetched anyway, and nothing is delayed: the first play sounds
//! identical, the second reads from disk.
//!
//! Writing by offset rather than by append is what makes this survive
//! symphonia, which seeks while probing and again on a scrub. An append-only
//! tee would have to give up at the first seek — which, for most formats,
//! arrives within the first few kilobytes and would mean caching almost
//! nothing.
//!
//! ## An entry counts as complete only when every byte is covered
//!
//! Partial files are worse than absent ones: a truncated audio file decodes
//! for a while and then stops, which reads as a broken track rather than a
//! cold cache. So the writer tracks the byte ranges it has covered, merges
//! them, and only publishes the entry — one atomic rename out of its working
//! name —
//! when a single range spans the whole body. Anything else is discarded on
//! drop. A body of unknown length is never cached at all, since completeness
//! could not be decided.
//!
//! ## Keyed by what was asked for, not by the URL
//!
//! The stream URL carries a single-use, time-limited ticket, so it is
//! different on every play of the same track. The key is
//! `(track id, format, bitrate)` — exactly the triple that determines the
//! bytes, and the same one the server keys its own transcode cache by.
//!
//! ## Why it lives under `audio` and not under `remote`
//!
//! The whole `remote` module is gated on the `sync_v2` feature, and the audio
//! layer is compiled unconditionally — so a cache target named inside
//! `AudioCmd` cannot come from there. The split is the right one anyway: this
//! module owns the mechanics of a file on disk, and `remote` owns what the key
//! means, which is why the format arrives here as a plain string rather than
//! as a remote enum.

use std::{
    collections::HashMap,
    fs,
    io::{Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock, PoisonError},
};

/// How much disk the cache may hold before the least-recently-used entries
/// are evicted. Audio files are two orders of magnitude larger than covers,
/// so this is a real budget rather than the incidental one the cover cache
/// gets away with.
pub(crate) const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Where a stream should be cached, named before the response is opened.
///
/// The writer itself cannot be built until `Content-Length` arrives, and that
/// happens inside the HTTP source on the decoder thread — so the caller names
/// the destination and the source decides whether it can be honoured.
#[derive(Debug, Clone)]
pub struct CacheTarget {
    /// The profile's stream-cache directory, from
    /// [`Paths::profile_remote_stream_dir`](crate::paths::Paths::profile_remote_stream_dir).
    pub dir: PathBuf,
    pub name: String,
    /// How many times `dir` had been cleared when the target was named
    /// ([`clear`]): its writer publishes nothing once the directory has been
    /// cleared since.
    cleared: u64,
}

impl CacheTarget {
    /// The destination `name` in `dir`, named now: a clear of `dir` from here
    /// on is one its bytes come from before.
    pub fn new(dir: PathBuf, name: String) -> Self {
        let cleared = clears_of(&dir);
        Self { dir, name, cleared }
    }

    /// The same destination, as named when `seen` was read: for a target
    /// whose name is only known once its ticket is back, and whose bytes
    /// were asked for before (a clear of the directory while the ticket was
    /// on its way, an account that left, is then one its writer publishes
    /// nothing after).
    pub fn asked_at(mut self, seen: ClearsSeen) -> Self {
        self.cleared = seen.0;
        self
    }

    /// The same destination, named now: for a target kept to be written
    /// again later (a server track's route, reused for half an hour), which a
    /// clear of its directory since must not leave unable to publish ever
    /// after. A writer made from the old one still publishes nothing.
    pub fn renewed(&self) -> Self {
        Self::new(self.dir.clone(), self.name.clone())
    }
}

/// How many times a directory had been cleared when this was read: see
/// [`CacheTarget::asked_at`].
#[derive(Debug, Clone, Copy)]
pub struct ClearsSeen(u64);

impl ClearsSeen {
    pub fn of(dir: &Path) -> Self {
        Self(clears_of(dir))
    }
}

/// How many times each directory was cleared ([`clear`]), held while a
/// writer compares and publishes: a stream named before a clear, still on its
/// way when the cache was emptied (an account that left, the user's own
/// clear), does not put back what the clear removed, whenever its last byte
/// comes.
fn clears() -> std::sync::MutexGuard<'static, HashMap<PathBuf, u64>> {
    static CLEARS: OnceLock<Mutex<HashMap<PathBuf, u64>>> = OnceLock::new();
    CLEARS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn clears_of(dir: &Path) -> u64 {
    clears().get(dir).copied().unwrap_or(0)
}

/// The name a given request's bytes are stored under.
///
/// Hashed rather than composed from the parts: a server track id is opaque
/// and may contain anything, including a path separator. The extension is
/// kept legible so the decoder can hint the probe from it, exactly as it does
/// for a library file.
///
/// The `2:` marks the names the key of the bytes actually asked for fills
/// (`remote::playback::stream_cache_target`). Before it, the remote queue
/// filed an original the server streamed for want of room to transcode under
/// the transcode's key; those names are no longer looked up, and the budget
/// evicts them.
pub fn file_name(track_id: &str, format: &str, bitrate: u32, ext: &str) -> String {
    let key = blake3::hash(format!("2:{track_id}:{format}:{bitrate}").as_bytes())
        .to_hex()
        .to_string();
    format!("{key}.{}", sanitize_ext(ext))
}

/// Keep the extension to a short alphanumeric run. It comes from the server's
/// `suffix` column, which is metadata read out of a file — not something to
/// paste into a path unchecked.
pub(crate) fn sanitize_ext(ext: &str) -> String {
    let cleaned: String = ext
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect::<String>()
        .to_ascii_lowercase();
    if cleaned.is_empty() {
        "bin".to_string()
    } else {
        cleaned
    }
}

/// The cached file for a request, if a complete one exists.
///
/// Touches the entry's mtime on a hit so eviction can order by real use
/// rather than by when the bytes were first written — an album played every
/// week should outlive one played once.
pub fn lookup(dir: &Path, name: &str) -> Option<PathBuf> {
    let path = dir.join(name);
    let meta = fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let _ = fs::File::open(&path).and_then(|file| {
        file.set_times(fs::FileTimes::new().set_accessed(std::time::SystemTime::now()))
    });
    Some(path)
}

/// Suffix of a working file.
///
/// The hyphen is the point. A published entry ends in whatever
/// [`sanitize_ext`] produced, and that function emits ASCII alphanumerics
/// only — so no extension the server can hand us, however hostile, can ever
/// end a published name with this. A plain `.part` could: a track whose
/// `suffix` column read `part` would publish as `<key>.part` and then be
/// mistaken for a file still being written, excluded from the reported size
/// and never evicted.
const WORKING_SUFFIX: &str = ".in-flight";

/// Whether a directory entry is a working file rather than a published one.
///
/// Judged on the **file name alone**. Testing the whole path made the answer
/// depend on the parent directories, which are the user's home and profile
/// path and need not be valid UTF-8 on Unix — a single stray byte anywhere
/// above the cache would have made every working file read as a published
/// one, counted in the reported size and evictable out from under its writer.
/// The names this module generates are ASCII by construction, so a file name
/// that will not convert is one we did not write, and treating that as a
/// published entry is the right default: it gets counted and can be swept.
fn is_working_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.ends_with(WORKING_SUFFIX))
        .unwrap_or(false)
}

/// Total bytes held, and how many entries. For the settings card.
///
/// Working files are excluded: they are not entries anyone can play, and
/// counting them would report disk that is about to disappear on its own.
pub fn info(dir: &Path) -> (u64, usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return (0, 0);
    };
    let mut bytes = 0;
    let mut count = 0;
    for entry in entries.flatten() {
        if is_working_file(&entry.path()) {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            if meta.is_file() {
                bytes += meta.len();
                count += 1;
            }
        }
    }
    (bytes, count)
}

/// Drop every cached stream. Errors are reported rather than swallowed: a
/// "clear" that silently left files behind would be a lie told to someone
/// trying to reclaim disk.
pub fn clear(dir: &Path) -> std::io::Result<usize> {
    // Counted before the sweep: a writer that published before it is swept
    // with the rest, one that comes after publishes nothing.
    *clears().entry(dir.to_path_buf()).or_insert(0) += 1;
    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(0);
    };
    let mut removed = 0;
    let mut last_error = None;
    for entry in entries.flatten() {
        if entry.metadata().map(|m| m.is_file()).unwrap_or(false) {
            match fs::remove_file(entry.path()) {
                Ok(()) => removed += 1,
                Err(err) => last_error = Some(err),
            }
        }
    }
    match last_error {
        Some(err) => Err(err),
        None => Ok(removed),
    }
}

/// Evict least-recently-used entries until the directory fits the budget.
///
/// Runs after a successful publish, which is the only moment the total can
/// grow. Best-effort throughout: failing to evict is not a reason to fail the
/// entry that was just cached.
fn evict(dir: &Path, max_bytes: u64) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            // Never evict a working file: a writer is holding it open right
            // now, and deleting it under that writer would spend a download
            // to free bytes that were about to be freed anyway.
            if is_working_file(&path) {
                return None;
            }
            let meta = entry.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            // Accessed time when the platform keeps one, created/modified as
            // the fallback — any monotone-ish ordering beats deleting at
            // random.
            let stamp = meta
                .accessed()
                .or_else(|_| meta.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            Some((stamp, meta.len(), path))
        })
        .collect();

    let mut total: u64 = files.iter().map(|(_, len, _)| *len).sum();
    if total <= max_bytes {
        return;
    }
    files.sort_by_key(|(stamp, _, _)| *stamp);
    for (_, len, path) in files {
        if total <= max_bytes {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

/// Writes a stream to disk as playback reads it.
///
/// Every method is infallible from the caller's point of view: a cache that
/// cannot be written is a missing optimisation, never a failed playback. The
/// first I/O error poisons the writer, which then does nothing and cleans up
/// after itself.
pub struct CacheWriter {
    file: Option<fs::File>,
    part: PathBuf,
    final_path: PathBuf,
    dir: PathBuf,
    /// Total body length, from `Content-Length`. Completeness is decided
    /// against it, so a writer is never built without one.
    len: u64,
    /// Byte ranges written so far, sorted and merged.
    covered: Vec<(u64, u64)>,
    published: bool,
    /// The budget the directory is evicted down to after a publish.
    max_bytes: u64,
    /// Stamped on the file before it is published: what a share's copy is
    /// later compared against, to tell whether the file there changed.
    modified: Option<std::time::SystemTime>,
    /// The directory's clears when its destination was named
    /// ([`CacheTarget`]): a clear since and nothing is published.
    cleared: u64,
}

impl CacheWriter {
    /// Open a working file for a request whose length the server declared.
    ///
    /// `None` when the cache is unusable — no length, no writable directory —
    /// which the caller treats as "stream without caching".
    pub fn create(dir: &Path, name: &str, len: u64) -> Option<Self> {
        Self::create_limited(dir, name, len, MAX_BYTES, None)
    }

    /// [`Self::create`] for `target`, which publishes nothing once its
    /// directory has been cleared since the target was named.
    pub fn for_target(target: &CacheTarget, len: u64) -> Option<Self> {
        let mut writer = Self::create(&target.dir, &target.name, len)?;
        writer.cleared = target.cleared;
        Some(writer)
    }

    /// [`Self::create`] with a budget of its own, and the modification time
    /// the published file should carry.
    ///
    /// `None` for a body longer than the budget: the eviction that follows
    /// its publish would remove it at once, the bytes written for nothing.
    /// The stream plays all the same, uncached.
    pub fn create_limited(
        dir: &Path,
        name: &str,
        len: u64,
        max_bytes: u64,
        modified: Option<std::time::SystemTime>,
    ) -> Option<Self> {
        if len == 0 || len > max_bytes {
            return None;
        }
        fs::create_dir_all(dir).ok()?;
        let final_path = dir.join(name);
        if final_path.exists() {
            // Already cached by an earlier play; nothing to write.
            return None;
        }
        // A per-writer suffix, not just the pid: two windows of the same
        // process can play the same track at once, and they would otherwise
        // share one working file and corrupt each other's bytes.
        let part = dir.join(format!(
            "{name}.{}{WORKING_SUFFIX}",
            blake3::hash(
                format!(
                    "{:?}:{:?}",
                    std::time::SystemTime::now(),
                    std::thread::current().id()
                )
                .as_bytes()
            )
            .to_hex()
            .to_string()
            .split_at(16)
            .0
        ));
        let file = fs::File::create(&part).ok()?;
        let cleared = clears_of(dir);
        Some(Self {
            file: Some(file),
            part,
            final_path,
            dir: dir.to_path_buf(),
            len,
            covered: Vec::new(),
            published: false,
            max_bytes,
            modified,
            cleared,
        })
    }

    /// Record `bytes` as living at `offset` in the stream.
    pub fn write_at(&mut self, offset: u64, bytes: &[u8]) {
        if bytes.is_empty() || self.published {
            return;
        }
        let Some(file) = self.file.as_mut() else {
            return;
        };
        let end = offset.saturating_add(bytes.len() as u64);
        if end > self.len {
            // The body is longer than it declared: the length we would decide
            // completeness against is wrong, so nothing here can be trusted.
            self.poison();
            return;
        }
        if file
            .seek(SeekFrom::Start(offset))
            .and_then(|_| file.write_all(bytes))
            .is_err()
        {
            self.poison();
            return;
        }
        self.cover(offset, end);
        if self.is_complete() {
            self.publish();
        }
    }

    fn cover(&mut self, start: u64, end: u64) {
        self.covered.push((start, end));
        self.covered.sort_unstable();
        let mut merged: Vec<(u64, u64)> = Vec::with_capacity(self.covered.len());
        for (start, end) in self.covered.drain(..) {
            match merged.last_mut() {
                // Touching counts as overlapping: two adjacent reads leave no
                // hole between them, and treating them as separate would make
                // a fully-read stream look incomplete forever.
                Some(last) if start <= last.1 => last.1 = last.1.max(end),
                _ => merged.push((start, end)),
            }
        }
        self.covered = merged;
    }

    fn is_complete(&self) -> bool {
        matches!(self.covered.as_slice(), [(0, end)] if *end >= self.len)
    }

    /// Move the working file into place. Only ever called once every byte is
    /// covered, so a file that appears under its final name is whole by
    /// construction — which is what lets `lookup` trust it without reading it.
    fn publish(&mut self) {
        let Some(file) = self.file.take() else {
            return;
        };
        if let Some(modified) = self.modified {
            let _ = file.set_modified(modified);
        }
        // Flush before the rename, not after: a rename publishes the name,
        // and a reader that finds the name must find the bytes too.
        if file.sync_all().is_err() {
            drop(file);
            let _ = fs::remove_file(&self.part);
            return;
        }
        drop(file);
        let renamed = {
            // The clears held across the rename: a clear counted before it
            // refuses it, one counted after sweeps the name it published.
            let clears = clears();
            clears.get(&self.dir).copied().unwrap_or(0) == self.cleared
                && fs::rename(&self.part, &self.final_path).is_ok()
        };
        if renamed {
            self.published = true;
            evict(&self.dir, self.max_bytes);
        } else {
            let _ = fs::remove_file(&self.part);
        }
    }

    fn poison(&mut self) {
        self.file = None;
        let _ = fs::remove_file(&self.part);
    }
}

impl Drop for CacheWriter {
    fn drop(&mut self) {
        // Anything not published is partial. Leaving it would accumulate
        // working files that no lookup can ever use and no clear expects.
        if !self.published {
            self.file = None;
            let _ = fs::remove_file(&self.part);
        }
    }
}

#[cfg(test)]
mod tests;
