use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
};

use anyhow::{ensure, Context as _, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    catalogue::{Library, Playlist, Records, Route, Tab},
    history::History,
    music_actions::{Change, Personal, Reply},
    Client,
};

const MAX_PENDING: usize = 512;
const CACHE_BUDGET: u64 = 48 * 1024 * 1024;
#[derive(Clone, Default, Deserialize, Serialize)]
pub(crate) struct Outbox {
    entries: Vec<Pending>,
    pub rejected: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Pending {
    id: String,
    pub change: Change,
}

impl Outbox {
    pub fn entries(&self) -> &[Pending] {
        &self.entries
    }

    pub fn has_positional_dependency(&self, change: &Change) -> bool {
        if !matches!(change, Change::Move { .. } | Change::Remove { .. }) {
            return false;
        }
        self.entries.iter().any(|pending| {
            pending.change.changes_order() && pending.change.playlist_id() == change.playlist_id()
        })
    }
}

pub(crate) struct Delivery {
    pub outbox: Outbox,
    pub applied: Option<(Change, Option<Playlist>)>,
}

impl Client {
    fn music_dir(&self) -> PathBuf {
        let key = hash(&(self.base(), &self.user_id));
        self.path.with_file_name("server-music").join(key)
    }

    fn lock_music_files(&self) -> Result<File> {
        let dir = self.music_dir();
        fs::create_dir_all(&dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join("music.lock"))?;
        lock.lock()?;
        Ok(lock)
    }

    pub fn music_outbox(&self) -> Result<Outbox> {
        Ok(read(&self.music_dir().join("pending.json"))?.unwrap_or_default())
    }

    pub fn queue_music_change(&self, change: Change) -> Result<Outbox> {
        let _guard = self.lock_music_files()?;
        let mut queue = self.music_outbox()?;
        ensure!(
            queue.entries.len() < MAX_PENDING,
            "The server changes queue is full."
        );
        ensure!(
            !queue.entries.iter().any(|pending| matches!(&pending.change, Change::Delete(id) if Some(id.as_str()) == change.playlist_id())),
            "This playlist is already queued for deletion."
        );
        ensure!(
            !queue.has_positional_dependency(&change),
            "Wait for the earlier playlist change to sync before editing its order."
        );
        queue.entries.push(Pending {
            id: uuid::Uuid::new_v4().to_string(),
            change,
        });
        self.save_outbox(&queue)?;
        Ok(queue)
    }

    pub fn discard_rejected_music(&self) -> Result<Outbox> {
        let _guard = self.lock_music_files()?;
        let mut queue = self.music_outbox()?;
        if queue.rejected.take().is_some() {
            ensure!(
                !queue.entries.is_empty(),
                "The server changes queue is inconsistent."
            );
            queue.entries.remove(0);
            self.save_outbox(&queue)?;
        }
        Ok(queue)
    }

    fn save_outbox(&self, queue: &Outbox) -> Result<()> {
        write(&self.music_dir().join("pending.json"), queue)
            .context("Could not save the server changes queue.")
    }

    pub fn deliver_music_change(&self) -> Result<Delivery> {
        let queue = self.music_outbox()?;
        let Some(entry) = queue.entries.first().filter(|_| queue.rejected.is_none()) else {
            return Ok(Delivery {
                outbox: queue,
                applied: None,
            });
        };
        let operation = uuid::Uuid::parse_str(&entry.id)?;
        let response = self.send_music_change(&entry.change, operation)?;
        let _guard = self.lock_music_files()?;
        let mut queue = self.music_outbox()?;
        let mut applied = None;
        if queue
            .entries
            .first()
            .is_some_and(|head| head.id == entry.id)
        {
            match response {
                Reply::Applied(playlist) => {
                    self.cache_delivery(&entry.change, playlist.as_ref())?;
                    queue.entries.remove(0);
                    applied = Some((entry.change.clone(), playlist));
                }
                Reply::Rejected(message) => queue.rejected = Some(message.to_owned()),
            }
            self.save_outbox(&queue)?;
        }
        Ok(Delivery {
            outbox: queue,
            applied,
        })
    }

    pub fn read_music_catalogue(
        &self,
        route: &Route,
        library: Option<&str>,
        offset: usize,
        cached: bool,
    ) -> Result<(Records, bool)> {
        let path = self.catalogue_path(route, library, offset);
        self.read_music_cache(&path, cached, || self.catalogue(route, library, offset))
    }

    pub fn read_music_libraries(&self, cached: bool) -> Result<Vec<Library>> {
        self.read_music_cache(&self.cache_path("libraries.json"), cached, || {
            self.libraries()
        })
        .map(|(items, _)| items)
    }

    pub fn read_music_history(&self, cached: bool) -> Result<(History, bool)> {
        let path = self.cache_path("history.json");
        self.read_music_cache(&path, cached, || {
            self.fetch_music_history(read::<History>(&path).ok().flatten().unwrap_or_default())
        })
    }

    pub fn read_music_personal(&self, cached: bool) -> Result<Personal> {
        self.read_music_cache(&self.cache_path("personal.json"), cached, || {
            self.personal_music()
        })
        .map(|(data, _)| data)
    }

    pub fn read_owned_playlists(&self, cached: bool) -> Result<Vec<Playlist>> {
        let (records, _) =
            self.read_music_catalogue(&Route::Browse(Tab::Playlists), None, 0, cached)?;
        let Records::Playlists(items) = records else {
            return Ok(Vec::new());
        };
        Ok(items
            .into_iter()
            .filter(|item| self.owns_playlist(item))
            .collect())
    }

    fn read_music_cache<T: DeserializeOwned + Serialize>(
        &self,
        file: &Path,
        cached: bool,
        fetch: impl FnOnce() -> Result<T>,
    ) -> Result<(T, bool)> {
        if cached {
            return read(file)?
                .map(|data| (data, true))
                .context("This view is not saved for offline use yet.");
        }
        let version = modified(file);
        match fetch() {
            Ok(data) => {
                if let Ok(_guard) = self.lock_music_files() {
                    // A concurrent read or replay may have updated this entry
                    // while the request was in flight.
                    if modified(file) == version && write(file, &data).is_ok() {
                        prune_cache(&self.music_dir().join("cache"));
                    }
                }
                Ok((data, false))
            }
            Err(network_error) => read(file)
                .ok()
                .flatten()
                .map(|data| (data, true))
                .ok_or(network_error),
        }
    }

    fn catalogue_path(&self, route: &Route, library: Option<&str>, offset: usize) -> PathBuf {
        // Detail screens and playlist listings do not depend on the filter.
        let library = match route {
            Route::Browse(Tab::Playlists)
            | Route::Album(_)
            | Route::Artist(_)
            | Route::Playlist(_) => None,
            _ => library,
        };
        self.cache_path(&format!("{}.json", hash(&(route, library, offset))))
    }

    fn cache_path(&self, file: &str) -> PathBuf {
        self.music_dir().join("cache").join(file)
    }

    fn cache_delivery(&self, change: &Change, playlist: Option<&Playlist>) -> Result<()> {
        match change {
            Change::Listen { song, played_at } => {
                let path = self.cache_path("history.json");
                let mut history = read::<History>(&path).ok().flatten().unwrap_or_default();
                history.confirm(song.as_ref().clone(), *played_at);
                write(&path, &history)?;
            }
            Change::Favorite(..) | Change::Rating(..) => {
                let path = self.cache_path("personal.json");
                let mut state = read::<Personal>(&path).ok().flatten().unwrap_or_default();
                state.update(change.clone());
                write(&path, &state)?;
            }
            _ => {
                if let Some(playlist) = playlist {
                    write(
                        &self.catalogue_path(&Route::Playlist(playlist.id.clone()), None, 0),
                        &Records::Playlist(playlist.clone()),
                    )?;
                } else if let Change::Delete(id) = change {
                    let path = self.catalogue_path(&Route::Playlist(id.clone()), None, 0);
                    if let Err(error) = fs::remove_file(path) {
                        if error.kind() != io::ErrorKind::NotFound {
                            return Err(error.into());
                        }
                    }
                }
                let path = self.catalogue_path(&Route::Browse(Tab::Playlists), None, 0);
                let mut lists = match read(&path).ok().flatten() {
                    Some(Records::Playlists(lists)) => lists,
                    _ => Vec::new(),
                };
                if let Some(playlist) = playlist {
                    lists.retain(|entry| entry.id != playlist.id);
                    let mut summary = playlist.clone();
                    summary.song_count = summary.songs.len();
                    summary.songs.clear();
                    lists.insert(0, summary);
                } else if let Change::Delete(id) = change {
                    lists.retain(|list| list.id != *id);
                }
                write(&path, &Records::Playlists(lists))?;
            }
        }
        Ok(())
    }
}

fn hash<T: Serialize>(value: &T) -> String {
    let bytes = serde_json::to_vec(value).expect("the music cache key is serializable");
    URL_SAFE_NO_PAD.encode(Sha256::digest(bytes))
}

fn read<T: DeserializeOwned>(file: &Path) -> Result<Option<T>> {
    match fs::read(file) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn write<T: Serialize>(file: &Path, value: &T) -> Result<()> {
    waveflow_core::atomic_write::write_bytes(file, &serde_json::to_vec(value)?)?;
    Ok(())
}

fn modified(file: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(file).ok()?.modified().ok()
}

fn prune_cache(folder: &Path) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    let mut entries: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            let path = entry.path();
            if !meta.is_file()
                || matches!(
                    path.file_name()?.to_str()?,
                    "libraries.json" | "personal.json" | "history.json"
                )
            {
                return None;
            }
            Some((meta.modified().ok()?, meta.len(), path))
        })
        .collect();
    entries.sort_by_key(|entry| entry.0);
    let mut bytes = entries.iter().map(|entry| entry.1).sum::<u64>();
    for (_, size, path) in entries {
        if bytes <= CACHE_BUDGET {
            break;
        }
        if fs::remove_file(path).is_ok() {
            bytes -= size;
        }
    }
}
