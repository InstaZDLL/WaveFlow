use super::*;
use crate::wavesync::wire::{
    check_protocol, decode_guest, decode_host, encode, GuestMessage, HandedToken, HostMessage,
    Outcome, Place, WireError, MAX_TEXT_FRAME,
};

fn place() -> Place {
    Place {
        fingerprint: "ab".repeat(32),
        port: 4056,
        addresses: vec![std::net::Ipv4Addr::new(192, 168, 1, 20)],
    }
}

#[test]
fn every_message_reads_back_as_itself() {
    let (mut host, me, guest) = session();
    add(&mut host, guest, &[1]);
    let ops = host.handle(me, Action::Play { entry: None }, 7).unwrap();

    let guests = [
        GuestMessage::Join {
            protocol: PROTOCOL_VERSION,
            name: "Sam".into(),
        },
        GuestMessage::Resume {
            protocol: PROTOCOL_VERSION,
            participant: guest,
            token: Secret::new("wst_abc"),
            after: 3,
        },
        GuestMessage::Request {
            req: 9,
            action: Action::Add {
                entries: vec![entry(2)],
                position: Position::After(id(1)),
            },
        },
        GuestMessage::Request {
            req: 10,
            action: Action::Seek { position_ms: 1 },
        },
        GuestMessage::Ping { sent_ms: 12 },
        GuestMessage::HandOverDeclined { offer: 3 },
        GuestMessage::HandOverReady {
            offer: 3,
            place: place(),
        },
    ];
    for message in guests {
        assert_eq!(decode_guest(&encode(&message)), Ok(message));
    }

    let hosts = [
        HostMessage::Welcome {
            protocol: PROTOCOL_VERSION,
            you: guest,
            token: Some(Secret::new("wst_abc")),
            snapshot: host.snapshot(),
        },
        HostMessage::Resumed {
            protocol: PROTOCOL_VERSION,
        },
        HostMessage::Refused {
            reason: Refusal::SessionFull,
        },
        HostMessage::Ops { ops },
        HostMessage::Snapshot {
            snapshot: host.snapshot(),
        },
        HostMessage::Answer {
            req: 9,
            outcome: Outcome::Applied { seq: 4 },
        },
        HostMessage::Answer {
            req: 10,
            outcome: Outcome::Refused {
                reason: Refusal::NotAllowed,
            },
        },
        HostMessage::Pong {
            sent_ms: 12,
            host_ms: 40,
        },
        HostMessage::Unsupported {
            kind: "teleport".into(),
        },
        HostMessage::HandOverOffer { offer: 3 },
        HostMessage::HandOverWithdrawn { offer: 3 },
        HostMessage::HandOverTo {
            next_participant: 5,
            approval: true,
            tokens: vec![HandedToken {
                participant: guest,
                hash: Secret::new("cd".repeat(32)),
            }],
            revoked: vec![id(9)],
        },
        HostMessage::HandedOver { place: place() },
    ];
    for message in hosts {
        assert_eq!(decode_host(&encode(&message)), Ok(message));
    }
}

/// The shape a second implementation (the Android app, one day) has to
/// match, pinned in full for one op and one request.
#[test]
fn the_json_shape_is_pinned() {
    let op = Sequenced {
        seq: 5,
        op: Op::Transport {
            cursor: 2,
            anchor: Anchor {
                entry: Some(EntryId::from_bytes([0x0f; 16])),
                position_ms: 1_500,
                at_ms: 9_000,
                playing: true,
            },
        },
    };
    assert_eq!(
        encode(&op),
        r#"{"seq":5,"op":"transport","cursor":2,"anchor":{"entry":"wse_0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f","position_ms":1500,"at_ms":9000,"playing":true}}"#
    );
    let request = GuestMessage::Request {
        req: 1,
        action: Action::Move {
            entry: EntryId::from_bytes([1; 16]),
            position: Position::After(EntryId::from_bytes([2; 16])),
        },
    };
    assert_eq!(
        encode(&request),
        r#"{"type":"request","req":1,"action":{"action":"move","entry":"wse_01010101010101010101010101010101","position":{"at":"after","entry":"wse_02020202020202020202020202020202"}}}"#
    );
    assert_eq!(
        encode(&HostMessage::Answer {
            req: 1,
            outcome: Outcome::Refused {
                reason: Refusal::QueueFull
            }
        }),
        r#"{"type":"answer","req":1,"outcome":"refused","reason":"queue_full"}"#
    );
    assert_eq!(
        encode(&GuestMessage::HandOverReady {
            offer: 3,
            place: place()
        }),
        format!(
            r#"{{"type":"hand_over_ready","offer":3,"place":{{"fingerprint":"{}","port":4056,"addresses":["192.168.1.20"]}}}}"#,
            "ab".repeat(32)
        )
    );
    assert_eq!(
        encode(&Sequenced {
            seq: 9,
            op: Op::HostChanged {
                participant: ParticipantId(2)
            }
        }),
        r#"{"seq":9,"op":"host_changed","participant":2}"#
    );
}

#[test]
fn an_unknown_message_is_told_apart_from_a_broken_one() {
    assert_eq!(
        decode_guest(r#"{"type":"teleport","to":"mars"}"#),
        Err(WireError::Unsupported("teleport".into()))
    );
    let long = format!(r#"{{"type":"{}"}}"#, "x".repeat(500));
    assert_eq!(
        decode_guest(&long),
        Err(WireError::Unsupported("x".repeat(32)))
    );
    for broken in [
        "",
        "null",
        "[]",
        r#"["teleport"]"#,
        r#"["ping",1]"#,
        r#"{"type":"ping"}"#,
        r#"{"type":"ping","sent_ms":"soon"}"#,
        r#"{"type":"request","req":1,"action":{"action":"fly"}}"#,
        r#"{"no_type":1}"#,
    ] {
        assert_eq!(decode_guest(broken), Err(WireError::Malformed), "{broken}");
    }
    // A message the host sends is not one a guest may send.
    assert!(matches!(
        decode_guest(r#"{"type":"pong","sent_ms":1,"host_ms":2}"#),
        Err(WireError::Unsupported(_))
    ));
    let huge = format!(
        r#"{{"type":"join","protocol":1,"name":"{}"}}"#,
        "a".repeat(MAX_TEXT_FRAME)
    );
    assert_eq!(decode_guest(&huge), Err(WireError::TooLarge));
}

#[test]
fn a_token_never_reaches_a_debug_line() {
    let message = GuestMessage::Resume {
        protocol: PROTOCOL_VERSION,
        participant: ParticipantId(2),
        token: Secret::new("wst_do_not_print"),
        after: 0,
    };
    assert!(!format!("{message:?}").contains("wst_do_not_print"));
    // It does cross the wire, inside TLS: that is its only way.
    assert!(encode(&message).contains("wst_do_not_print"));

    // Nor does a token's hash, handed to the next host.
    let handed = HostMessage::HandOverTo {
        next_participant: 3,
        approval: false,
        tokens: vec![HandedToken {
            participant: ParticipantId(2),
            hash: Secret::new("hash_do_not_print"),
        }],
        revoked: Vec::new(),
    };
    assert!(!format!("{handed:?}").contains("hash_do_not_print"));
}

#[test]
fn another_protocol_version_is_refused() {
    assert_eq!(check_protocol(PROTOCOL_VERSION), Ok(()));
    assert_eq!(
        check_protocol(PROTOCOL_VERSION + 1),
        Err(Refusal::ProtocolMismatch)
    );
    assert_eq!(check_protocol(0), Err(Refusal::ProtocolMismatch));
}

/// The longest text every field may carry, in the script and the characters
/// that take the most bytes, over a whole queue: the snapshot a new guest is
/// sent, and the mirror of it, still fit in one text frame.
#[test]
fn a_full_queue_at_every_cap_fits_in_a_text_frame() {
    let (mut host, _, _) = session();
    let text = |n: usize| "\"語\\😀".repeat(n);
    let total = MAX_UPCOMING + MAX_PLAYED_KEPT + 20;
    let queue: Vec<Entry> = (0..total as u32)
        .map(|n| {
            let mut bytes = [0xffu8; 16];
            bytes[..4].copy_from_slice(&n.to_be_bytes());
            Entry {
                id: EntryId::from_bytes(bytes),
                owner: ParticipantId(u32::MAX),
                title: text(400),
                artists: vec![text(100); 32],
                album: Some(text(400)),
                duration_ms: u64::MAX,
                codec: "x".repeat(64),
                sample_rate: u32::MAX,
                channels: u16::MAX,
                size: u64::MAX,
                full_hash: Some("f".repeat(64)),
                gain: Some(crate::wavesync::Gain {
                    track_gain_db: Some(-1.234_567_9e-30),
                    track_peak: Some(-1.234_567_9e-30),
                    album_gain_db: Some(-1.234_567_9e-30),
                    album_peak: Some(-1.234_567_9e-30),
                }),
                cover: Some("f".repeat(64)),
            }
        })
        .collect();
    let playing = queue[MAX_PLAYED_KEPT + 10].id;
    let ops = host.mirror(
        queue,
        MAX_PLAYED_KEPT + 10,
        Anchor {
            entry: Some(playing),
            position_ms: 1,
            at_ms: 1,
            playing: true,
        },
    );
    assert_eq!(host.state().queue().len(), MAX_PLAYED_KEPT + MAX_UPCOMING);
    // Every text field at its cap, the credits included: the first is cut to
    // the whole budget rather than dropped.
    assert!(!host.state().queue()[0].artists.is_empty());
    let welcome = encode(&HostMessage::Welcome {
        protocol: PROTOCOL_VERSION,
        you: ParticipantId(u32::MAX),
        token: Some(Secret::new("wst_x")),
        snapshot: host.snapshot(),
    });
    assert!(
        welcome.len() <= MAX_TEXT_FRAME,
        "{} bytes for a frame of {MAX_TEXT_FRAME}",
        welcome.len()
    );
    assert!(matches!(
        decode_host(&welcome),
        Ok(HostMessage::Welcome { .. })
    ));
    let mirror = encode(&HostMessage::Ops { ops });
    assert!(mirror.len() <= MAX_TEXT_FRAME);
    assert!(matches!(decode_host(&mirror), Ok(HostMessage::Ops { .. })));
}
