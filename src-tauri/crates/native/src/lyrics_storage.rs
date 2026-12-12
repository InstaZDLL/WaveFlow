use std::{
    borrow::Cow,
    fs::File,
    io::{Seek, SeekFrom},
    path::{Path, PathBuf},
};

use anyhow::{bail, ensure, Context as _, Result};
use lofty::{
    config::{ParseOptions, WriteOptions},
    file::{AudioFile, FileType},
    flac::FlacFile,
    id3::v2::{Frame, FrameId, Id3v2Tag, UnsynchronizedTextFrame},
    mp4::{Atom, AtomData, AtomIdent, Mp4File},
    mpeg::MpegFile,
    ogg::{tag::VorbisComments, OpusFile, SpeexFile, VorbisFile},
    probe::Probe,
    tag::SplitTag,
    TextEncoding,
};
use waveflow_core::{
    lyrics::{self, Document, Format},
    scanner, tagio,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Destination {
    #[default]
    Profile,
    Sidecar,
    Embedded,
}

pub(super) fn serialize(doc: &Document, format: Format) -> Result<String> {
    ensure_lyrics(doc)?;
    Ok(match format {
        Format::Plain => lyrics::plain::write(doc),
        Format::Lrc | Format::EnhancedLrc => lyrics::lrc::write(
            doc,
            &lyrics::lrc::WriteOptions {
                enhanced: format == Format::EnhancedLrc,
                ..Default::default()
            },
        )?,
        Format::Ttml => {
            // The shared writer uses line timing when a line has an incomplete
            // set of word timings. In the editor, keep those taps in the draft
            // until the user completes the line instead of discarding them.
            for (line, entry) in doc.lines.iter().enumerate() {
                if entry.words.iter().any(|word| word.begin_ms.is_some()) {
                    if let Some(word) = entry
                        .words
                        .iter()
                        .enumerate()
                        .skip(1)
                        .find_map(|(index, word)| word.begin_ms.is_none().then_some(index))
                    {
                        return Err(lyrics::ExportError::UnsyncedWord { line, word }.into());
                    }
                }
            }
            lyrics::ttml::write(doc, &Default::default())?
        }
    })
}

fn ensure_lyrics(doc: &Document) -> Result<()> {
    ensure!(
        doc.lines
            .iter()
            .flat_map(|line| &line.words)
            .any(|word| !word.text.trim().is_empty()),
        "Enter some lyrics first."
    );
    Ok(())
}

pub(super) fn extension(format: Format) -> &'static str {
    match format {
        Format::Plain => "txt",
        Format::Lrc | Format::EnhancedLrc => "lrc",
        Format::Ttml => "ttml",
    }
}

pub(super) fn save_sidecar(audio_path: &Path, raw: &str, format: Format) -> Result<()> {
    ensure_audio(audio_path)?;
    ensure_lyrics(&lyrics::parse_as(raw, format)?)?;
    let path = sidecar_path(audio_path, format)?;
    waveflow_core::atomic_write::write_bytes(&path, raw.as_bytes())
        .with_context(|| format!("Could not write {}", path.display()))
}

fn sidecar_path(audio_path: &Path, format: Format) -> Result<PathBuf> {
    let extension = extension(format);
    let old_extension = audio_path.extension().and_then(|ext| ext.to_str());
    ensure!(
        audio_path.file_stem().is_some()
            && !old_extension.is_some_and(|ext| ext.eq_ignore_ascii_case(extension)),
        "The sidecar must be separate from the audio file."
    );
    Ok(audio_path.with_extension(extension))
}

fn ensure_audio(path: &Path) -> Result<()> {
    ensure!(
        !waveflow_core::network_locator::is_locator_path(path)
            && path.is_file()
            && scanner::is_scannable_audio(path),
        "Choose a local audio file."
    );
    Ok(())
}

const SYNCED: &[&str] = &[
    "SYNCEDLYRICS",
    "SYNCED LYRICS",
    "SYNCED_LYRICS",
    "LYRICS_SYNCED",
];
const UNSYNCED: &[&str] = &[
    "UNSYNCEDLYRICS",
    "UNSYNCED LYRICS",
    "UNSYNCED_LYRICS",
    "LYRICS_UNSYNCED",
    "LYRICS",
];
const MP4_LYRICS: AtomIdent<'static> = AtomIdent::Fourcc(*b"\xa9lyr");

fn supports_tag(file_type: FileType, format: Format) -> bool {
    match file_type {
        FileType::Flac | FileType::Vorbis | FileType::Opus | FileType::Speex | FileType::Mp4 => {
            true
        }
        FileType::Mpeg | FileType::Aac => format != Format::Ttml,
        _ => false,
    }
}

/// A cheap hint for the format picker. The writer probes the actual file.
pub(super) fn embedded_supported(audio_path: &Path, format: Format) -> bool {
    FileType::from_path(audio_path)
        .or_else(|| {
            audio_path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("oga"))
                .then_some(FileType::Vorbis)
        })
        .is_some_and(|kind| supports_tag(kind, format))
}

fn read_options() -> ParseOptions {
    ParseOptions::new().read_properties(false)
}

fn first_nonempty<'a>(mut values: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    values.find(|value| !value.trim().is_empty())
}

fn from_vorbis(tag: &VorbisComments) -> Option<&str> {
    first_nonempty(SYNCED.iter().chain(UNSYNCED).filter_map(|key| tag.get(key)))
}

fn from_id3(tag: &Id3v2Tag) -> Option<&str> {
    first_nonempty(
        SYNCED
            .iter()
            .filter_map(|key| tag.get_user_text(key))
            .chain(tag.unsync_text().map(|frame| frame.content.as_ref()))
            .chain(UNSYNCED.iter().filter_map(|key| tag.get_user_text(key))),
    )
}

fn from_mp4(file: &Mp4File) -> Option<&str> {
    first_nonempty(
        file.ilst()?
            .get(&MP4_LYRICS)?
            .data()
            .filter_map(|data| match data {
                AtomData::UTF8(text) | AtomData::UTF16(text) => Some(text.as_str()),
                _ => None,
            }),
    )
}

fn read_tag(file: &mut File, kind: FileType) -> Result<Option<String>> {
    // Do not read properties while loading lyrics, but keep the full tag in
    // memory in the writer so covers and unrelated fields survive the edit.
    let options = read_options().read_cover_art(false);
    let lyrics = match kind {
        FileType::Flac => FlacFile::read_from(file, options)?
            .vorbis_comments()
            .and_then(from_vorbis)
            .map(str::to_owned),
        FileType::Vorbis => {
            from_vorbis(VorbisFile::read_from(file, options)?.vorbis_comments()).map(str::to_owned)
        }
        FileType::Opus => {
            from_vorbis(OpusFile::read_from(file, options)?.vorbis_comments()).map(str::to_owned)
        }
        FileType::Speex => {
            from_vorbis(SpeexFile::read_from(file, options)?.vorbis_comments()).map(str::to_owned)
        }
        FileType::Mp4 => from_mp4(&Mp4File::read_from(file, options)?).map(str::to_owned),
        FileType::Mpeg => MpegFile::read_from(file, options)?
            .id3v2()
            .and_then(from_id3)
            .map(str::to_owned),
        FileType::Aac => lofty::aac::AacFile::read_from(file, options)?
            .id3v2()
            .and_then(from_id3)
            .map(str::to_owned),
        _ => None,
    };
    Ok(lyrics)
}

pub(crate) fn read_embedded(audio_path: &Path) -> Option<String> {
    if !embedded_supported(audio_path, Format::Plain) {
        return None;
    }
    tagio::chapter_nesting::check_file(audio_path).ok()?;
    let mut file = File::open(audio_path).ok()?;
    let kind = Probe::new(&mut file).guess_file_type().ok()?.file_type()?;
    read_tag(&mut file, kind).ok().flatten()
}

fn set_vorbis(tag: &mut VorbisComments, raw: &str, format: Format) {
    for key in SYNCED.iter().chain(UNSYNCED) {
        tag.remove(key).for_each(drop);
    }
    if matches!(format, Format::Lrc | Format::EnhancedLrc) {
        tag.insert(SYNCED[0].into(), raw.into());
    }
    let key = if format == Format::Ttml {
        "LYRICS"
    } else {
        UNSYNCED[0]
    };
    tag.insert(key.into(), raw.into());
}

fn set_id3(tag: &mut Id3v2Tag, raw: &str, format: Format) {
    for key in SYNCED.iter().chain(UNSYNCED) {
        while tag.remove_user_text(key).is_some() {}
    }
    tag.remove(&FrameId::Valid(Cow::Borrowed("USLT")))
        .for_each(drop);
    // An old native synced frame points into different text after an edit.
    tag.remove(&FrameId::Valid(Cow::Borrowed("SYLT")))
        .for_each(drop);
    tag.insert(Frame::UnsynchronizedText(UnsynchronizedTextFrame::new(
        TextEncoding::UTF8,
        *b"und",
        "",
        raw.to_owned(),
    )));
    if matches!(format, Format::Lrc | Format::EnhancedLrc) {
        tag.insert_user_text(SYNCED[0].into(), raw.into());
    }
}

pub(super) fn save_embedded(audio_path: &Path, raw: &str, format: Format) -> Result<()> {
    ensure_audio(audio_path)?;
    ensure_lyrics(&lyrics::parse_as(raw, format)?)?;
    // Rename over the audio file itself, rather than replacing a symlink
    // to it with a private copy.
    let path = audio_path.canonicalize()?;
    tagio::chapter_nesting::check_file(&path)?;
    let kind = Probe::open(&path)?
        .guess_file_type()?
        .file_type()
        .context("Could not identify the audio container.")?;
    ensure!(
        supports_tag(kind, format),
        "This audio container cannot store these lyrics. Choose a sidecar file or save to the profile."
    );

    tagio::rewrite_via_temp(&path, |file| -> Result<()> {
        // Identify the copy again in case something replaced the file
        // between the initial probe and acquiring the rewrite lock.
        let copied_kind = Probe::new(&mut *file).guess_file_type()?.file_type();
        ensure!(copied_kind == Some(kind), "The audio container changed.");
        file.seek(SeekFrom::Start(0))?;
        write_tag(file, kind, raw, format)?;
        file.seek(SeekFrom::Start(0))?;
        ensure!(
            read_tag(file, kind)?.as_deref() == Some(raw),
            "The saved audio tag did not contain the lyrics."
        );
        Ok(())
    })
}

fn write_tag(file: &mut File, kind: FileType, raw: &str, format: Format) -> Result<()> {
    let options = read_options();
    macro_rules! save_ogg {
        ($ty:ty) => {{
            let mut f = <$ty>::read_from(file, options)?;
            set_vorbis(f.vorbis_comments_mut(), raw, format);
            f.save_to(file, WriteOptions::default())?;
        }};
    }
    macro_rules! save_id3 {
        ($ty:ty) => {{
            let mut f = <$ty>::read_from(file, options)?;
            let mut tag = f.remove_id3v2().unwrap_or_default();
            set_id3(&mut tag, raw, format);
            f.set_id3v2(tag);
            f.save_to(file, WriteOptions::default())?;
        }};
    }
    match kind {
        FileType::Flac => {
            let mut f = FlacFile::read_from(file, options)?;
            let mut tag = match (f.remove_vorbis_comments(), f.id3v2()) {
                (Some(tag), _) => tag,
                (None, Some(id3)) => VorbisComments::from(id3.clone().split_tag().1),
                (None, None) => VorbisComments::default(),
            };
            set_vorbis(&mut tag, raw, format);
            f.set_vorbis_comments(tag);
            tagio::save_flac_comments(&mut f, file)
                .map_err(|error| anyhow::anyhow!("{}", tagio::with_causes(error.as_ref())))?;
        }
        FileType::Vorbis => save_ogg!(VorbisFile),
        FileType::Opus => save_ogg!(OpusFile),
        FileType::Speex => save_ogg!(SpeexFile),
        FileType::Mp4 => {
            let mut f = Mp4File::read_from(file, options)?;
            let mut tag = f.remove_ilst().unwrap_or_default();
            tag.remove(&MP4_LYRICS).for_each(drop);
            tag.insert(Atom::new(MP4_LYRICS, AtomData::UTF8(raw.to_owned())));
            f.set_ilst(tag);
            f.save_to(file, WriteOptions::default())?;
        }
        FileType::Mpeg => save_id3!(MpegFile),
        FileType::Aac => save_id3!(lofty::aac::AacFile),
        _ => bail!("This audio container cannot store lyrics."),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const RICH_TTML: &str = r#"<tt xmlns="http://www.w3.org/ns/ttml">
      <body><div><p begin="1.000s" end="3.000s">
        <span begin="1.000s" end="2.000s">One</span>
        <span begin="2.000s" end="3.000s">two</span>
        <span xmlns:ttm="http://www.w3.org/ns/ttml#metadata" ttm:role="x-roman">One two</span>
      </p></div></body>
    </tt>"#;

    #[test]
    fn sidecar_replace_does_not_touch_audio_or_other_formats() {
        let dir = tempfile::tempdir().unwrap();
        let audio = dir.path().join("sample.flac");
        let prior = audio.with_extension("lrc");
        let target = audio.with_extension("ttml");
        std::fs::write(&audio, b"audio fixture").unwrap();
        std::fs::write(&prior, b"[00:01.00]prior lyrics").unwrap();
        std::fs::write(&target, b"old contents").unwrap();
        save_sidecar(&audio, RICH_TTML, Format::Ttml).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), RICH_TTML);
        assert_eq!(std::fs::read(&audio).unwrap(), b"audio fixture");
        assert_eq!(std::fs::read(&prior).unwrap(), b"[00:01.00]prior lyrics");
        assert!(save_sidecar(&audio, "<tt>", Format::Ttml).is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), RICH_TTML);
    }

    #[test]
    fn selected_format_preserves_ttml_units_and_rejects_missing_lrc_timing() {
        let doc = lyrics::parse_as(RICH_TTML, Format::Ttml).unwrap();
        let encoded = serialize(&doc, Format::Ttml).unwrap();
        let decoded = lyrics::parse_as(&encoded, Format::Ttml).unwrap();
        assert_eq!(decoded.lines[0].words, doc.lines[0].words);
        assert_eq!(decoded.lines[0].romanization, doc.lines[0].romanization);
        let unsynced = lyrics::plain::parse("One two");
        assert!(serialize(&unsynced, Format::Lrc).is_err());
        assert_eq!(
            serialize(&unsynced, Format::Plain).unwrap().trim(),
            "One two"
        );
    }

    #[test]
    fn ttml_save_does_not_discard_an_unfinished_word_sync() {
        let mut doc = lyrics::parse_as(RICH_TTML, Format::Ttml).unwrap();
        doc.lines[0].words[1].begin_ms = None;
        assert_eq!(
            serialize(&doc, Format::Ttml)
                .unwrap_err()
                .downcast::<lyrics::ExportError>()
                .unwrap(),
            lyrics::ExportError::UnsyncedWord { line: 0, word: 1 }
        );
    }

    fn fixture_flac(path: &Path, audio_frames: &[u8]) {
        let mut data = b"fLaC\x00\x00\x00\x22".to_vec();
        data.extend_from_slice(&[0; 34]);
        let vendor = b"Example vendor";
        let comment = b"CUSTOM=value to retain";
        let old_lyrics = b"SYNCEDLYRICS=[00:00.00]stale content";
        let mut comments = Vec::new();
        comments.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        comments.extend_from_slice(vendor);
        comments.extend_from_slice(&2_u32.to_le_bytes());
        for entry in [&comment[..], &old_lyrics[..]] {
            comments.extend_from_slice(&(entry.len() as u32).to_le_bytes());
            comments.extend_from_slice(entry);
        }
        let len = comments.len() as u32;
        data.extend_from_slice(&[0x84, (len >> 16) as u8, (len >> 8) as u8, len as u8]);
        data.extend_from_slice(&comments);
        data.extend_from_slice(audio_frames);
        std::fs::write(path, data).unwrap();
    }

    #[test]
    fn flac_ttml_roundtrip_preserves_unrelated_comments_and_frames() {
        let dir = tempfile::tempdir().unwrap();
        let audio = dir.path().join("sample.flac");
        let audio_frames = b"stand-in for audio frames";
        fixture_flac(&audio, audio_frames);
        save_embedded(&audio, RICH_TTML, Format::Ttml).unwrap();
        assert_eq!(read_embedded(&audio).as_deref(), Some(RICH_TTML));
        let mut file = File::open(&audio).unwrap();
        let f = FlacFile::read_from(&mut file, read_options()).unwrap();
        let tag = f.vorbis_comments().unwrap();
        assert_eq!(tag.vendor(), "Example vendor");
        assert_eq!(tag.get("CUSTOM"), Some("value to retain"));
        assert_eq!(tag.get("SYNCEDLYRICS"), None);
        assert!(std::fs::read(&audio).unwrap().ends_with(audio_frames));
    }
}
