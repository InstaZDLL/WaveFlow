use super::*;

#[derive(Debug, PartialEq, Eq)]
struct Row(i64, bool);

impl Entry for Row {
    fn track_id(&self) -> i64 {
        self.0
    }
    fn available(&self) -> bool {
        self.1
    }
}

fn ordered(rows: &[(i64, bool)], shown: Option<&[i64]>) -> AppResult<Vec<i64>> {
    let rows = rows.iter().map(|&(id, here)| Row(id, here)).collect();
    Ok(in_shown_order(rows, shown)?
        .into_iter()
        .map(|row| row.0)
        .collect())
}

#[test]
fn a_custom_order_is_the_stored_one() {
    assert_eq!(
        ordered(&[(3, true), (1, false), (2, true)], None).unwrap(),
        [3, 1, 2]
    );
}

#[test]
fn tracks_leave_in_the_shown_order_and_those_without_a_file_after_them() {
    let rows = [(9, false), (3, true), (1, true), (4, false), (2, true)];
    assert_eq!(ordered(&rows, Some(&[1, 2, 3])).unwrap(), [1, 2, 3, 9, 4]);
    // A file gone since the order was read keeps the place it was shown in.
    assert_eq!(
        ordered(&rows, Some(&[1, 4, 2, 3])).unwrap(),
        [1, 4, 2, 3, 9]
    );
}

#[test]
fn an_order_the_playlist_has_outgrown_is_refused() {
    let rows = [(3, true), (1, true), (2, true)];
    for (stale, why) in [
        (&[1, 2][..], "a track added since"),
        (&[1, 2, 3, 4], "a track removed since"),
        (&[1, 2, 4], "one of each"),
        (&[1, 2, 2], "a track named twice"),
        (&[1, 2, 3, 3], "every track, and one twice"),
        (&[], "an order read off an empty playlist"),
    ] {
        assert!(
            matches!(
                ordered(&rows, Some(stale)),
                Err(AppError::Shown {
                    kind: ShownKind::PlaylistChanged,
                    ..
                })
            ),
            "{why}"
        );
    }
    assert!(ordered(&[], Some(&[])).unwrap().is_empty());
}
