// Re-export `canonical_name` so existing call sites
// (`crate::commands::scan::canonical_name` in `commands/radio.rs` and
// `commands/similar.rs`) keep resolving after the helper moved to
// `waveflow_core::scanner` in step 6.d.
pub use waveflow_core::scanner::canonical_name;

mod artist_images;
mod extract;
mod folder;
mod legacy_text;
mod moved;
mod progress;
mod short_files;
mod walk;

pub use artist_images::*;
pub(crate) use extract::read_duration_ms;
pub(crate) use extract::read_file_rating;
use extract::*;
pub use folder::*;
pub use progress::*;
pub(crate) use short_files::{Held, MinDuration};
use walk::*;

#[cfg(test)]
mod walk_tests;

#[cfg(test)]
mod counter_tests;

#[cfg(test)]
mod rating_tests;

#[cfg(test)]
mod reliability_tests;

#[cfg(test)]
mod lock_turn_tests;

#[cfg(test)]
mod smart_playlist_tests;

#[cfg(test)]
mod short_files_tests;
