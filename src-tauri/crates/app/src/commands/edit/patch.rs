//! The tag patch and its application to a file: the generic lofty tag,
//! the rating, and the in-place or rewritten write of `patch_file`.

use waveflow_core::scanner::split_genres;

use super::*;

/// Containers the library indexes but nothing here can tag.
///
/// lofty 0.25's `FileType` carries no DSD variant, so asking it about a
/// `.dsf` or a `.dff` fails with a generic "unknown format" — accurate,
/// but it reads as a corrupt file rather than as a format we never
/// supported writing. `.dsf` no longer needs lofty: its tag is a plain
/// ID3v2 block after the audio and [`patch_dsf`] writes it (#592).
///
/// `.dff` stays here. It carries no ID3 by convention, its metadata
/// lives in its own chunk structure, and some taggers append an ID3
/// chunk anyway — so which shape to write is a real question with no
/// obvious answer, and half an answer would be worse than a clear no.
const UNTAGGABLE_EXTENSIONS: &[&str] = &["dff"];

/// `Err` when `path` names a container this build can index but not write
/// tags into. The message is user-facing — it reaches the properties
/// dialog through `AppError::Other`.
fn reject_untaggable(
    path: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let Some(ext) = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
    else {
        return Ok(());
    };
    if UNTAGGABLE_EXTENSIONS.contains(&ext.as_str()) {
        return Err(format!(
            "{} files have no writable tag block in this build",
            ext.to_uppercase()
        )
        .into());
    }
    Ok(())
}

/// Where a set of lyrics goes in the tag.
///
/// The key is decided by the caller, which is the only place that knows
/// the format: plain text and LRC go where every player looks for
/// lyrics, TTML needs a slot that accepts arbitrary text. Expressed as
/// one choice rather than two optional strings so "both at once" cannot
/// be written down.
pub(crate) enum LyricsSlot<'a> {
    /// Both keys go and nothing replaces them.
    Cleared,
    /// `USLT` for ID3v2, `UNSYNCEDLYRICS` for Vorbis, `UnsyncedLyrics` for
    /// APEv2, `©lyr` for MP4 —
    /// what every other player reads.
    Unsynchronised(&'a str),
    /// `ItemKey::Lyrics`, the arbitrary-string slot TTML needs. Vorbis,
    /// MP4 and APEv2 only; ID3v2 has nothing equivalent.
    Arbitrary(&'a str),
}

/// One edit to a file's tags, applied through [`patch_file`].
pub(crate) enum TagPatch<'a> {
    /// The metadata fields the properties dialog exposes.
    Fields(&'a TrackEdit),
    /// A new front cover. Every other embedded image survives.
    Cover {
        bytes: &'a [u8],
        mime: &'a lofty::picture::MimeType,
    },
    /// The star rating as the raw 0-255 POPM byte, or `None` to clear
    /// it. Comes through here rather than through lofty directly so a
    /// `.dsf` gets its rating like any other container (#644).
    Rating(Option<u8>),
    /// The lyrics, under the key [`LyricsSlot`] names. Same reason: the
    /// route through `patch_file` is what gives DSD a lyrics write at
    /// all, and what keeps the non-standard comments of every other
    /// container from being dropped on the way (#644).
    Lyrics(LyricsSlot<'a>),
}

/// Apply a patch to a generic [`lofty::tag::Tag`].
///
/// The edit semantics live here, in one place, whatever the container:
/// [`patch_file`] converts each concrete tag into this shape and back.
pub(super) fn apply_patch(tag: &mut lofty::tag::Tag, patch: &TagPatch<'_>) {
    use lofty::prelude::*;
    use lofty::tag::ItemKey;

    let edit = match patch {
        TagPatch::Fields(edit) => edit,
        TagPatch::Rating(rating) => {
            // Cleared first whatever comes next, so a rating written
            // earlier — possibly by another tagger, under a different
            // email — cannot shadow the new one.
            tag.remove_key(ItemKey::Popularimeter);
            if let Some(r) = rating {
                // What still comes through here is a native list beside
                // an ID3v2 chunk (WAV, AIFF), which has no room for the
                // value and takes the clear above; the frame there is the
                // copy that counts.
                //
                // Vorbis comments and MP4 do not: lofty's merge only takes
                // `<provider>|<stars>|<counter>` under this key and skips
                // anything else without a word, so they are written on the
                // concrete tag by [`apply_rating_vorbis`] and
                // [`apply_rating_ilst`].
                //
                // APEv2 does not come through here either: lofty's key
                // table for it has no entry for a rating, so the item
                // would be dropped on the way to the file. That is
                // [`apply_rating_ape`].
                //
                // Nor does ID3v2. lofty's
                // generic tag carries a rating as a **whole star**
                // (`<provider>|<stars>|<counter>`), so a value on this
                // 0-255 scale either fails to convert — which is
                // silent, the frame simply never reaches the file — or
                // is rounded to a star and re-encoded on the provider's
                // own scale. Neither is the byte the user set, so that
                // container is written as the POPM frame it is, by
                // [`apply_rating_id3v2`].
                tag.insert_text(ItemKey::Popularimeter, rating_as_percent(*r));
            }
            return;
        }
        TagPatch::Lyrics(slot) => {
            // Both keys go before either is written. Switching format
            // (LRC → TTML, say) moves the lyrics from one key to the
            // other, and the reader checks `UnsyncLyrics` first — left
            // in place, the old content would shadow the new.
            // ID3v2 has no arbitrary-string lyrics slot — lofty says so
            // outright — so an `Arbitrary` write there would be dropped
            // on the way to the file, and the clear above would have
            // spent the file's lyrics to make room for it.
            // `write_lyrics_to_file` refuses TTML on those containers
            // before this is called; this is the same answer the `id3`
            // applier gives, so the two cannot disagree about it.
            if matches!(
                (slot, tag.tag_type()),
                (LyricsSlot::Arbitrary(_), lofty::tag::TagType::Id3v2)
            ) {
                return;
            }
            tag.remove_key(ItemKey::UnsyncLyrics);
            tag.remove_key(ItemKey::Lyrics);
            match slot {
                LyricsSlot::Cleared => {}
                LyricsSlot::Unsynchronised(text) => {
                    tag.insert_text(ItemKey::UnsyncLyrics, (*text).to_string());
                }
                LyricsSlot::Arbitrary(text) => {
                    tag.insert_text(ItemKey::Lyrics, (*text).to_string());
                }
            }
            return;
        }
        TagPatch::Cover { bytes, mime } => {
            use lofty::picture::{Picture, PictureType};
            // Replace the cover, not the artwork. A release with a
            // booklet, a back cover or an artist shot carries several
            // pictures, and clearing the list to make room for one of
            // them threw the rest away — nothing brings them back.
            //
            // `Other` goes with `CoverFront` because taggers that don't
            // set a type write the cover there; keeping it would leave
            // the previous cover in the file next to the new one.
            let mut i = 0;
            while i < tag.pictures().len() {
                match tag.pictures()[i].pic_type() {
                    PictureType::CoverFront | PictureType::Other => {
                        tag.remove_picture(i);
                    }
                    _ => i += 1,
                }
            }
            tag.push_picture(
                Picture::unchecked(bytes.to_vec())
                    .pic_type(PictureType::CoverFront)
                    .mime_type((*mime).clone())
                    .build(),
            );
            return;
        }
    };

    if let Some(t) = edit.title.as_ref() {
        if t.trim().is_empty() {
            tag.remove_title();
        } else {
            tag.set_title(t.trim().to_string());
        }
    }
    if let Some(a) = edit.artist.as_ref() {
        // `ARTISTS` goes with it: it outranks `ARTIST` at the next scan
        // (`scanner::artist_credit`), so left in place it would bring back
        // the names this edit replaced.
        tag.remove_key(ItemKey::TrackArtists);
        if a.trim().is_empty() {
            tag.remove_artist();
        } else {
            // Multi-artist files store the comma-joined string in the
            // tag — the DB-side split is what materialises the many-
            // to-many. Keeping the raw string in the file is also what
            // the scanner reads back, so this round-trips cleanly.
            tag.set_artist(a.trim().to_string());
        }
    }
    if let Some(al) = edit.album.as_ref() {
        if al.trim().is_empty() {
            tag.remove_album();
        } else {
            tag.set_album(al.trim().to_string());
        }
    }
    if let Some(y) = edit.year {
        // The year rides on the *date* item (`TDRC` / `DATE` / `©day` /
        // `ICRD`), which is what the scanner reads back through
        // `Accessor::date`. `ItemKey::Year` has no ID3v2 mapping at all,
        // so writing it there dropped the value on the way to the file
        // and left the database claiming a year no player could see.
        if y <= 0 {
            tag.remove_date();
            // Legacy files may still carry a bare `YEAR` next to the
            // date; clearing one without the other leaves the value
            // visible to every other player.
            tag.remove_key(ItemKey::Year);
        } else if let Ok(year) = u16::try_from(y) {
            match tag.date() {
                // The dialog sends the year on every save, so a save
                // that changed only the title must not truncate a full
                // release date to its year.
                Some(existing) if existing.year == year => {}
                _ => tag.set_date(lofty::tag::items::Timestamp {
                    year,
                    ..Default::default()
                }),
            }
        }
        // A year `u16` cannot hold never reaches here — `validate_edit`
        // refuses the whole edit first, because clamping it would write
        // one value to the file and another to the row.
    }
    if let Some(n) = edit.track_number {
        if n > 0 {
            tag.set_track(n as u32);
        } else {
            tag.remove_track();
        }
    }
    if let Some(n) = edit.disc_number {
        if n > 0 {
            tag.set_disk(n as u32);
        } else {
            tag.remove_disk();
        }
    }
    if let Some(g) = edit.genre.as_ref() {
        // One item per genre, never `set_genre`, which keeps one. Merged
        // into the concrete tag they become a multi-value TCON, repeated
        // Vorbis GENRE comments or several MP4 `©gen`: the forms the
        // scanner reads back as separate genres.
        tag.remove_genre();
        for name in split_genres([g.as_str()]) {
            tag.push(lofty::tag::TagItem::new(
                ItemKey::Genre,
                lofty::tag::ItemValue::Text(name),
            ));
        }
    }
    // Removed first in both cases, so a second value another tagger left
    // under the same key cannot outlive the one the user replaced.
    if let Some(aa) = edit.album_artist.as_ref() {
        tag.remove_key(ItemKey::AlbumArtist);
        match edit.album_artist_values.as_deref() {
            // An undo putting back several values (#1082): one item each,
            // the first first, which is the one the scanner groups by, and
            // each as the file held it, untrimmed: what was there goes back.
            Some(values) if values.len() > 1 => {
                for value in values {
                    tag.push(lofty::tag::TagItem::new(
                        ItemKey::AlbumArtist,
                        lofty::tag::ItemValue::Text(value.clone()),
                    ));
                }
            }
            _ => {
                if !aa.trim().is_empty() {
                    tag.insert_text(ItemKey::AlbumArtist, aa.trim().to_string());
                }
            }
        }
    }
    if let Some(c) = edit.composer.as_ref() {
        tag.remove_key(ItemKey::Composer);
        if !c.trim().is_empty() {
            tag.insert_text(ItemKey::Composer, c.trim().to_string());
        }
    }
    // The totals ride on the same frames as their numbers in ID3v2
    // (`TRCK` "4/12") and MP4 (`trkn`): lofty keeps the pair together
    // when it merges the generic tag back, so a number edited alone
    // keeps the total, and the reverse.
    if let Some(n) = edit.track_total {
        if n > 0 {
            tag.set_track_total(n as u32);
        } else {
            tag.remove_track_total();
        }
    }
    if let Some(n) = edit.disc_total {
        if n > 0 {
            tag.set_disk_total(n as u32);
        } else {
            tag.remove_disk_total();
        }
    }
    apply_musicbrainz(tag, &edit.musicbrainz);
}

/// Write the rating into an ID3v2 tag as the frame it is.
///
/// The star rating is a **0-255 POPM byte**, in half-star steps, and
/// lofty's generic tag cannot carry one: since 0.25 it converts a POPM
/// into `<provider>|<stars>|<counter>` and back through a whole-star
/// `StarRating`, so a raw byte put into the generic tag is dropped on
/// the way back to the file — measured: the frame count is zero, and
/// nothing says so. That is why this is applied to the concrete tag,
/// beside the reasons the rest of `patch_file` already exists for.
///
/// Removing by frame id takes every POPM the file holds. They are keyed
/// by email, so a file can carry several — one per tagger — and a
/// reader takes the first. Leaving the others would let a rating the
/// user replaced go on being the one another player shows.
pub(super) fn apply_rating_id3v2(tag: &mut lofty::id3::v2::Id3v2Tag, rating: Option<u8>) {
    use lofty::id3::v2::{Frame, FrameId, PopularimeterFrame};

    let popm = FrameId::Valid(std::borrow::Cow::Borrowed("POPM"));
    // Consumed, not dropped: `remove` hands back a lazy iterator over
    // what it takes, so ignoring it removes nothing at all.
    tag.remove(&popm).for_each(drop);
    if let Some(rating) = rating {
        // An empty email is the anonymous user the spec allows, and
        // what every reader checked accepts. The counter stays 0 — we
        // do not track plays here.
        tag.insert(Frame::Popularimeter(PopularimeterFrame::new("", rating, 0)));
    }
}

/// A rating on the 0-100 scale the text containers keep it on, which the
/// scanner's `rating_from_number` reads back to the same byte, for every
/// value the star widget produces.
///
/// Never below 6. The command takes any byte, and one under half a star
/// would otherwise land on 0, which reads as no rating, or on 1 to 5, which
/// read as stars: 13 would come back as five of them.
fn rating_as_percent(rating: u8) -> String {
    ((rating as u16) * 100 / 255).max(6).to_string()
}

/// Is this Vorbis comment a rating? `RATING`, or the `RATING:<email>` form.
fn is_vorbis_rating(key: &str) -> bool {
    key.eq_ignore_ascii_case("RATING")
        || key
            .get(..7)
            .is_some_and(|head| head.eq_ignore_ascii_case("RATING:"))
}

/// Take every rating out of the comments. See [`apply_rating_id3v2`] for why
/// all of them go; here the second form is `RATING:<email>`.
fn take_ratings_vorbis(tag: &mut lofty::ogg::tag::VorbisComments) -> Vec<(String, String)> {
    let keys: Vec<String> = tag
        .items()
        .filter(|(key, _)| is_vorbis_rating(key))
        .map(|(key, _)| key.to_string())
        .collect();
    let mut taken = Vec::new();
    for key in keys {
        for value in tag.remove(&key).collect::<Vec<_>>() {
            taken.push((key.clone(), value));
        }
    }
    taken
}

/// `RATING=<0-100>`, on the concrete tag: the generic one would lose it.
pub(super) fn apply_rating_vorbis(tag: &mut lofty::ogg::tag::VorbisComments, rating: Option<u8>) {
    take_ratings_vorbis(tag);
    if let Some(rating) = rating {
        tag.push("RATING".to_string(), rating_as_percent(rating));
    }
}

/// Take every rating out of the atoms, `rate` included.
fn take_ratings_ilst(tag: &mut lofty::mp4::Ilst) -> Vec<lofty::mp4::Atom<'static>> {
    use waveflow_core::scanner::extra_tags::is_ilst_rating;
    let taken: Vec<_> = (&*tag)
        .into_iter()
        .filter(|atom| is_ilst_rating(atom))
        .cloned()
        .collect();
    tag.retain(|atom| !is_ilst_rating(atom));
    taken
}

/// The freeform `RATING` atom, on the 0-100 scale of the Vorbis containers.
/// Whatever rating atoms the file held go first, `rate` among them, so that
/// a cleared rating does not come back from the one left behind.
pub(super) fn apply_rating_ilst(tag: &mut lofty::mp4::Ilst, rating: Option<u8>) {
    use lofty::mp4::{Atom, AtomData, AtomIdent};
    use waveflow_core::scanner::extra_tags::{ILST_RATING_MEAN, ILST_RATING_NAME};

    take_ratings_ilst(tag);
    if let Some(rating) = rating {
        tag.insert(Atom::new(
            AtomIdent::Freeform {
                mean: ILST_RATING_MEAN.into(),
                name: ILST_RATING_NAME.into(),
            },
            AtomData::UTF8(rating_as_percent(rating)),
        ));
    }
}

/// Apply `patch` to the file at `path`, keeping every field the generic
/// [`lofty::tag::Tag`] shape cannot model.
///
/// `lofty::read_from_path` hands back a `TaggedFile`, whose tags are
/// generic `Tag`s produced by *splitting* each concrete tag: what has an
/// `ItemKey` mapping goes into the `Tag`, the rest stays behind in a
/// remainder. What happens to that remainder is not uniform, and that is
/// the whole reason this function exists:
///
/// * `Id3v2Tag` stashes it in the `Tag`'s companion slot, so a `TXXX`
///   lofty doesn't model survives a save.
/// * `VorbisComments` has no such slot — `From<VorbisComments> for Tag`
///   is `split_tag().1` and throws the remainder away. Every
///   non-standard comment on a FLAC / Ogg / Opus / Speex file therefore
///   disappeared the first time the user pressed Save: our own
///   `SYNCEDLYRICS` (written by `commands::lyrics`), `REPLAYGAIN_*`
///   values another tagger left, anything a different player stores.
///
/// Reading the concrete file, splitting it here and merging the
/// remainder back covers both cases the same way, so the guarantee no
/// longer depends on which container the user happens to own.
///
/// A file's first ID3v2 tag begins with what its other tag says, as do a first
/// Vorbis comment and a first APEv2 tag. A reader takes the ID3v2 tag of an MP3,
/// an AAC, a WAV or an AIFF before any other: made from nothing in a WAV that
/// only has its `INFO` list, it held the new cover alone and hid the title,
/// the artist and the album from the next scan, though they were still in
/// the file.
///
/// Only the containers the scanner indexes are handled; anything else is
/// refused rather than written through a path we haven't checked.
pub(crate) fn patch_file(
    path: &std::path::Path,
    patch: &TagPatch<'_>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use lofty::config::{ParseOptions, WriteOptions};
    use lofty::file::{AudioFile, FileType};
    use lofty::prelude::*;
    use lofty::probe::Probe;

    reject_untaggable(path)?;

    // DSF before the probe: lofty has no FileType for it, so asking it
    // to guess would fail with "unrecognised container" on a file we
    // can in fact write (#592).
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("dsf"))
    {
        return patch_dsf(path, patch);
    }

    // Every read below parses the tag, some of them inside the rewrite.
    waveflow_core::tagio::chapter_nesting::check_file(path)?;

    let file_type = Probe::open(path)?
        .guess_file_type()?
        .file_type()
        .ok_or("unrecognised audio container")?;

    // Round-trip one tag slot: take it out of the file, split it into a
    // generic tag plus the frames lofty can't model, apply the patch to
    // the generic half, then merge the two back together. An absent slot
    // starts from an empty tag, which is what gives a never-tagged file
    // its first tag.
    macro_rules! patch_slot {
        ($file:expr, $take:ident, $set:ident) => {{
            let (remainder, mut generic) = $file.$take().unwrap_or_default().split_tag();
            apply_patch(&mut generic, patch);
            $file.$set(remainder.merge_tag(generic));
        }};
    }

    // The ID3v2 slot, which takes one payload off the generic path: a
    // rating is written as the POPM frame it is, because lofty's
    // generic tag cannot carry the byte. Everything else is the round
    // trip above.
    //
    // `$other` are the tags a reader falls back on without it, in its order:
    // the first the file has is the one the library shows.
    macro_rules! patch_id3v2_slot {
        ($file:expr, [$($other:ident),+]) => {{
            let mut tag = match $file.remove_id3v2() {
                Some(tag) => tag,
                None => first_id3v2_from([$($file.$other().cloned().map(Into::into)),+]),
            };
            match patch {
                TagPatch::Rating(rating) => apply_rating_id3v2(&mut tag, *rating),
                _ => {
                    // The frames sit this round trip out. The split rounds
                    // each to a whole star and the merge writes that back
                    // under a provider's email: a saved title turned the
                    // four stars of an anonymous 204 into five stars of 255
                    // under another program's email, in the file (measured).
                    let popm = lofty::id3::v2::FrameId::Valid(std::borrow::Cow::Borrowed("POPM"));
                    let ratings: Vec<_> = tag.remove(&popm).collect();
                    let (remainder, mut generic) = tag.split_tag();
                    apply_patch(&mut generic, patch);
                    tag = remainder.merge_tag(generic);
                    for frame in ratings {
                        tag.insert(frame);
                    }
                }
            }
            $file.set_id3v2(tag);
        }};
    }

    // The Vorbis slot, whichever way the container holds it, and for the
    // ID3v2 slot's reasons. A rating is written on the concrete tag, and
    // another payload carries the comments past the round trip, whose merge
    // would otherwise drop a plain `RATING=80` from the file: a saved title
    // took another tagger's rating with it.
    macro_rules! patch_vorbis_comments {
        ($tag:expr) => {{
            let mut tag = $tag;
            match patch {
                TagPatch::Rating(rating) => apply_rating_vorbis(&mut tag, *rating),
                _ => {
                    let ratings = take_ratings_vorbis(&mut tag);
                    // The merge folds an `ENCODER` comment into the vendor
                    // string: the comment went and the vendor changed.
                    let vendor = tag.vendor().to_string();
                    let encoders: Vec<String> = tag.remove("ENCODER").collect();
                    let (remainder, mut generic) = tag.split_tag();
                    apply_patch(&mut generic, patch);
                    tag = remainder.merge_tag(generic);
                    tag.set_vendor(vendor);
                    for value in encoders {
                        tag.push("ENCODER".to_string(), value);
                    }
                    for (key, value) in ratings {
                        tag.push(key, value);
                    }
                }
            }
            tag
        }};
    }

    // The MP4 slot, the same way: the merge would rewrite `rate` from its
    // whole star, losing a half.
    macro_rules! patch_ilst {
        ($file:expr) => {{
            let mut tag = $file.remove_ilst().unwrap_or_default();
            match patch {
                TagPatch::Rating(rating) => apply_rating_ilst(&mut tag, *rating),
                _ => {
                    let ratings = take_ratings_ilst(&mut tag);
                    let (remainder, mut generic) = tag.split_tag();
                    apply_patch(&mut generic, patch);
                    tag = remainder.merge_tag(generic);
                    for atom in ratings {
                        tag.insert(atom);
                    }
                }
            }
            $file.set_ilst(tag);
        }};
    }

    // Same, for a slot the container always has (the Ogg families carry
    // their Vorbis comments by spec, so lofty models them unwrapped).
    macro_rules! patch_required_slot {
        ($file:expr, $take:ident, $set:ident) => {{
            let tag = patch_vorbis_comments!($file.$take());
            $file.$set(tag);
        }};
    }

    // The comments a FLAC edit starts from, which it may not hold yet. An
    // ID3v2 tag ahead of the stream stays in the file, unwritable as it is;
    // its fields seed the comments when there are none, or the edit would hide
    // them: the comments, or an image alone, are what the library reads first.
    macro_rules! flac_comments_or_seed {
        ($file:expr) => {{
            match ($file.remove_vorbis_comments(), $file.id3v2()) {
                (Some(comments), _) => comments,
                (None, Some(id3)) => {
                    lofty::ogg::tag::VorbisComments::from(id3.clone().split_tag().1)
                }
                (None, None) => Default::default(),
            }
        }};
    }

    // The FLAC slot.
    macro_rules! patch_flac_slot {
        ($file:expr) => {{
            let tag = patch_vorbis_comments!(flac_comments_or_seed!($file));
            $file.set_vorbis_comments(tag);
        }};
    }

    // The APEv2 slot, which takes one payload off the generic path as the
    // ID3v2 slot does, for its own reason: see `apply_rating_ape`.
    //
    // A file without one begins it with what its ID3v1 tag says, which the
    // scan reads only in its absence. (A Monkey's Audio file with an ID3v2 tag
    // got its first one before it comes here.)
    macro_rules! patch_ape_slot {
        ($file:expr) => {{
            if let (None, Some(id3v1)) = ($file.ape(), $file.id3v1()) {
                let first = first_ape_from(id3v1.clone());
                $file.set_ape(first);
            }
            match patch {
                TagPatch::Rating(rating) => {
                    let mut tag = $file.remove_ape().unwrap_or_default();
                    apply_rating_ape(&mut tag, *rating);
                    $file.set_ape(tag);
                }
                _ => patch_slot!($file, remove_ape, set_ape),
            }
        }};
    }

    // The rewrite: read the concrete file, run the body over it, save it
    // back — through a copy that replaces the original in one `rename`
    // (#598). lofty's own rewrite truncates the file it is rewriting, so
    // the original has to stay out of its reach until the new bytes are
    // on the disk. lofty rewinds the handle itself at the top of its
    // writer, so reading and writing through the same one is expected;
    // FLAC is the exception, and takes `save_flac_*` instead.
    macro_rules! with_file {
        ($ty:ty, |$f:ident, $h:ident| $body:block) => {{
            with_file!(saving_itself $ty, |$f, $h| {
                $body
                $f.save_to($h, WriteOptions::default())
                    .map_err(|err| waveflow_core::tagio::with_causes(&err))?;
            });
        }};
        (saving_itself $ty:ty, |$f:ident, $h:ident| $body:block) => {{
            waveflow_core::tagio::rewrite_via_temp(
                path,
                |$h| -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
                    let mut $f = <$ty>::read_from($h, ParseOptions::new())?;
                    $body
                    Ok(())
                },
            )?;
        }};
    }

    // First pass: lay the new tag over the one already in the file,
    // which works whenever the edit did not outgrow the padding there
    // (#590). That is the common case — a corrected title is a few bytes
    // either way and taggers leave kilobytes of slack — and it is the
    // only path that touches neither the audio nor the file's length.
    // `false` means "could not", and the rewrite below takes over.
    //
    // An **error** here fails the edit rather than falling through, and
    // that is deliberate. The rewrite opens the same container with the
    // same parser on a copy of the same bytes, so a parse or encode
    // failure would simply happen again one file later. The one error
    // that would genuinely behave differently is the open: `rewrite_via
    // _temp` never opens the original for writing, only for reading, so
    // it would succeed on a file the user has deliberately made
    // read-only on Unix — replacing it through a rename the directory
    // permits. Turning "you may not write this file" into a silent
    // replacement is not a fallback, it is a way around the answer.
    // Windows is the exception the guard already handles: there
    // read-only is a single attribute we lift and put back.
    macro_rules! try_in_place_id3v2 {
        ($ty:ty, $others:tt) => {{
            waveflow_core::tagio::with_writable_file(
                path,
                |handle| -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
                    let mut f = <$ty>::read_from(handle, ParseOptions::new())?;
                    patch_id3v2_slot!(f, $others);
                    match f.id3v2() {
                        Some(tag) => waveflow_core::tagio::try_id3v2_in_place(handle, tag),
                        None => Ok(false),
                    }
                },
            )?
        }};
    }

    let written_in_place = match file_type {
        FileType::Mpeg => try_in_place_id3v2!(lofty::mpeg::MpegFile, [id3v1, ape]),
        FileType::Aac => try_in_place_id3v2!(lofty::aac::AacFile, [id3v1]),
        // Anything but a cover. A cover edit regenerates picture
        // blocks, which the FLAC fast path deliberately copies through
        // rather than rebuilds, so it has nothing to offer there — a
        // rating and a set of lyrics are comment values like any other
        // and take the same cheap route the fields do.
        FileType::Flac if !matches!(patch, TagPatch::Cover { .. }) => {
            waveflow_core::tagio::with_writable_file(
                path,
                |handle| -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
                    let mut f = lofty::flac::FlacFile::read_from(handle, ParseOptions::new())?;
                    patch_flac_slot!(f);
                    match f.vorbis_comments() {
                        Some(comments) => waveflow_core::tagio::try_flac_in_place(handle, comments),
                        None => Ok(false),
                    }
                },
            )?
        }
        _ => false,
    };
    if written_in_place {
        return Ok(());
    }

    match file_type {
        FileType::Mpeg => with_file!(lofty::mpeg::MpegFile, |f, handle| {
            patch_id3v2_slot!(f, [id3v1, ape]);
        }),
        FileType::Aac => with_file!(lofty::aac::AacFile, |f, handle| {
            patch_id3v2_slot!(f, [id3v1]);
        }),
        FileType::Mp4 => with_file!(lofty::mp4::Mp4File, |f, handle| {
            patch_ilst!(f);
        }),
        // WAV and AIFF can carry both an ID3v2 chunk and their native
        // list, and players disagree on which one they read. Patching
        // only the primary would leave the other one contradicting it,
        // so both get the edit whenever both exist; a file with neither
        // gets the ID3v2 chunk lofty treats as primary.
        FileType::Wav => with_file!(lofty::iff::wav::WavFile, |f, handle| {
            if f.riff_info().is_some() {
                patch_slot!(f, remove_riff_info, set_riff_info);
            }
            patch_id3v2_slot!(f, [riff_info]);
        }),
        FileType::Aiff => with_file!(lofty::iff::aiff::AiffFile, |f, handle| {
            if f.text_chunks().is_some() {
                patch_slot!(f, remove_text_chunks, set_text_chunks);
            }
            patch_id3v2_slot!(f, [text_chunks]);
        }),
        FileType::Vorbis => with_file!(lofty::ogg::VorbisFile, |f, handle| {
            patch_required_slot!(f, remove_vorbis_comments, set_vorbis_comments);
        }),
        FileType::Opus => with_file!(lofty::ogg::OpusFile, |f, handle| {
            patch_required_slot!(f, remove_vorbis_comments, set_vorbis_comments);
        }),
        FileType::Speex => with_file!(lofty::ogg::SpeexFile, |f, handle| {
            patch_required_slot!(f, remove_vorbis_comments, set_vorbis_comments);
        }),
        // FLAC keeps its pictures in their own metadata blocks, which
        // lofty exposes on the file and not on the tag — a cover pushed
        // into the Vorbis comments here would be written *alongside* the
        // blocks already there rather than replacing the front cover.
        FileType::Flac => with_file!(saving_itself lofty::flac::FlacFile, |f, handle| {
            match patch {
                TagPatch::Cover { bytes, mime } => {
                    use lofty::ogg::OggPictureStorage;
                    use lofty::picture::{Picture, PictureInformation, PictureType};
                    f.remove_picture_type(PictureType::CoverFront);
                    f.remove_picture_type(PictureType::Other);
                    // A cover can sit in the comments too, base64 under
                    // `METADATA_BLOCK_PICTURE`, and lofty writes those first.
                    if f.vorbis_comments().is_some() || f.id3v2().is_some() {
                        let mut comments = flac_comments_or_seed!(f);
                        comments.remove_picture_type(PictureType::CoverFront);
                        comments.remove_picture_type(PictureType::Other);
                        f.set_vorbis_comments(comments);
                    }
                    let picture = Picture::unchecked(bytes.to_vec())
                        .pic_type(PictureType::CoverFront)
                        .mime_type((*mime).clone())
                        .build();
                    // `from_picture` decodes the header for width /
                    // height / colour depth. A format it can't read (our
                    // WebP path) is no reason to refuse the cover — the
                    // fields are informational and readers fall back to
                    // the image itself.
                    let info = PictureInformation::from_picture(&picture).unwrap_or_default();
                    f.insert_picture(picture, Some(info))?;
                    waveflow_core::tagio::save_flac_pictures(&mut f, handle)?;
                }
                // Fields, rating, lyrics: all of them are comment
                // values, and the pictures stay where they are.
                _ => {
                    patch_flac_slot!(f);
                    waveflow_core::tagio::save_flac_comments(&mut f, handle)?;
                }
            }
        }),
        // APEv2 on both, the tag every tool for these formats writes. An
        // ID3v1 tag beside it is left alone, as it is beside an MP3's ID3v2.
        FileType::Ape => with_file!(lofty::ape::ApeFile, |f, handle| {
            // lofty reads an ID3v2 tag ahead of the stream and refuses to save
            // a file holding one, which would make the file uneditable. Taken
            // off what it saves, it stays in the file; its fields seed the
            // APEv2 tag when there is none, or the edit would hide them, and
            // an ID3v1 tag gives the ones it lacks.
            if let Some(id3) = f.remove_id3v2() {
                if f.ape().is_none() {
                    let (_, mut generic) = id3.split_tag();
                    if let Some(id3v1) = f.id3v1() {
                        let mut names = lofty::tag::Tag::from(id3v1.clone());
                        repair_id3v1(&mut names);
                        for item in names.items() {
                            if generic.get(item.key()).is_none() {
                                generic.push(item.clone());
                            }
                        }
                    }
                    f.set_ape(lofty::ape::ApeTag::from(generic));
                }
            }
            patch_ape_slot!(f);
        }),
        FileType::WavPack => with_file!(lofty::wavpack::WavPackFile, |f, handle| {
            patch_ape_slot!(f);
        }),
        other => {
            return Err(format!("{other:?} files are not editable in this build").into());
        }
    }

    Ok(())
}

/// A new ID3v2 tag saying what the first of `others` says, as the scan reads
/// it: what it finds there and ID3v2 files elsewhere is moved, not lost.
fn first_id3v2_from<const N: usize>(
    others: [Option<lofty::tag::Tag>; N],
) -> lofty::id3::v2::Id3v2Tag {
    use lofty::{
        config::ParsingMode,
        prelude::*,
        tag::{items::Timestamp, ItemKey, TagType},
    };

    let Some(mut tag) = others.into_iter().flatten().next() else {
        return Default::default();
    };
    if tag.tag_type() == TagType::Id3v1 {
        repair_id3v1(&mut tag);
    }
    // A date of ID3v2 is a date: lofty copies any other text as it is, then
    // refuses the whole file at the next read, and refuses to write a month
    // over 12. `1997-1998`, which APEv2 and RIFF take, is the year alone.
    let recorded = tag.date();
    tag.remove_date();
    if let Some(date) = recorded {
        tag.set_date(date_in_bounds(date));
    }
    for key in [ItemKey::OriginalReleaseDate, ItemKey::ReleaseDate] {
        if let Some(text) = tag.get_string(key).map(str::to_string) {
            tag.remove_key(key);
            let date = Timestamp::parse(&mut text.as_bytes(), ParsingMode::Relaxed);
            if let Ok(Some(date)) = date {
                tag.insert_text(key, date_in_bounds(date).to_string());
            }
        }
    }
    // ID3v2 has the one key for lyrics.
    if tag.get_string(ItemKey::UnsyncLyrics).is_none() {
        if let Some(lyrics) = tag.get_string(ItemKey::Lyrics).map(str::to_string) {
            tag.insert_text(ItemKey::UnsyncLyrics, lyrics);
        }
    }
    // A plain number, which the conversion drops: see `apply_rating_id3v2`.
    let rating = waveflow_core::scanner::extract::extract_rating(&tag);
    tag.remove_key(ItemKey::Popularimeter);

    tag.re_map(TagType::Id3v2);
    let mut tag = lofty::id3::v2::Id3v2Tag::from(tag);
    if rating.is_some() {
        apply_rating_id3v2(&mut tag, rating);
    }
    tag
}

/// A new APEv2 tag saying what the file's ID3v1 tag says, for the reason
/// [`first_id3v2_from`] has.
fn first_ape_from(id3v1: lofty::id3::v1::Id3v1Tag) -> lofty::ape::ApeTag {
    let mut tag = lofty::tag::Tag::from(id3v1);
    repair_id3v1(&mut tag);
    tag.re_map(lofty::tag::TagType::Ape);
    tag.into()
}

/// An ID3v1 tag names no code page: its text is repaired while it still can
/// be. Its year goes on the key of the date, the one other tags have.
fn repair_id3v1(tag: &mut lofty::tag::Tag) {
    use lofty::prelude::*;

    waveflow_core::scanner::legacy_text::repair_tag(tag);
    if let Some(date) = tag.date() {
        tag.set_date(date);
    }
}

/// `date` up to its first field that is out of bounds.
fn date_in_bounds(mut date: lofty::tag::items::Timestamp) -> lofty::tag::items::Timestamp {
    date.month = date.month.filter(|month| *month <= 12);
    date.day = date.day.filter(|day| date.month.is_some() && *day <= 31);
    date.hour = date.hour.filter(|hour| date.day.is_some() && *hour <= 23);
    date.minute = date
        .minute
        .filter(|minute| date.hour.is_some() && *minute <= 59);
    date.second = date
        .second
        .filter(|second| date.minute.is_some() && *second <= 59);
    date
}

/// Write a rating into an APEv2 tag, as text on the 0-100 scale, under the key
/// the scanner's `read_tagged_file` looks for.
fn apply_rating_ape(tag: &mut lofty::ape::ApeTag, rating: Option<u8>) {
    use lofty::ape::ApeItem;
    use lofty::tag::ItemValue;
    use waveflow_core::scanner::extract::APE_RATING_KEY;

    tag.remove(APE_RATING_KEY);
    if let Some(rating) = rating {
        // Infallible for this key: it is valid ASCII of a valid length.
        if let Ok(item) = ApeItem::new(
            APE_RATING_KEY.to_string(),
            ItemValue::Text(rating_as_percent(rating)),
        ) {
            tag.insert(item);
        }
    }
}

/// Apply the edit to the file's tags. Creates a tag when the file has
/// none, so a previously-untagged file gets properly tagged on first
/// edit. Returns the boxed lofty error untouched so the caller can
/// surface a useful message.
pub(super) fn write_tags_to_file(
    path: &std::path::Path,
    edit: &TrackEdit,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    patch_file(path, &TagPatch::Fields(edit))
}

/// Write `edit` as the properties dialog and the batch editor do, and give
/// back the edit as written, for `sync_db` to mirror.
///
/// An edit that rewrites the artist credit and names no artist ids first
/// weighs the ids the file carries against the new names
/// ([`reconcile_artist_mbids`](waveflow_core::scanner::reconcile_artist_mbids)):
/// one left on a name it no longer belongs to would send the track back to
/// that artist on its next scan (#1076). The Album Artist the same way: a
/// new name that is another artist (not a spelling fix) removes the file's
/// Album Artist id, which would otherwise put the track back on the old
/// artist's album. Only this file's ids change, and only for the field
/// edited; an artist in the library keeps its id, still right for its
/// other tracks.
pub(crate) fn write_edit(
    path: &std::path::Path,
    edit: &TrackEdit,
) -> Result<TrackEdit, Box<dyn std::error::Error + Send + Sync>> {
    let mut edit = edit.clone();
    let rewrites_artist = edit.artist.is_some() && edit.musicbrainz.artist_id.is_none();
    let rewrites_album_artist =
        edit.album_artist.is_some() && edit.musicbrainz.album_artist_id.is_none();
    if rewrites_artist || rewrites_album_artist {
        if let Some(file) = file_credits(path) {
            if let (true, Some(credit)) = (rewrites_artist, edit.artist.as_deref()) {
                if let Some(ids) = waveflow_core::scanner::reconcile_artist_mbids(
                    &file.artist,
                    &file.artist_ids,
                    credit,
                ) {
                    edit.musicbrainz.artist_id = Some(ids.join("; "));
                }
            }
            if let (true, Some(name)) = (rewrites_album_artist, edit.album_artist.as_deref()) {
                let renamed = waveflow_core::scanner::canonical_name(name)
                    != waveflow_core::scanner::canonical_name(&file.album_artist);
                if !file.album_artist_ids.is_empty() && renamed {
                    edit.musicbrainz.album_artist_id = Some(String::new());
                }
            }
        }
    }
    write_tags_to_file(path, &edit)?;
    Ok(edit)
}

/// The artist credit and the Album Artist a file carries, with their
/// MusicBrainz ids, read as the scanner reads them.
#[derive(Debug, Default)]
pub(crate) struct FileCredits {
    pub artist: String,
    pub artist_ids: Vec<String>,
    /// Every Album Artist value, `"; "`-joined.
    pub album_artist: String,
    /// Every Album Artist value, in the file's order: what the tag workshop
    /// journals when it replaces them, for an undo to write back (#1082).
    pub album_artist_list: Vec<String>,
    pub album_artist_ids: Vec<String>,
}

/// [`FileCredits`] of `path`; a DSF's from its ID3 tag, which the tag
/// workshop writes ids into as well. `None` when the file cannot be read,
/// in which case it carries no ids anything could read either.
pub(crate) fn file_credits(path: &std::path::Path) -> Option<FileCredits> {
    use lofty::file::TaggedFileExt;
    use lofty::tag::ItemKey;

    let is_dsf = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("dsf"));
    if is_dsf {
        return dsf_credits(path);
    }
    let tagged = waveflow_core::scanner::extract::read_tagged_file(path).ok()?;
    let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) else {
        return Some(FileCredits::default());
    };
    let (artist, artist_ids) = waveflow_core::scanner::extract_artist_credit(tag);
    let album_artist_list: Vec<String> = tag
        .get_strings(ItemKey::AlbumArtist)
        .map(str::to_owned)
        .collect();
    Some(FileCredits {
        artist: artist.unwrap_or_default(),
        artist_ids,
        album_artist: album_artist_list.join("; "),
        album_artist_list,
        album_artist_ids: waveflow_core::scanner::artist_mbids(
            tag.get_strings(ItemKey::MusicBrainzReleaseArtistId),
        ),
    })
}

fn dsf_credits(path: &std::path::Path) -> Option<FileCredits> {
    use id3::TagLike;
    use std::io::{Seek, SeekFrom};

    let mut file = std::fs::File::open(path).ok()?;
    let layout = waveflow_core::tagio::read_dsf_layout(&mut file).ok()??;
    if layout.metadata_offset == 0 {
        return Some(FileCredits::default());
    }
    file.seek(SeekFrom::Start(layout.metadata_offset)).ok()?;
    let tag = match waveflow_core::tagio::chapter_nesting::read_id3_tag(&mut file) {
        Ok(tag) => tag,
        Err(err) if matches!(err.kind, id3::ErrorKind::NoTag) => {
            return Some(FileCredits::default())
        }
        Err(_) => return None,
    };
    let ids = |slot| {
        read_musicbrainz_id3(&tag, slot)
            .map(|v| waveflow_core::scanner::artist_mbids([v.as_str()]))
            .unwrap_or_default()
    };
    Some(FileCredits {
        artist: waveflow_core::audio_format::dsd::metadata::id3_artists(&tag).unwrap_or_default(),
        artist_ids: ids(ARTIST),
        album_artist: tag.album_artist().unwrap_or_default().to_owned(),
        album_artist_list: tag.album_artist().map(str::to_owned).into_iter().collect(),
        album_artist_ids: ids(ALBUM_ARTIST),
    })
}
