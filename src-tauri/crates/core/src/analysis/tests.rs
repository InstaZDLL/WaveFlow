use std::path::Path;

use super::*;

#[test]
fn a_dsd_file_is_told_by_its_extension_whatever_its_case() {
    for path in [
        "a.dsf",
        "b.DSF",
        "c.dff",
        "/music/Erhu/01. Idyllic Tune.Dff",
    ] {
        assert!(is_dsd_path(Path::new(path)), "{path}");
    }
    for path in ["a.flac", "dsf", "a.dsf.flac", "a.wav", "no-extension"] {
        assert!(!is_dsd_path(Path::new(path)), "{path}");
    }
}

/// Refused before the file is opened, so neither a missing file nor
/// symphonia's probe stands in for the reason.
#[test]
fn a_dsd_file_is_refused_before_the_probe() {
    let missing = Path::new("/nowhere/at/all/track.dsf");
    assert_eq!(
        analyze_file(missing).err().as_deref(),
        Some(DSD_NOT_ANALYSED)
    );
    let Err(err) = spectrogram_file(missing, 64, |_| None, |_, _| true) else {
        panic!("a DSD file has no spectrogram");
    };
    assert!(
        matches!(err, SpectrogramError::Failed(ref why) if why == DSD_NOT_ANALYSED),
        "{err:?}"
    );
}

#[tokio::test]
async fn the_dsd_condition_matches_what_the_path_test_names() {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;

    let opts = SqliteConnectOptions::from_str(":memory:")
        .unwrap()
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .unwrap();
    sqlx::migrate!("../../migrations/profile")
        .run(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO library (id, name, created_at, updated_at) VALUES (1, 'L', 0, 0)")
        .execute(&pool)
        .await
        .unwrap();

    let paths = [
        r"E:\Music\Erhu\01. Idyllic Tune DSD 64 - 5ch.dsf",
        "/music/b.DSF",
        "/music/c.dff",
        "/music/d.flac",
        "/music/dsf/e.mp3",
        "/music/f.dsf.flac",
    ];
    for (id, path) in paths.iter().enumerate() {
        sqlx::query(
            "INSERT INTO track
                (id, library_id, file_path, file_hash, file_size, file_modified,
                 title, duration_ms, added_at)
             VALUES (?, 1, ?, 'h', 0, 0, 'T', 1000, 0)",
        )
        .bind(id as i64 + 1)
        .bind(*path)
        .execute(&pool)
        .await
        .unwrap();
    }

    let sql = concat!(
        "SELECT t.file_path FROM track t WHERE ",
        crate::dsd_track_sql!(),
        " ORDER BY t.id"
    );
    let matched: Vec<String> = sqlx::query_scalar(sql).fetch_all(&pool).await.unwrap();
    let expected: Vec<String> = paths
        .iter()
        .filter(|path| is_dsd_path(Path::new(path)))
        .map(|path| path.to_string())
        .collect();
    assert_eq!(matched, expected);
    assert_eq!(matched.len(), 3);
}
