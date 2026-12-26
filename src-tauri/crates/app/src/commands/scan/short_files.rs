//! Files too short to enter the library: ringtones, sound effects, the
//! jingles of a sample pack.
//!
//! One rule for every way in, asked where the scan is about to insert a
//! track, which is the only place one is inserted: a manual scan, the
//! watcher, a share, a drop and an import all end there. It judges **new**
//! files only. A short track already in the library stays: hiding it would take
//! `is_available = 0`, which means the file is gone, and deleting its row would
//! take its plays, its rating and its places in playlists with it. Nor does moving its file lose it: a new file
//! with the bytes of a track enters ([`Held`]), whether or not the scan could
//! tell which row it follows.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use sqlx::SqlitePool;

use waveflow_core::scanner::{hash_file, hash_file_full};

/// `profile_setting` key, in whole seconds; mirrored in the frontend's
/// `settingsRegistry.ts`. Absent or 0: every file enters.
const MIN_DURATION_KEY: &str = "library.min_track_duration_s";

/// The longest minimum taken, as the Settings field: past an hour it is a
/// slip of the keyboard, and it would keep whole albums out.
const MAX_MIN_DURATION_S: i64 = 3600;

/// The shortest file that enters the library, in milliseconds; 0 takes them
/// all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MinDuration(i64);

impl MinDuration {
    /// The profile's setting. A row that cannot be read is an error, not
    /// "off": the files it was to keep out would enter for good.
    pub(crate) async fn load(pool: &SqlitePool) -> Result<Self, sqlx::Error> {
        let stored: Option<String> =
            sqlx::query_scalar("SELECT value FROM profile_setting WHERE key = ?")
                .bind(MIN_DURATION_KEY)
                .fetch_optional(pool)
                .await?;
        Ok(Self::from_stored(stored.as_deref()))
    }

    fn from_stored(value: Option<&str>) -> Self {
        let seconds = value
            .and_then(|v| v.trim().parse::<i64>().ok())
            .unwrap_or(0);
        Self(seconds.clamp(0, MAX_MIN_DURATION_S) * 1000)
    }

    pub(crate) fn is_on(self) -> bool {
        self.0 > 0
    }

    /// Is a file of this length kept out? One whose length nobody could read
    /// (0) never is.
    pub(crate) fn keeps_out(self, duration_ms: i64) -> bool {
        duration_ms > 0 && duration_ms < self.0
    }
}

/// The bytes the profile's tracks hold, by size: what a short file is compared
/// with before it is kept out. Empty while the setting is off.
#[derive(Default)]
pub(crate) struct Held(HashMap<i64, Vec<String>>);

impl Held {
    pub(crate) async fn load(pool: &SqlitePool) -> Result<Self, sqlx::Error> {
        let rows: Vec<(i64, String)> =
            sqlx::query_as("SELECT DISTINCT file_size, file_hash FROM track")
                .fetch_all(pool)
                .await?;
        let mut held: HashMap<i64, Vec<String>> = HashMap::new();
        for (size, hash) in rows {
            held.entry(size).or_default().push(hash);
        }
        Ok(Self(held))
    }

    /// Does a track have this size? When none does, no file of that size holds
    /// the bytes of one, and it need not be read.
    pub(crate) fn has_size(&self, size: i64) -> bool {
        self.0.contains_key(&size)
    }

    /// Does a track hold the bytes of the file at `path`? `scanned` is the
    /// scanner's digest of it, read here when it is not known yet. A row may
    /// hold the editor's instead, over the whole file, which is then computed
    /// from the file, never compared with the other.
    ///
    /// A share's file is compared on the scanner's digest alone: the other
    /// would mean downloading it.
    ///
    /// Blocking: it can read the whole file, so never under SQLite's write
    /// lock.
    pub(crate) fn has(&self, path: &Path, size: i64, scanned: Option<&str>) -> bool {
        let Some(hashes) = self.0.get(&size) else {
            return false;
        };
        let holds = |hash: &str| hashes.iter().any(|held| held == hash);
        if scanned.is_some_and(holds) {
            return true;
        }
        if waveflow_core::network_locator::is_locator(path.to_string_lossy().as_ref()) {
            return false;
        }
        let read = scanned.is_none() && hash_file(path).is_ok_and(|hash| holds(&hash));
        read || hash_file_full(path).is_ok_and(|hash| holds(&hash))
    }
}

/// A file a scan kept out: what the disk said of it, and how long it plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ShortFile {
    pub(super) size: i64,
    pub(super) modified_ms: i64,
    pub(super) duration_ms: i64,
}

pub(super) type ShortFiles = HashMap<String, ShortFile>;

/// The files kept out, by database and folder, for as long as the app runs.
/// They have no row, so without this every scan would hash them and read
/// their tags again, and the watcher scans the folder at each change in it.
/// Not stored: the first scan of a launch reads them once more, which costs
/// less than a table that would hold the library's database to this version.
static KEPT_OUT: Mutex<Option<HashMap<(PathBuf, i64), ShortFiles>>> = Mutex::new(None);

/// What the last scan of this folder kept out.
pub(super) fn known(db: &Path, folder_id: i64) -> ShortFiles {
    KEPT_OUT
        .lock()
        .ok()
        .and_then(|kept| kept.as_ref()?.get(&(db.to_path_buf(), folder_id)).cloned())
        .unwrap_or_default()
}

/// Replace what is known of this folder.
pub(super) fn remember(db: &Path, folder_id: i64, files: ShortFiles) {
    let Ok(mut kept) = KEPT_OUT.lock() else {
        return;
    };
    let kept = kept.get_or_insert_with(HashMap::new);
    let key = (db.to_path_buf(), folder_id);
    if files.is_empty() {
        kept.remove(&key);
    } else {
        kept.insert(key, files);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_known_length_under_the_minimum_is_kept_out() {
        let min = MinDuration::from_stored(Some("30"));
        assert!(min.keeps_out(1));
        assert!(min.keeps_out(29_999));
        assert!(!min.keeps_out(30_000), "the minimum itself enters");
        assert!(!min.keeps_out(0), "an unknown length enters");
        assert!(!min.keeps_out(-1), "as does a nonsensical one");
    }

    #[test]
    fn anything_but_a_positive_number_takes_every_file() {
        for value in [None, Some("0"), Some("-5"), Some(""), Some("thirty")] {
            let min = MinDuration::from_stored(value);
            assert!(!min.is_on(), "{value:?}");
            assert!(!min.keeps_out(1), "{value:?}");
        }
    }

    #[test]
    fn a_minimum_past_an_hour_is_an_hour() {
        let min = MinDuration::from_stored(Some("999999"));
        assert!(min.keeps_out(3_599_999));
        assert!(!min.keeps_out(3_600_000));
    }
}
