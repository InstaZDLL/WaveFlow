//! Put a track on its music video, as the immersive view does to follow
//! the lyrics on a clip (`analysis::align`), and say how long it took.
//!
//! ```text
//! cargo run --release --manifest-path src-tauri/Cargo.toml -p waveflow-core \
//!     --example clip_align -- <track> <clip>
//! ```
//!
//! Prints the mapping (`song = (clip − offset) × speed`), its score, margin
//! and coverage, whether it is trusted, and where a few moments of the song
//! fall in the clip — to check by ear against the video.

use std::ffi::OsString;
use std::path::Path;
use std::time::Instant;

use waveflow_core::analysis::align::{align, features_file, AlignError, Features, Source};

fn main() {
    // As the system gives them: a file name need not be UTF-8.
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let [track, clip] = args.as_slice() else {
        eprintln!("usage: clip_align <track> <clip>");
        std::process::exit(2);
    };
    let started = Instant::now();
    let song = read_or_exit("track", Path::new(track), Source::Track);
    let decoded_track = started.elapsed();
    let video = read_or_exit("clip", Path::new(clip), Source::Clip);
    let decoded_clip = started.elapsed();
    let found = align(&song, &video);
    let total = started.elapsed();
    println!(
        "track {:.1} s, clip {:.1} s; decode {:.2} s + {:.2} s, match {:.2} s",
        song.secs(),
        video.secs(),
        decoded_track.as_secs_f64(),
        (decoded_clip - decoded_track).as_secs_f64(),
        (total - decoded_clip).as_secs_f64(),
    );
    match found {
        None => println!("no alignment: a file under ten seconds, or no sound to match"),
        Some(a) => {
            println!(
                "offset {:.3} s, speed {:.5}, score {:.3}, margin {:.3}, coverage {:.2}, confident {}",
                a.offset_secs, a.speed, a.score, a.margin, a.coverage, a.confident
            );
            for at in [0.0, 30.0, 60.0, 120.0] {
                if at < song.secs() {
                    println!(
                        "  song {at:>5.1} s -> clip {:.2} s",
                        at / a.speed + a.offset_secs
                    );
                }
            }
        }
    }
    // Each 30-second part of the song on its own: a clip that plays the song
    // in pieces gives each piece an offset of its own.
    if std::env::var_os("CLIP_ALIGN_PARTS").is_some() {
        let mut start = 0.0;
        while start + 15.0 < song.secs() {
            let part = song.excerpt(start, 30.0);
            // The part keeps its place in the song: the offset is the
            // song's, and the part starts at `start / speed + offset`.
            if let Some(a) = align(&part, &video) {
                println!(
                    "  part {start:>5.1} s at clip {:>6.2} s: offset {:.3} s, score {:.3}, margin {:.3}",
                    start / a.speed + a.offset_secs,
                    a.offset_secs,
                    a.score,
                    a.margin
                );
            }
            start += 15.0;
        }
    }
}

/// The file's features, or a line on stderr naming the file and why it
/// could not be read, and exit status 1.
fn read_or_exit(what: &str, path: &Path, source: Source) -> Features {
    match features_file(path, source, || true) {
        Ok(features) => features,
        Err(err) => {
            let why = match err {
                AlignError::Failed(message) => message,
                AlignError::Cancelled => "stopped".to_owned(),
            };
            eprintln!("cannot read the {what} {}: {why}", path.display());
            std::process::exit(1);
        }
    }
}
