//! The order a local playlist leaves the app in.
//!
//! A playlist page can show its tracks under a sort (by file name, by
//! artist…) which `playlist_track.position` knows nothing about, and what the
//! user copies or exports is what they see. The sort itself lives in the
//! interface (`src/lib/playlistOrder.ts`): its collation is the webview's, and
//! a second one written here would disagree with it on accents, digits and
//! ties. So the interface sends the order it shows, and this checks it against
//! the playlist as it is when it is written.

use std::collections::HashMap;

use crate::error::{AppError, AppResult, ShownKind};

/// What [`in_shown_order`] needs to know of a playlist's row.
pub trait Entry {
    fn track_id(&self) -> i64;
    /// `false` for a track whose file is gone, which no page lists.
    fn available(&self) -> bool;
}

/// `rows`, a whole local playlist in its stored order, in the `shown` one.
/// `None` is "Custom order", the stored one.
///
/// A track the page does not list, its file being gone, comes after the
/// others. Anything else that differs means the playlist changed since
/// `shown` was read: `PlaylistChanged`, rather than a copy that lacks what was
/// just added or names what was just removed.
pub fn in_shown_order<T: Entry>(mut rows: Vec<T>, shown: Option<&[i64]>) -> AppResult<Vec<T>> {
    let Some(shown) = shown else {
        return Ok(rows);
    };
    let ranks: HashMap<i64, usize> = shown
        .iter()
        .enumerate()
        .map(|(rank, id)| (*id, rank))
        .collect();
    // A playlist holds a track once, so the counts meet only when every
    // shown track is one of the rows.
    let held = rows
        .iter()
        .filter(|row| ranks.contains_key(&row.track_id()))
        .count();
    let unlisted = rows
        .iter()
        .any(|row| row.available() && !ranks.contains_key(&row.track_id()));
    if held != shown.len() || unlisted {
        return Err(AppError::shown(
            ShownKind::PlaylistChanged,
            "the playlist changed meanwhile: nothing was written, try again",
        ));
    }
    rows.sort_by_key(|row| ranks.get(&row.track_id()).copied().unwrap_or(usize::MAX));
    Ok(rows)
}

#[cfg(test)]
mod tests;
