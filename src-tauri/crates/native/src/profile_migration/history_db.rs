//! Store local listening history in the same profile tables as Tauri.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::{sqlite::SqliteConnectOptions, ConnectOptions, Connection, SqliteConnection};
use std::{
    collections::BTreeMap,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use super::{read_history, History, Play, DATABASE_ENTRY, PROFILE_MIGRATOR};

const IMPORT_KEY: &str = "waveflow_native.history_import.v1";
pub(super) const DETAIL_PREFIX: &str = "waveflow_native.history_detail.v1.";
pub(crate) const LEGACY_FILE: &str = "listening-history.json";

#[derive(Deserialize, Serialize)]
pub(super) struct Detail {
    pub(super) album: String,
    pub(super) duration: u64,
    pub(super) listened_ms: Option<u64>,
}

pub(crate) struct Store {
    database: SqliteConnection,
    runtime: tokio::runtime::Runtime,
}

impl Store {
    /// `profile` is the path of the GPUI settings file. Every profile owns
    /// its database, including profile zero's original settings directory.
    pub(crate) fn open(profile: &Path, recent: &[PathBuf]) -> Result<(Self, History)> {
        let path = profile.with_file_name(DATABASE_ENTRY);
        std::fs::create_dir_all(path.parent().context("Invalid profile directory")?)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let (database, data) = runtime.block_on(async {
            let mut database = SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .foreign_keys(true)
                .connect()
                .await?;
            PROFILE_MIGRATOR.run(&mut database).await?;
            import_legacy(&mut database, profile, recent).await?;
            let mut data = read_history(&mut database, &BTreeMap::new()).await?;
            data.undated = serde_json::from_str(
                &imported(&mut database)
                    .await?
                    .context("Missing history import marker")?,
            )?;
            Ok::<_, anyhow::Error>((database, data))
        })?;
        Ok((Self { database, runtime }, data))
    }

    pub(crate) fn append(&mut self, events: &[Play]) -> Result<()> {
        self.runtime.block_on(async {
            let mut tx = self.database.begin().await?;
            for event in events {
                let path = snapshot_path(&event.path)?;
                // The GPUI catalogue is still file-based. Keep orphan
                // snapshots for unmapped files, just as Tauri does after a
                // track is deleted. They can be reattached by a future scan.
                let track = sqlx::query_as::<_, (i64, String)>(
                    "SELECT id, file_hash FROM track WHERE file_path = ? ORDER BY id LIMIT 1",
                )
                .bind(path)
                .fetch_optional(&mut *tx)
                .await?;
                insert_play(
                    &mut tx,
                    event,
                    track.as_ref().map(|(id, hash)| (*id, hash.as_str())),
                    path,
                )
                .await?;
            }
            tx.commit().await?;
            Ok(())
        })
    }
}

pub(crate) fn read_legacy(profile: &Path, recent: &[PathBuf]) -> Result<History> {
    match std::fs::read(profile.with_file_name(LEGACY_FILE)) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).context("Could not read the previous listening history")
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(History {
            undated: recent.to_vec(),
            ..History::default()
        }),
        Err(error) => Err(error.into()),
    }
}

async fn imported(db: &mut SqliteConnection) -> Result<Option<String>> {
    Ok(
        sqlx::query_scalar("SELECT value FROM profile_setting WHERE key = ?")
            .bind(IMPORT_KEY)
            .fetch_optional(db)
            .await?,
    )
}

async fn import_legacy(
    db: &mut SqliteConnection,
    profile: &Path,
    recent: &[PathBuf],
) -> Result<()> {
    if imported(db).await?.is_some() {
        return Ok(());
    }
    let data = read_legacy(profile, recent)?;
    let mut tx = db.begin().await?;
    // Claim the import with the first write. A concurrent open sees the
    // marker only after all events have been written in the same transaction.
    let inserted =
        write_setting(&mut tx, IMPORT_KEY, &serde_json::to_string(&data.undated)?).await?;
    if inserted {
        for play in &data.events {
            insert_play(&mut tx, play, None, snapshot_path(&play.path)?).await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

fn snapshot_path(path: &Path) -> Result<Option<&str>> {
    (!path.as_os_str().is_empty())
        .then(|| {
            path.to_str()
                .context("A history file path is not valid Unicode")
        })
        .transpose()
}

pub(crate) async fn insert_play(
    db: &mut SqliteConnection,
    play: &Play,
    track: Option<(i64, &str)>,
    path: Option<&str>,
) -> Result<()> {
    let id = sqlx::query(
        "INSERT INTO play_event
            (track_id, played_at, listened_ms, completed, skipped, snapshot_hash,
             snapshot_path, snapshot_title, snapshot_artist)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(track.map(|(id, _)| id))
    .bind(play.ts)
    .bind(i64::try_from(play.listened_ms.unwrap_or(0)).unwrap_or(i64::MAX))
    .bind(play.completed)
    .bind(play.skipped)
    .bind(track.map(|(_, hash)| hash).filter(|hash| !hash.is_empty()))
    .bind(path)
    .bind(&play.title)
    .bind(&play.artist)
    .execute(&mut *db)
    .await?
    .last_insert_rowid();
    // The existing schema has no album/duration snapshot when a track is
    // absent and represents unknown listened_ms as zero. Keep those fields
    // in the portable profile's extension settings without changing Tauri's
    // migration history or the canonical play fields it queries.
    let detail = Detail {
        album: play.album.clone(),
        duration: play.duration,
        listened_ms: play.listened_ms,
    };
    write_setting(
        db,
        &format!("{DETAIL_PREFIX}{id}.{}", play.ts),
        &serde_json::to_string(&detail)?,
    )
    .await?;
    Ok(())
}

async fn write_setting(db: &mut SqliteConnection, key: &str, value: &str) -> Result<bool> {
    let result = sqlx::query(
        "INSERT INTO profile_setting (key, value, value_type, updated_at) VALUES (?, ?, 'json', ?)
         ON CONFLICT(key) DO NOTHING",
    )
    .bind(key)
    .bind(value)
    .bind(chrono::Utc::now().timestamp_millis())
    .execute(db)
    .await?;
    Ok(result.rows_affected() != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{library::Settings, profile_export};

    fn play(path: &Path, ts: i64, listened_ms: Option<u64>) -> Play {
        Play {
            path: path.to_path_buf(),
            ts,
            title: "A removed track".into(),
            artist: "Artist".into(),
            album: "Original album".into(),
            duration: 54_321,
            listened_ms,
            completed: false,
            skipped: true,
        }
    }

    #[test]
    fn migrates_once_appends_and_round_trips_an_archive() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let profile = temp.path().join("studio.json");
        let removed = temp.path().join("removed.flac");
        let history = History {
            // Keep both real plays even with the same file and timestamp.
            events: vec![play(&removed, 1, None), play(&removed, 1, Some(0))],
            undated: vec![temp.path().join("undated.flac")],
        };
        let original = serde_json::to_vec(&history)?;
        let legacy = profile.with_file_name(LEGACY_FILE);
        std::fs::write(&legacy, &original)?;

        let (mut store, migrated) = Store::open(&profile, &[])?;
        assert_eq!(serde_json::to_vec(&migrated)?, original);
        store.append(&[play(&removed, 2, Some(20_000))])?;
        drop(store);
        assert_eq!(std::fs::read(&legacy)?, original);

        let (_store, reopened) = Store::open(&profile, &[])?;
        assert_eq!(reopened.events.len(), 3);
        assert_eq!(reopened.events[2].listened_ms, Some(20_000));
        let second_profile = temp.path().join("second").join("studio.json");
        let (_second, empty) = Store::open(&second_profile, &[])?;
        assert!(empty.events.is_empty());

        let expected = serde_json::to_vec(&reopened)?;
        let archive = temp.path().join("saved.waveflow");
        profile_export::write(
            &archive,
            profile_export::Snapshot {
                settings: Settings::default(),
                tracks: Vec::new(),
                history: reopened,
            },
        )?;
        assert_eq!(
            serde_json::to_vec(&super::super::read(&archive)?.history)?,
            expected
        );
        Ok(())
    }

    #[test]
    fn a_failed_migration_can_retry_without_partial_rows() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let profile = temp.path().join("studio.json");
        let legacy = History {
            events: vec![play(Path::new(""), 1, None), play(Path::new(""), 2, None)],
            undated: Vec::new(),
        };
        let original = serde_json::to_vec(&legacy)?;
        std::fs::write(profile.with_file_name(LEGACY_FILE), &original)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let connect = SqliteConnectOptions::new().filename(profile.with_file_name(DATABASE_ENTRY));
        runtime.block_on(async {
            let mut db = connect.clone().create_if_missing(true).connect().await?;
            PROFILE_MIGRATOR.run(&mut db).await?;
            sqlx::query(
                "CREATE TRIGGER refuse_second_play BEFORE INSERT ON play_event
                         WHEN NEW.played_at = 2 BEGIN SELECT RAISE(ABORT, 'fixture'); END",
            )
            .execute(&mut db)
            .await?;
            db.close().await
        })?;
        assert!(Store::open(&profile, &[]).is_err());
        runtime.block_on(async {
            let mut db = connect.connect().await?;
            assert!(imported(&mut db).await?.is_none());
            let plays: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM play_event")
                .fetch_one(&mut db)
                .await?;
            assert_eq!(plays, 0);
            sqlx::query("DROP TRIGGER refuse_second_play")
                .execute(&mut db)
                .await?;
            db.close().await?;
            Ok::<_, anyhow::Error>(())
        })?;
        let (_store, migrated) = Store::open(&profile, &[])?;
        assert_eq!(serde_json::to_vec(&migrated)?, original);
        Ok(())
    }
}
