use super::*;
use lofty::{
    ape::{ApeItem, ApeTag},
    config::WriteOptions,
    file::TaggedFileExt,
    picture::MimeType,
    prelude::*,
    tag::{ItemKey, ItemValue, TagType},
};
use std::path::Path;
use waveflow_core::scanner::{
    extra_tags::read_concrete_tags,
    extract::{extract_rating, read_tagged_file},
};

/// A chunk of a RIFF (`u32::to_le_bytes`) or an IFF (`u32::to_be_bytes`) file.
fn chunk(size: fn(u32) -> [u8; 4], id: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut bytes = id.to_vec();
    bytes.extend(size(body.len() as u32));
    bytes.extend(body);
    bytes.resize(bytes.len() + body.len() % 2, 0);
    bytes
}

/// A second of silence with an `INFO` list and no ID3v2 chunk, as an editor
/// that only knows RIFF leaves it.
fn wav_with(path: &Path, info: &[(&[u8; 4], &[u8])]) {
    let le = |id, body: &[u8]| chunk(u32::to_le_bytes, id, body);
    let format = [1, 0, 1, 0, 0x40, 0x1f, 0, 0, 0x80, 0x3e, 0, 0, 2, 0, 16, 0];
    let mut list = b"INFO".to_vec();
    for (id, text) in info {
        list.extend(le(id, text));
    }
    let body = [
        b"WAVE".to_vec(),
        le(b"fmt ", &format),
        le(b"LIST", &list),
        le(b"data", &[0; 16_000]),
    ]
    .concat();
    std::fs::write(path, le(b"RIFF", &body)).unwrap();
}

fn wav(path: &Path) {
    let info: [(&[u8; 4], &[u8]); 4] = [
        (b"INAM", "Été\0".as_bytes()),
        (b"IART", b"Ana\0"),
        (b"IPRD", b"Live\0"),
        (b"ICRD", b"1997\0"),
    ];
    wav_with(path, &info);
}

/// The same silence in an AIFF named by its text chunks, which hold no album
/// and no date.
fn aiff(path: &Path) {
    let be = |id, body: &[u8]| chunk(u32::to_be_bytes, id, body);
    // One channel, 8 000 frames of 16 bits, 8 kHz as an 80-bit float.
    let common = [
        0, 1, 0, 0, 0x1f, 0x40, 0, 16, 0x40, 0x0b, 0xfa, 0, 0, 0, 0, 0, 0, 0,
    ];
    let body = [
        b"AIFF".to_vec(),
        be(b"COMM", &common),
        be(b"NAME", "Été".as_bytes()),
        be(b"AUTH", b"Ana"),
        be(b"SSND", &[0; 16_008]),
    ]
    .concat();
    std::fs::write(path, be(b"FORM", &body)).unwrap();
}

/// The MP3 fixture, its own ID3v2 tag taken off.
fn mp3_untagged(path: &Path) {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tags/silence.mp3");
    let mut bytes = std::fs::read(fixture).unwrap();
    if bytes.starts_with(b"ID3") {
        let size = bytes[6..10]
            .iter()
            .fold(0, |size, byte| size << 7 | usize::from(*byte));
        bytes.drain(..10 + size);
    }
    std::fs::write(path, bytes).unwrap();
}

/// An ID3v1 tag, its title 夜曲 and its artist 周杰伦 in GBK.
fn id3v1() -> Vec<u8> {
    let mut tag = vec![0; 128];
    tag[..3].copy_from_slice(b"TAG");
    tag[3..7].copy_from_slice(&[0xd2, 0xb9, 0xc7, 0xfa]);
    tag[33..39].copy_from_slice(&[0xd6, 0xdc, 0xbd, 0xdc, 0xc2, 0xd7]);
    tag[63..67].copy_from_slice(b"Live");
    tag[93..97].copy_from_slice(b"1997");
    tag[127] = 255;
    tag
}

/// An MP3 with an ID3v1 tag alone.
fn mp3_id3v1(path: &Path) {
    mp3_untagged(path);
    let mut bytes = std::fs::read(path).unwrap();
    bytes.extend(id3v1());
    std::fs::write(path, bytes).unwrap();
}

fn ape_item(key: &str, value: &str) -> ApeItem {
    ApeItem::new(key.into(), ItemValue::Text(value.into())).unwrap()
}

fn ape_tag() -> ApeTag {
    let mut tag = ApeTag::new();
    for (key, value) in [("Title", "Été"), ("Artist", "Ana"), ("Album", "Live")] {
        tag.insert(ape_item(key, value));
    }
    tag
}

/// An MP3 with an APEv2 tag alone.
fn mp3_ape(path: &Path) {
    mp3_untagged(path);
    ape_tag()
        .save_to_path(path, WriteOptions::default())
        .unwrap();
}

/// What a scan reads from the file, whatever was written into it.
#[test]
fn an_edit_keeps_the_names_the_other_tag_gives() {
    let dir = tempfile::tempdir().unwrap();
    let files = [
        (
            "info.wav",
            wav as fn(&Path),
            "Été",
            "Ana",
            Some("Live"),
            Some(1997),
        ),
        ("text.aiff", aiff, "Été", "Ana", None, None),
        (
            "v1.mp3",
            mp3_id3v1,
            "夜曲",
            "周杰伦",
            Some("Live"),
            Some(1997),
        ),
        ("ape.mp3", mp3_ape, "Été", "Ana", Some("Live"), None),
    ];
    let genre = TrackEdit {
        genre: Some("Folk".into()),
        ..Default::default()
    };
    let patches = [
        (
            "cover",
            TagPatch::Cover {
                bytes: b"picture",
                mime: &MimeType::Png,
            },
        ),
        ("rating", TagPatch::Rating(Some(128))),
        ("field", TagPatch::Fields(&genre)),
        ("lyrics", TagPatch::Lyrics(LyricsSlot::Unsynchronised("la"))),
    ];
    for (name, make, title, artist, album, year) in files {
        let path = dir.path().join(name);
        for (kind, patch) in &patches {
            let case = format!("{kind} in {name}");
            make(&path);
            let before = read_tagged_file(&path).unwrap();
            assert!(before.tag(TagType::Id3v2).is_none(), "{case}");
            assert_eq!(before.first_tag().unwrap().title().as_deref(), Some(title));

            patch_file(&path, patch).unwrap();

            let file = read_tagged_file(&path).unwrap();
            let tag = file.primary_tag().expect("an ID3v2 tag");
            assert_eq!(tag.tag_type(), TagType::Id3v2, "{case}");
            assert_eq!(tag.title().as_deref(), Some(title), "{case}");
            assert_eq!(tag.artist().as_deref(), Some(artist), "{case}");
            assert_eq!(tag.album().as_deref(), album, "{case}");
            assert_eq!(tag.date().map(|date| date.year), year, "{case}");
            match patch {
                TagPatch::Cover { .. } => assert_eq!(tag.pictures().len(), 1, "{case}"),
                TagPatch::Rating(_) => assert!(extract_rating(tag).is_some(), "{case}"),
                TagPatch::Fields(_) => {
                    assert_eq!(tag.genre().as_deref(), Some("Folk"), "{case}")
                }
                TagPatch::Lyrics(_) => {
                    let lyrics = tag.get_string(ItemKey::UnsyncLyrics);
                    assert_eq!(lyrics, Some("la"), "{case}")
                }
            }
        }
    }
}

/// A field emptied by the edit does not come back from the other tag, and an
/// ID3v2 tag that is there takes nothing from it: the APEv2 tag of the MP3
/// keeps its album through both writes.
#[test]
fn the_other_tag_fills_nothing_back() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ape.mp3");
    mp3_ape(&path);
    let no_album = TrackEdit {
        album: Some(String::new()),
        ..Default::default()
    };
    for patch in [TagPatch::Fields(&no_album), TagPatch::Rating(Some(128))] {
        patch_file(&path, &patch).unwrap();
        let file = read_tagged_file(&path).unwrap();
        let other = file.tag(TagType::Ape).expect("the APEv2 tag");
        assert_eq!(other.album().as_deref(), Some("Live"));
        let tag = file.primary_tag().expect("an ID3v2 tag");
        assert_eq!(tag.title().as_deref(), Some("Été"));
        assert_eq!(tag.album(), None);
    }
}

/// A date ID3v2 cannot hold neither refuses the edit nor leaves a file the
/// next one cannot open.
#[test]
fn a_date_of_the_other_tag_leaves_the_file_editable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ape.mp3");
    for (date, year) in [
        ("1997-1998", Some(1997)),
        ("2003-25-12", Some(2003)),
        ("2003-04-31T25", Some(2003)),
        ("May 1997", None),
        ("12/05/2003", None),
    ] {
        mp3_untagged(&path);
        let mut tag = ape_tag();
        for key in ["Year", "ORIGINALYEAR", "RELEASEDATE"] {
            tag.insert(ape_item(key, date));
        }
        tag.save_to_path(&path, WriteOptions::default()).unwrap();

        patch_file(&path, &TagPatch::Rating(Some(128))).expect(date);
        let edit = TrackEdit {
            title: Some("After".into()),
            ..Default::default()
        };
        patch_file(&path, &TagPatch::Fields(&edit)).expect(date);

        let file = read_tagged_file(&path).unwrap();
        let tag = file.primary_tag().unwrap();
        assert_eq!(tag.title().as_deref(), Some("After"), "{date}");
        assert_eq!(tag.artist().as_deref(), Some("Ana"), "{date}");
        assert_eq!(tag.date().map(|date| date.year), year, "{date}");

        let edit = TrackEdit {
            year: Some(2001),
            ..Default::default()
        };
        patch_file(&path, &TagPatch::Fields(&edit)).expect(date);
        let file = read_tagged_file(&path).unwrap();
        let read = file.primary_tag().unwrap().date();
        assert_eq!(read.map(|date| date.year), Some(2001), "{date}");
    }
}

/// Two things the scan read from the other tag under a key ID3v2 lacks or
/// writes another way.
#[test]
fn lyrics_and_a_rating_come_along() {
    let dir = tempfile::tempdir().unwrap();
    let cover = TagPatch::Cover {
        bytes: b"picture",
        mime: &MimeType::Png,
    };

    let path = dir.path().join("ape.mp3");
    mp3_untagged(&path);
    let mut tag = ape_tag();
    tag.insert(ape_item("Lyrics", "la"));
    tag.save_to_path(&path, WriteOptions::default()).unwrap();
    patch_file(&path, &cover).unwrap();
    let file = read_tagged_file(&path).unwrap();
    let tag = file.primary_tag().unwrap();
    assert_eq!(tag.get_string(ItemKey::UnsyncLyrics), Some("la"));

    let path = dir.path().join("info.wav");
    wav_with(&path, &[(b"INAM", b"Song"), (b"IRTD", b"80\0")]);
    let rated = read_tagged_file(&path).unwrap();
    let before = extract_rating(rated.first_tag().unwrap());
    assert_eq!(before, Some(204));
    patch_file(&path, &cover).unwrap();
    // Off the frame, as the scan reads it: the generic tag rounds to a star.
    let after = read_concrete_tags(&path).expect("the ID3v2 tag").rating;
    assert_eq!(after, Some(before));
}

/// WavPack and Monkey's Audio, whose own tag is APEv2, with an ID3v1 tag
/// alone.
#[test]
fn a_first_ape_tag_keeps_the_names_of_an_id3v1_tag() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["s16_stereo.wv", "s16_stereo_c2000.ape"] {
        let path = dir.path().join(name);
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../core/tests/fixtures/lossless")
            .join(name);
        let cover = TagPatch::Cover {
            bytes: b"picture",
            mime: &MimeType::Png,
        };
        for patch in [cover, TagPatch::Rating(Some(128))] {
            let mut bytes = std::fs::read(&source).unwrap();
            bytes.extend(id3v1());
            std::fs::write(&path, bytes).unwrap();

            patch_file(&path, &patch).unwrap();

            let file = read_tagged_file(&path).unwrap();
            let tag = file.primary_tag().expect("an APEv2 tag");
            assert_eq!(tag.tag_type(), TagType::Ape, "{name}");
            assert_eq!(tag.title().as_deref(), Some("夜曲"), "{name}");
            assert_eq!(tag.artist().as_deref(), Some("周杰伦"), "{name}");
            assert_eq!(tag.album().as_deref(), Some("Live"), "{name}");
            assert_eq!(tag.date().map(|date| date.year), Some(1997), "{name}");
        }
    }
}

/// The same for a Monkey's Audio file that also has an ID3v2 tag ahead of the
/// stream: what that one lacks comes from the ID3v1 tag.
#[test]
fn a_first_ape_tag_takes_from_both_id3_tags() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("both.ape");
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../core/tests/fixtures/lossless/s16_stereo_c2000.ape");
    // One TPE1 frame, "Full name" in Latin-1.
    let mut bytes = b"ID3\x04\0\0\0\0\0\x14TPE1\0\0\0\x0a\0\0\0Full name".to_vec();
    bytes.extend(std::fs::read(source).unwrap());
    bytes.extend(id3v1());
    std::fs::write(&path, bytes).unwrap();

    patch_file(&path, &TagPatch::Rating(Some(128))).unwrap();

    let file = read_tagged_file(&path).unwrap();
    let tag = file.primary_tag().expect("an APEv2 tag");
    assert_eq!(tag.tag_type(), TagType::Ape);
    assert_eq!(tag.artist().as_deref(), Some("Full name"));
    assert_eq!(tag.title().as_deref(), Some("夜曲"));
    assert_eq!(tag.album().as_deref(), Some("Live"));
    assert_eq!(tag.date().map(|date| date.year), Some(1997));
}
