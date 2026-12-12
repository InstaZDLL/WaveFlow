//! Read the v1 portable profile exported by WaveFlow's Tauri app.

pub(crate) mod history_db;

use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha384};
use sqlx::{
    migrate::Migrator,
    sqlite::{SqliteConnectOptions, SqliteConnection},
    AssertSqlSafe, ConnectOptions, Connection,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
};
use tempfile::TempDir;
use waveflow_core::artwork::avatar::{normalize_avatar, MAX_AVATAR_SOURCE_BYTES};
use zip::{read::ZipFile, result::ZipError, ZipArchive};

use crate::{
    imported_smart::ImportedSmart,
    library::{podcast_country, LyricsLocalization, Settings},
    playlists::{Playlist, PlaylistId, PlaylistLook, SmartField, SmartRule},
};

pub(crate) const ARCHIVE_VERSION: u32 = 1;
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
pub(crate) const MAX_DATABASE_BYTES: u64 = 8 * 1024 * 1024 * 1024;
pub(crate) const MAX_COVERS_BYTES: usize = 128 * 1024 * 1024;
pub(crate) const DATABASE_ENTRY: &str = "data.db";
pub(crate) static PROFILE_MIGRATOR: Migrator = sqlx::migrate!("../../migrations/profile");

#[derive(Deserialize)]
struct Manifest {
    archive_version: u32,
    profile_name: String,
    app_version: String,
    exported_at: String,
}

pub(crate) struct Import {
    pub(crate) name: String,
    pub(crate) archive_version: u32,
    pub(crate) app_version: String,
    pub(crate) exported_at: String,
    pub(crate) settings: Settings,
    pub(crate) history: History,
    pub(crate) avatar: Option<Vec<u8>>,
    pub(crate) covers: Vec<PlaylistCover>,
    pub(crate) smart_playlists: usize,
    pub(crate) track_count: usize,
    pub(crate) tracks_without_path: usize,
    pub(crate) track_paths: Vec<PathBuf>,
    temporary: TempDir,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub(crate) struct History {
    pub(crate) events: Vec<Play>,
    pub(crate) undated: Vec<PathBuf>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Play {
    pub(crate) path: PathBuf,
    pub(crate) ts: i64,
    pub(crate) title: String,
    pub(crate) artist: String,
    pub(crate) album: String,
    pub(crate) duration: u64,
    #[serde(default)]
    pub(crate) listened_ms: Option<u64>,
    #[serde(default)]
    pub(crate) completed: bool,
    #[serde(default)]
    pub(crate) skipped: bool,
}

pub(crate) struct PlaylistCover {
    pub(crate) playlist_id: PlaylistId,
    pub(crate) png: Vec<u8>,
}

impl Import {
    pub(crate) fn database_path(&self) -> PathBuf {
        self.temporary.path().join(DATABASE_ENTRY)
    }
}

/// This is blocking work. Call from the UI's background executor.
pub(crate) fn read(path: &Path) -> Result<Import> {
    if tokio::runtime::Handle::try_current().is_ok() {
        return std::thread::scope(|scope| {
            scope
                .spawn(|| read_archive(path))
                .join()
                .map_err(|_| anyhow!("Profile archive reader stopped unexpectedly"))?
        });
    }
    read_archive(path)
}

fn read_archive(path: &Path) -> Result<Import> {
    let file = File::open(path).context("Could not open the WaveFlow profile archive")?;
    let mut archive = ZipArchive::new(file).context("Invalid WaveFlow profile archive")?;
    let manifest_bytes = entry_bytes(&mut archive, "manifest.json", MAX_MANIFEST_BYTES)?
        .context("Profile archive is missing manifest.json")?;
    let manifest: Manifest =
        serde_json::from_slice(&manifest_bytes).context("Invalid profile archive manifest")?;
    ensure!(
        manifest.archive_version == ARCHIVE_VERSION,
        "Unsupported WaveFlow profile archive version {}",
        manifest.archive_version
    );
    let name = manifest.profile_name.trim().to_owned();
    ensure!(!name.is_empty(), "The profile archive has no profile name");

    let temporary = tempfile::tempdir().context("Could not prepare the profile archive")?;
    let database_path = temporary.path().join(DATABASE_ENTRY);
    {
        let entry = archive
            .by_name(DATABASE_ENTRY)
            .context("Profile archive is missing data.db")?;
        validate_entry(&entry, MAX_DATABASE_BYTES)?;
        let expected = entry.size();
        let mut source = entry.take(MAX_DATABASE_BYTES + 1);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut database = options.open(&database_path)?;
        let size =
            io::copy(&mut source, &mut database).context("Could not read profile data.db")?;
        ensure!(size == expected, "Invalid profile database entry size");
        database.flush()?;
    }

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("Could not start the profile database reader")?;
    let projection = runtime
        .block_on(read_database(&database_path))
        .context("Could not read the archived profile database")?;
    let avatar = read_image(&mut archive, "avatar.png")?;
    let mut covers = Vec::new();
    let mut cover_bytes = 0;
    for (playlist_id, hash) in projection.cover_hashes {
        if !valid_cover_hash(&hash) {
            continue;
        }
        if let Some(png) = read_image(&mut archive, &format!("metadata_artwork/{hash}.jpg"))? {
            cover_bytes += png.len();
            if cover_bytes > MAX_COVERS_BYTES {
                break;
            }
            covers.push(PlaylistCover { playlist_id, png });
        }
    }

    Ok(Import {
        name,
        archive_version: manifest.archive_version,
        app_version: manifest.app_version,
        exported_at: manifest.exported_at,
        settings: projection.settings,
        history: projection.history,
        avatar,
        covers,
        smart_playlists: projection.smart_playlists,
        track_count: projection.track_count,
        tracks_without_path: projection.tracks_without_path,
        track_paths: projection.track_paths.into_iter().collect(),
        temporary,
    })
}

fn validate_entry(entry: &ZipFile<'_, File>, limit: u64) -> Result<()> {
    ensure!(
        !entry.is_dir() && !entry.is_symlink() && entry.size() <= limit,
        "Invalid or oversized profile archive entry: {}",
        entry.name()?
    );
    Ok(())
}

fn entry_bytes(archive: &mut ZipArchive<File>, name: &str, limit: u64) -> Result<Option<Vec<u8>>> {
    let entry = match archive.by_name(name) {
        Ok(entry) => entry,
        Err(ZipError::FileNotFound) => return Ok(None),
        Err(error) => return Err(error).context("Could not read the profile archive entry"),
    };
    validate_entry(&entry, limit)?;
    let expected = entry.size();
    let mut bytes = Vec::new();
    entry.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == expected,
        "Invalid profile archive entry size"
    );
    Ok(Some(bytes))
}

fn read_image(archive: &mut ZipArchive<File>, name: &str) -> Result<Option<Vec<u8>>> {
    Ok(entry_bytes(archive, name, MAX_AVATAR_SOURCE_BYTES)?
        .and_then(|bytes| normalize_avatar(&bytes).ok()))
}

fn valid_cover_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Retain absolute paths from both kinds of desktop for folder remapping.
/// Keep URL-like locators and network shares out of the native scanner.
pub(crate) fn local_path(value: &str) -> Option<PathBuf> {
    if value.contains('\0') || value.starts_with("//") || value.starts_with("\\\\") {
        return None;
    }
    if let [drive, b':', b'/' | b'\\', ..] = value.as_bytes() {
        return (*drive)
            .is_ascii_alphabetic()
            .then(|| value.replace('\\', "/"))
            .and_then(|portable| {
                let safe = portable[3..]
                    .split('/')
                    .all(|part| !part.contains(':') && part.trim_end_matches(' ') != "..");
                safe.then(|| PathBuf::from(portable))
            });
    }
    let path = Path::new(value);
    (value.starts_with('/') && !path.components().any(|part| part == Component::ParentDir))
        .then(|| path.to_owned())
}

#[derive(Default)]
struct Projection {
    settings: Settings,
    history: History,
    cover_hashes: Vec<(PlaylistId, String)>,
    smart_playlists: usize,
    track_count: usize,
    tracks_without_path: usize,
    track_paths: BTreeSet<PathBuf>,
}

async fn read_database(path: &Path) -> Result<Projection> {
    let mut db = SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .immutable(true)
        .pragma("trusted_schema", "OFF")
        .disable_statement_logging()
        .connect()
        .await?;
    let integrity: String = sqlx::query_scalar("PRAGMA quick_check(1)")
        .fetch_one(&mut db)
        .await?;
    ensure!(integrity == "ok", "The profile database is damaged");

    let tables: HashSet<String> =
        sqlx::query_scalar("SELECT name FROM sqlite_schema WHERE type = 'table'")
            .fetch_all(&mut db)
            .await?
            .into_iter()
            .collect();
    if tables.contains("_sqlx_migrations") {
        validate_migrations(&mut db).await?;
    }
    for name in [
        "library",
        "library_folder",
        "track",
        "artist",
        "album",
        "playlist",
        "playlist_track",
        "liked_track",
        "play_event",
        "profile_setting",
    ] {
        ensure!(
            tables.contains(name),
            "The profile database is missing {name}"
        );
    }

    let mut result = Projection::default();
    read_settings(&mut db, &mut result.settings).await?;
    let paths = read_library(&mut db, &tables, &mut result).await?;
    read_playlists(&mut db, &tables, &paths, &mut result).await?;
    if result.settings.playlists.iter().any(|list| {
        list.smart
            .as_ref()
            .and_then(|rule| rule.imported.as_ref())
            .is_some_and(|rule| rule.custom_rules().is_some())
    }) {
        let metadata = &mut result.settings.archive_playlist_metadata;
        if tables.contains("genre") {
            metadata.genres = sqlx::query_as("SELECT id, name FROM genre")
                .fetch_all(&mut db)
                .await?
                .into_iter()
                .collect();
        }
        if has_column(&mut db, "track", "added_at").await? {
            metadata.added = sqlx::query_as::<_, (i64, i64)>("SELECT id, added_at FROM track")
                .fetch_all(&mut db)
                .await?
                .into_iter()
                .filter_map(|(id, added)| Some((paths.get(&id)?.clone(), (added, id))))
                .collect();
        }
        if tables.contains("track_analysis") {
            let cutoff = if has_column(&mut db, "track_analysis", "cutoff_hz").await? {
                "cutoff_hz"
            } else {
                "NULL"
            };
            let query = format!("SELECT track_id, bpm, {cutoff} FROM track_analysis");
            metadata.analysis =
                sqlx::query_as::<_, (i64, Option<f64>, Option<f64>)>(AssertSqlSafe(query))
                    .fetch_all(&mut db)
                    .await?
                    .into_iter()
                    .filter_map(|(id, bpm, cutoff_hz)| {
                        Some((
                            paths.get(&id)?.clone(),
                            crate::imported_smart::Analysis {
                                bpm: bpm.filter(|value| value.is_finite()),
                                cutoff_hz: cutoff_hz.filter(|value| value.is_finite()),
                            },
                        ))
                    })
                    .collect();
        }
    }
    result.history = read_history(&mut db, &paths).await?;
    let extras: Option<String> =
        sqlx::query_scalar("SELECT value FROM profile_setting WHERE key = ?")
            .bind(crate::profile_export::NATIVE_EXTRAS)
            .fetch_optional(&mut db)
            .await?;
    if let Some(extras) = extras
        .as_deref()
        .and_then(|value| serde_json::from_str::<crate::profile_export::NativeExtras>(value).ok())
    {
        result.settings.recent = extras
            .recent
            .into_iter()
            .filter_map(|path| local_path(path.to_str()?))
            .collect();
        result.history.undated = extras
            .undated
            .into_iter()
            .filter_map(|path| local_path(path.to_str()?))
            .collect();
        result.settings.lyrics_overrides.extend(
            extras
                .lyrics
                .into_iter()
                .filter_map(|(path, lyrics)| Some((local_path(path.to_str()?)?, lyrics))),
        );
        result.settings.profile_color_id = extras.colour.filter(|id| {
            crate::profiles::PROFILE_COLORS
                .iter()
                .any(|colour| colour.id == id.as_str())
        });
    }
    let mut seen = HashSet::new();
    result.settings.recent = result
        .settings
        .recent
        .into_iter()
        .chain(
            result
                .history
                .events
                .iter()
                .rev()
                .map(|play| play.path.clone()),
        )
        .chain(result.history.undated.iter().cloned())
        .filter(|path| !path.as_os_str().is_empty() && seen.insert(path.clone()))
        .take(100)
        .collect();

    db.close().await?;
    Ok(result)
}

async fn validate_migrations(db: &mut SqliteConnection) -> Result<()> {
    let stored = sqlx::query_as::<_, (i64, bool, Vec<u8>)>(
        "SELECT version, success, checksum FROM _sqlx_migrations ORDER BY version",
    )
    .fetch_all(db)
    .await?;
    for (version, success, checksum) in stored {
        let migration = PROFILE_MIGRATOR
            .iter()
            .find(|local| local.version == version)
            .with_context(|| format!(
                "Profile migration {version} is unknown. It requires a newer or different WaveFlow build."
            ))?;
        ensure!(success, "Profile migration {version} did not finish");
        if migration.checksum.as_ref() != checksum {
            // Tauri also accepts an older Windows checkout's CRLF checksum.
            // Read it as-is so the retained copy remains identical to the export.
            let lf = migration.sql.as_str().replace("\r\n", "\n");
            let crlf = lf.replace('\n', "\r\n");
            ensure!(
                checksum == Sha384::digest(lf).as_slice()
                    || checksum == Sha384::digest(crlf).as_slice(),
                "Profile migration {version} has a different checksum than this WaveFlow build"
            );
        }
    }
    Ok(())
}

async fn read_settings(db: &mut SqliteConnection, settings: &mut Settings) -> Result<()> {
    settings.podcast_country = podcast_country();
    let rows = sqlx::query_as::<_, (String, String)>(
        "SELECT key, value FROM profile_setting WHERE key IN (
            'appearance.theme.id', 'player.volume', 'ui.single_click_play',
            'immersive.use_native_fullscreen', 'lyrics.localization_mode',
            'lyrics.editor_reaction_ms', 'audio.keep_pitch'
        )",
    )
    .fetch_all(db)
    .await?;
    for (key, value) in rows {
        match key.as_str() {
            "appearance.theme.id" => settings.theme = value,
            "player.volume" => settings.volume = value.parse().ok().filter(|&volume| volume <= 100),
            "ui.single_click_play" => {
                settings.single_click_play = parse_bool(&value).unwrap_or_default()
            }
            "immersive.use_native_fullscreen" => {
                settings.immersive_fullscreen = parse_bool(&value).unwrap_or_default();
            }
            "lyrics.localization_mode" => {
                settings.lyrics_localization = match value.as_str() {
                    "romanization" => LyricsLocalization::Romanization,
                    "translation" => LyricsLocalization::Translation,
                    _ => LyricsLocalization::Off,
                };
            }
            "lyrics.editor_reaction_ms" => {
                settings.lyrics_reaction_ms = value.parse::<u16>().unwrap_or_default().min(500);
            }
            "audio.keep_pitch" => settings.keep_pitch = parse_bool(&value),
            _ => (),
        }
    }
    Ok(())
}

fn parse_bool(value: &str) -> Option<bool> {
    match value {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

async fn has_column(db: &mut SqliteConnection, table: &str, column: &str) -> Result<bool> {
    Ok(sqlx::query_scalar::<_, i64>(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name = ?)",
    )
    .bind(table)
    .bind(column)
    .fetch_one(db)
    .await?
        != 0)
}

async fn read_library(
    db: &mut SqliteConnection,
    tables: &HashSet<String>,
    result: &mut Projection,
) -> Result<BTreeMap<i64, PathBuf>> {
    let mut folders = HashSet::new();
    result.settings.folders =
        sqlx::query_scalar::<_, String>("SELECT path FROM library_folder ORDER BY id")
            .fetch_all(&mut *db)
            .await?
            .into_iter()
            .filter_map(|path| local_path(&path))
            .filter(|path| folders.insert(path.clone()))
            .collect();

    let rows = if has_column(db, "track", "rating").await? {
        "SELECT id, file_path, rating FROM track ORDER BY id"
    } else {
        "SELECT id, file_path, NULL FROM track ORDER BY id"
    };
    let mut paths = BTreeMap::new();
    for (id, path, rating) in sqlx::query_as::<_, (i64, String, Option<i64>)>(rows)
        .fetch_all(&mut *db)
        .await?
    {
        result.track_count += 1;
        let Some(path) = local_path(&path) else {
            result.tracks_without_path += 1;
            continue;
        };
        if let Some(rating) = rating.filter(|rating| (1..=255).contains(rating)) {
            let stars = ((rating + 25) / 51).max(1) as u8;
            result.settings.ratings.insert(path.clone(), stars);
        }
        result.track_paths.insert(path.clone());
        paths.insert(id, path);
    }

    let mut liked = HashSet::new();
    result.settings.liked = sqlx::query_scalar::<_, i64>(
        "SELECT track_id FROM liked_track ORDER BY liked_at, track_id",
    )
    .fetch_all(&mut *db)
    .await?
    .into_iter()
    .filter_map(|id| paths.get(&id))
    .filter(|&path| liked.insert(path.clone()))
    .cloned()
    .collect();

    if tables.contains("mood_override") {
        for (track_id, mood) in sqlx::query_as::<_, (i64, String)>(
            "SELECT track_id, mood FROM mood_override WHERE kind = 'include' ORDER BY added_at",
        )
        .fetch_all(&mut *db)
        .await?
        {
            let Some(path) = paths.get(&track_id) else {
                continue;
            };
            let label = match mood.as_str() {
                "focus" => "Focused",
                "chill" => "Chill",
                "workout" => "Workout",
                "party" => "Party",
                "sleep" => "Sleep",
                _ => continue,
            };
            let moods = result.settings.moods.entry(path.clone()).or_default();
            if !moods.iter().any(|mood| mood == label) {
                moods.push(label.to_owned());
            }
        }
    }

    // Older releases kept editor documents in the profile. Newer Tauri
    // builds keep lyrics in a separate app database, outside this archive.
    if tables.contains("lyrics") {
        for (track_id, content) in sqlx::query_as::<_, (i64, String)>(
            "SELECT track_id, content FROM lyrics WHERE source = 'manual'",
        )
        .fetch_all(&mut *db)
        .await?
        {
            if let Some(path) = paths.get(&track_id) {
                result
                    .settings
                    .lyrics_overrides
                    .insert(path.clone(), content);
            }
        }
    }
    Ok(paths)
}

struct Entry {
    position: i64,
    track: bool,
    ordinal: i64,
    path: PathBuf,
}

async fn read_playlists(
    db: &mut SqliteConnection,
    tables: &HashSet<String>,
    paths: &BTreeMap<i64, PathBuf>,
    result: &mut Projection,
) -> Result<()> {
    let mut entries: BTreeMap<i64, Vec<Entry>> = BTreeMap::new();
    for (playlist, track, position) in sqlx::query_as::<_, (i64, i64, i64)>(
        "SELECT playlist_id, track_id, position FROM playlist_track",
    )
    .fetch_all(&mut *db)
    .await?
    {
        if let Some(path) = paths.get(&track) {
            entries.entry(playlist).or_default().push(Entry {
                position,
                track: true,
                ordinal: track,
                path: path.clone(),
            });
        }
    }
    if tables.contains("playlist_placeholder") {
        for (playlist, locator, position, ordinal) in sqlx::query_as::<_, (i64, String, i64, i64)>(
            "SELECT playlist_id, locator, position, ordinal FROM playlist_placeholder
             WHERE locator IS NOT NULL ORDER BY id",
        )
        .fetch_all(&mut *db)
        .await?
        {
            if let Some(path) = local_path(&locator) {
                entries.entry(playlist).or_default().push(Entry {
                    position,
                    track: false,
                    ordinal,
                    path,
                });
            }
        }
    }

    let cover = if !has_column(db, "playlist", "cover_hash").await? {
        "NULL"
    } else if has_column(db, "playlist", "cover_is_auto").await? {
        "CASE WHEN cover_is_auto = 0 THEN cover_hash END"
    } else {
        "cover_hash"
    };
    let color = if has_column(db, "playlist", "color_mode").await? {
        "CASE WHEN color_mode = 'manual' THEN color_id END"
    } else {
        "color_id"
    };
    let rules = if has_column(db, "playlist", "smart_rules").await? {
        "smart_rules"
    } else {
        "NULL"
    };
    let query = format!(
        "SELECT id, name, description, icon_id, is_smart, {cover}, {color}, {rules}
         FROM playlist ORDER BY position, updated_at DESC, id"
    );
    result.settings.next_playlist_id = 1;
    for (source_id, name, description, icon, is_smart, cover_hash, color, rules) in
        sqlx::query_as::<
            _,
            (
                i64,
                String,
                Option<String>,
                String,
                bool,
                Option<String>,
                Option<String>,
                Option<String>,
            ),
        >(AssertSqlSafe(query)) // Interpolated expressions are project-owned constants.
        .fetch_all(&mut *db)
        .await?
    {
        result.smart_playlists += usize::from(is_smart);
        let Ok(id) = PlaylistId::try_from(source_id) else {
            bail!("Invalid playlist id in the archived profile");
        };
        ensure!(id != 0, "Invalid playlist id in the archived profile");
        let mut tracks = entries.remove(&source_id).unwrap_or_default();
        tracks.sort_by_key(|entry| (entry.position, entry.track, entry.ordinal));
        result.settings.playlists.push(Playlist {
            id,
            name,
            description: description.unwrap_or_default(),
            tracks: tracks.into_iter().map(|entry| entry.path).collect(),
            smart: is_smart.then(|| SmartRule {
                field: SmartField::All,
                value: String::new(),
                sort: Default::default(),
                limit: None,
                imported: Some(ImportedSmart { raw: rules }),
                custom: None,
            }),
            look: PlaylistLook {
                icon: match icon.as_str() {
                    "mic" => "microphone".into(),
                    "waves" => "wave".into(),
                    "zap" => "bolt".into(),
                    _ => icon,
                },
                color: color.as_deref().and_then(playlist_color),
                cover: None,
            },
        });
        result.settings.next_playlist_id = result.settings.next_playlist_id.max(id + 1);
        if let Some(cover_hash) = cover_hash {
            result.cover_hashes.push((id, cover_hash));
        }
    }
    Ok(())
}

pub(crate) const PLAYLIST_COLORS: &[(&str, u32)] = &[
    ("violet", 0x8b5cf6),
    ("emerald", 0x10b981),
    ("sky", 0x0ea5e9),
    ("amber", 0xf59e0b),
    ("rose", 0xf43f5e),
    ("purple", 0xa855f7),
    ("pink", 0xec4899),
    ("teal", 0x14b8a6),
    ("orange", 0xf97316),
    ("lime", 0x84cc16),
    ("indigo", 0x6366f1),
    ("cyan", 0x06b6d4),
    ("red", 0xef4444),
    ("blue", 0x3b82f6),
    ("fuchsia", 0xd946ef),
    ("yellow", 0xeab308),
];

fn playlist_color(id: &str) -> Option<u32> {
    PLAYLIST_COLORS
        .iter()
        .find_map(|(name, colour)| (*name == id).then_some(*colour))
}

async fn read_history(
    db: &mut SqliteConnection,
    paths: &BTreeMap<i64, PathBuf>,
) -> Result<History> {
    let (path, title, artist) = if has_column(db, "play_event", "snapshot_path").await? {
        (
            "event.snapshot_path",
            "event.snapshot_title",
            "event.snapshot_artist",
        )
    } else {
        ("NULL", "NULL", "NULL")
    };
    let credits = if has_column(db, "track_artist", "position").await? {
        "(SELECT GROUP_CONCAT(name, ', ') FROM (
            SELECT credit.name FROM track_artist
            JOIN artist AS credit ON credit.id = track_artist.artist_id
            WHERE track_artist.track_id = track.id ORDER BY track_artist.position
        ))"
    } else {
        "NULL"
    };
    let detail = history_db::DETAIL_PREFIX;
    let query = format!(
        "SELECT event.track_id, event.played_at, {path}, track.file_path,
                COALESCE(CASE WHEN detail.value IS NOT NULL THEN {title} END,
                         track.title, {title}, ''),
                COALESCE(CASE WHEN detail.value IS NOT NULL THEN {artist} END,
                         {credits}, artist.name, {artist}, ''),
                COALESCE(album.title, ''),
                COALESCE(track.duration_ms, event.listened_ms),
                event.listened_ms, event.completed, event.skipped, detail.value
         FROM play_event AS event
         LEFT JOIN track ON track.id = event.track_id
         LEFT JOIN artist ON artist.id = track.primary_artist
         LEFT JOIN album ON album.id = track.album_id
         LEFT JOIN profile_setting AS detail
              ON detail.key = '{detail}' || event.id || '.' || event.played_at
         ORDER BY event.played_at, event.id"
    );
    let mut history = History::default();
    for (
        track,
        ts,
        fallback,
        file_path,
        title,
        artist,
        album,
        duration,
        listened,
        completed,
        skipped,
        detail,
    ) in sqlx::query_as::<
        _,
        (
            Option<i64>,
            i64,
            Option<String>,
            Option<String>,
            String,
            String,
            String,
            i64,
            i64,
            bool,
            bool,
            Option<String>,
        ),
    >(AssertSqlSafe(query)) // Interpolated expressions are project-owned constants.
    .fetch_all(db)
    .await?
    {
        let path = track
            .and_then(|id| paths.get(&id).cloned())
            .or_else(|| file_path.as_deref().and_then(local_path))
            .or_else(|| fallback.as_deref().and_then(local_path))
            .unwrap_or_default();
        let (album, duration, listened_ms) = if let Some(detail) = detail {
            let detail: history_db::Detail =
                serde_json::from_str(&detail).context("Invalid listening history snapshot")?;
            (detail.album, detail.duration, detail.listened_ms)
        } else {
            (
                album,
                duration.max(0) as u64,
                u64::try_from(listened).ok().filter(|&value| value > 0),
            )
        };
        history.events.push(Play {
            path,
            ts,
            title,
            artist,
            album,
            duration,
            listened_ms,
            completed,
            skipped,
        });
    }
    Ok(history)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::{write::SimpleFileOptions, ZipWriter};

    const INITIAL: &str = include_str!("../../../migrations/profile/20260411120000_initial.sql");
    const COVER_HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn fixture_db(directory: &Path, additions: &str) -> Result<PathBuf> {
        let path = directory.join("fixture.db");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(async {
            let mut db = SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(true)
                .connect()
                .await?;
            sqlx::raw_sql(INITIAL).execute(&mut db).await?;
            sqlx::raw_sql(
                "INSERT INTO library (id, name, created_at, updated_at)
                 VALUES (1, 'Music', 1, 1), (2, 'Other library', 1, 1);
                 INSERT INTO library_folder (id, library_id, path) VALUES (1, 1, 'D:/Music');
                 INSERT INTO album (id, title, canonical_title) VALUES (1, 'The Album', 'the album');
                 INSERT INTO artist (id, name, canonical_name) VALUES (1, 'The Artist', 'the artist');
                 INSERT INTO track (
                    id, library_id, file_path, file_hash, file_size, file_modified,
                    title, primary_artist, album_id, duration_ms, added_at
                 ) VALUES
                    (1, 1, 'D:/Music/First.mp3', 'hash1', 0, 0, 'First', 1, 1, 100000, 1),
                    (2, 2, 'D:/Music/First.mp3', 'hash1', 0, 0, 'First', 1, 1, 100000, 2),
                    (3, 1, 'wfnet://server/Remote.mp3', 'hash3', 0, 0, 'Remote', 1, 1, 5000, 3);
                 INSERT INTO playlist (id, name, description, color_id, icon_id, is_smart, created_at, updated_at)
                 VALUES (5, 'Regular', 'My mix', 'rose', 'mic', 0, 1, 1),
                    (8, 'Smart', NULL, 'sky', 'music', 1, 1, 1);
                 INSERT INTO playlist_track (playlist_id, track_id, position, added_at) VALUES
                    (5, 1, 0, 1), (5, 2, 2, 2), (5, 3, 3, 3);
                 INSERT INTO play_event (id, track_id, played_at, listened_ms) VALUES
                    (1, 2, 2000, 6000), (2, 3, 1000, 500);
                 INSERT INTO liked_track (track_id, liked_at) VALUES (1, 10), (2, 20), (3, 30);
                 INSERT INTO profile_setting (key, value, value_type, updated_at)
                 VALUES ('lyrics.localization_mode', 'translation', 'string', 0);",
            )
            .execute(&mut db)
            .await?;
            sqlx::raw_sql(AssertSqlSafe(additions)).execute(&mut db).await?;
            db.close().await
        })?;
        Ok(path)
    }

    fn fixture_archive(
        directory: &Path,
        db: Option<&Path>,
        version: u32,
        with_images: bool,
    ) -> Result<PathBuf> {
        let path = directory.join(format!("fixture-{version}.waveflow"));
        let mut writer = ZipWriter::new(File::create(&path)?);
        let options = SimpleFileOptions::default();
        writer.start_file("manifest.json", options)?;
        writer.write_all(&serde_json::to_vec(&serde_json::json!({
            "archive_version": version,
            "app_version": "2.4.0",
            "profile_name": "Test Profile",
            "source_profile_id": 7,
            "exported_at": "2026-12-11T12:00:00Z",
        }))?)?;
        if let Some(database) = db {
            writer.start_file(DATABASE_ENTRY, options)?;
            io::copy(&mut File::open(database)?, &mut writer)?;
        }
        writer.start_file("../foreign-file.txt", options)?;
        writer.write_all(b"ignore this path")?;
        if with_images {
            let image = image::DynamicImage::new_rgb8(4, 4);
            let mut png = io::Cursor::new(Vec::new());
            image.write_to(&mut png, image::ImageFormat::Png)?;
            writer.start_file("avatar.png", options)?;
            writer.write_all(png.get_ref())?;
            let mut jpg = io::Cursor::new(Vec::new());
            image.write_to(&mut jpg, image::ImageFormat::Jpeg)?;
            writer.start_file(format!("metadata_artwork/{COVER_HASH}.jpg"), options)?;
            writer.write_all(jpg.get_ref())?;
        }
        writer.finish()?;
        Ok(path)
    }

    #[test]
    fn legacy_archive_preserves_history_and_order_on_a_read_only_copy() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let db = fixture_db(directory.path(), "")?;
        let path = fixture_archive(directory.path(), Some(&db), 1, false)?;
        let original = std::fs::read(&path)?;
        let import = read(&path)?;
        let isolated = import.database_path();
        assert_ne!(isolated, db);
        assert_eq!(std::fs::read(&isolated)?, std::fs::read(&db)?);
        assert_eq!(std::fs::read(&path)?, original);
        assert!(!isolated.with_file_name("foreign-file.txt").exists());
        assert!(!directory.path().join("foreign-file.txt").exists());
        assert_eq!(import.name, "Test Profile");
        assert_eq!(import.settings.folders, [PathBuf::from("D:/Music")]);
        assert_eq!(
            import.settings.lyrics_localization,
            LyricsLocalization::Translation
        );
        assert_eq!(import.track_count, 3);
        assert_eq!(import.tracks_without_path, 1);
        assert_eq!(import.settings.liked, [PathBuf::from("D:/Music/First.mp3")]);
        assert_eq!(import.settings.playlists[0].id, 5);
        assert_eq!(import.settings.playlists[0].look.icon, "microphone");
        assert_eq!(import.settings.playlists[0].look.color, Some(0xf43f5e));
        assert_eq!(
            import.settings.playlists[0].tracks,
            [
                PathBuf::from("D:/Music/First.mp3"),
                PathBuf::from("D:/Music/First.mp3")
            ]
        );
        assert_eq!(import.smart_playlists, 1);
        assert!(import.settings.ratings.is_empty());
        assert_eq!(import.history.events[0].title, "Remote");
        assert_eq!(import.history.events[1].album, "The Album");
        assert_eq!(import.history.events[1].duration, 100000);
        drop(import);
        assert!(!isolated.exists());
        Ok(())
    }

    #[test]
    fn modern_archive_reads_custom_images_and_path_metadata() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let additions = format!(
            "ALTER TABLE track ADD COLUMN rating INTEGER;
             UPDATE track SET rating = 204 WHERE id = 1;
             ALTER TABLE playlist ADD COLUMN cover_hash TEXT;
             ALTER TABLE playlist ADD COLUMN cover_is_auto INTEGER NOT NULL DEFAULT 1;
             UPDATE playlist SET cover_hash = '{COVER_HASH}', cover_is_auto = 0 WHERE id = 5;
             CREATE TABLE playlist_placeholder (
                id INTEGER PRIMARY KEY, playlist_id INTEGER, locator TEXT, position INTEGER, ordinal INTEGER
             );
             INSERT INTO playlist_placeholder VALUES (1, 5, 'D:/Music/Unscanned.mp3', 2, 0);
             ALTER TABLE play_event ADD COLUMN snapshot_path TEXT;
             ALTER TABLE play_event ADD COLUMN snapshot_title TEXT;
             ALTER TABLE play_event ADD COLUMN snapshot_artist TEXT;
             UPDATE play_event SET snapshot_path = 'D:/Music/Removed.mp3' WHERE id = 2;
             CREATE TABLE mood_override (mood TEXT, track_id INTEGER, kind TEXT, added_at INTEGER);
             INSERT INTO mood_override VALUES ('focus', 1, 'include', 1), ('sleep', 1, 'exclude', 2);
             INSERT INTO lyrics (track_id, content, format, source, fetched_at)
             VALUES (1, 'My manual lyrics', 'plain', 'manual', 1);"
        );
        let db = fixture_db(directory.path(), &additions)?;
        let path = fixture_archive(directory.path(), Some(&db), 1, true)?;
        let import = read(&path)?;
        let track = PathBuf::from("D:/Music/First.mp3");
        assert_eq!(import.settings.ratings.get(&track), Some(&4));
        assert_eq!(import.settings.moods[&track], ["Focused"]);
        assert_eq!(import.settings.lyrics_overrides[&track], "My manual lyrics");
        assert_eq!(
            import.settings.playlists[0].tracks,
            [
                track.clone(),
                PathBuf::from("D:/Music/Unscanned.mp3"),
                track,
            ]
        );
        assert_eq!(
            import.history.events[0].path,
            PathBuf::from("D:/Music/Removed.mp3")
        );
        assert!(import.avatar.unwrap().starts_with(b"\x89PNG"));
        assert_eq!(import.covers[0].playlist_id, 5);
        assert!(import.covers[0].png.starts_with(b"\x89PNG"));
        Ok(())
    }

    #[test]
    fn invalid_archives_are_refused() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = fixture_archive(directory.path(), None, 2, false)?;
        assert!(read(&path).err().unwrap().to_string().contains("version 2"));
        let path = fixture_archive(directory.path(), None, 1, false)?;
        assert!(read(&path)
            .err()
            .unwrap()
            .to_string()
            .contains("missing data.db"));
        assert!(local_path("D:Music/file.mp3").is_none());
        assert!(local_path(r"D:\Music\..\file.mp3").is_none());
        assert!(local_path(r"\\host\Music\file.mp3").is_none());
        assert_eq!(
            local_path(r"D:\Music\file.mp3"),
            Some(PathBuf::from("D:/Music/file.mp3"))
        );
        Ok(())
    }

    #[test]
    fn validates_recorded_migrations_without_rewriting_checksums() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let migration = PROFILE_MIGRATOR.iter().next().unwrap();
        let crlf_checksum = Sha384::digest(
            migration
                .sql
                .as_str()
                .replace("\r\n", "\n")
                .replace('\n', "\r\n"),
        );
        let hex: String = crlf_checksum
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let table = "CREATE TABLE _sqlx_migrations (version INTEGER PRIMARY KEY, success INTEGER, checksum BLOB);";
        let db = fixture_db(
            directory.path(),
            &format!(
                "{table} INSERT INTO _sqlx_migrations VALUES ({}, 1, x'{hex}');",
                migration.version,
            ),
        )?;
        let path = fixture_archive(directory.path(), Some(&db), 1, false)?;
        let accepted = read(&path)?;
        assert_eq!(
            std::fs::read(accepted.database_path())?,
            std::fs::read(&db)?
        );

        for (version, checksum, expected) in [
            (migration.version, "1234", "different checksum"),
            (migration.version + 1, "1234", "is unknown"),
        ] {
            std::fs::remove_file(&db)?;
            fixture_db(
                directory.path(),
                &format!(
                    "{table} INSERT INTO _sqlx_migrations VALUES ({version}, 1, x'{checksum}');"
                ),
            )?;
            let path = fixture_archive(directory.path(), Some(&db), 1, false)?;
            assert!(format!("{:#}", read(&path).err().unwrap()).contains(expected));
        }
        Ok(())
    }
}
