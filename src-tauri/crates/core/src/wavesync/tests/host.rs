use super::*;

#[test]
fn a_session_needs_names_and_cleans_them() {
    assert_eq!(Host::new(" ", "Alex", 0).err(), Some(Refusal::InvalidName));
    assert_eq!(
        Host::new("Friday", "\u{7}", 0).err(),
        Some(Refusal::InvalidName)
    );

    let mut host = Host::new("  Fri\u{0}day  ", "Alex", 0).unwrap();
    assert_eq!(host.state().name(), "Friday");
    let (guest, _) = host.admit(&"x".repeat(100)).unwrap();
    assert_eq!(
        host.state()
            .participant(guest)
            .unwrap()
            .name
            .chars()
            .count(),
        MAX_NAME_CHARS
    );
    assert_eq!(host.admit("\n\t").err(), Some(Refusal::InvalidName));
}

#[test]
fn participants_are_numbered_once_and_capped() {
    let mut host = Host::new("Friday", "Alex", 0).unwrap();
    assert_eq!(host.host_id(), ParticipantId(1));
    let mut admitted = Vec::new();
    for i in 0..MAX_PARTICIPANTS - 1 {
        admitted.push(host.admit(&format!("guest {i}")).unwrap().0);
    }
    assert_eq!(host.admit("one too many").err(), Some(Refusal::SessionFull));

    // A participant who leaves frees a seat, but not their number.
    host.handle(admitted[0], Action::Leave, 0).unwrap();
    let (again, _) = host.admit("late").unwrap();
    assert_eq!(again, ParticipantId(MAX_PARTICIPANTS as u32 + 1));
    assert!(host.state().participant(admitted[0]).is_none());
}

#[test]
fn an_entry_belongs_to_whoever_sent_it() {
    let (mut host, _, guest) = session();
    let mut forged = entry(1);
    forged.owner = host.host_id();
    host.handle(
        guest,
        Action::Add {
            entries: vec![forged],
            position: Position::End,
        },
        0,
    )
    .unwrap();
    assert_eq!(host.state().queue()[0].owner, guest);
}

/// Credits are kept in order up to their budget, the last that fits
/// included; one past it is dropped. A first credit longer than the whole
/// budget is cut to it, not dropped with every other.
#[test]
fn credits_are_kept_to_their_budget_and_a_long_first_one_is_cut() {
    let (mut host, _, guest) = session();
    let mut add = |e: Entry| {
        host.handle(
            guest,
            Action::Add {
                entries: vec![e],
                position: Position::End,
            },
            0,
        )
        .unwrap();
        host.state().queue().last().unwrap().artists.clone()
    };

    let full = vec!["a".repeat(256), "b".repeat(256), "c".repeat(128)];
    let mut e = entry(1);
    e.artists = full.iter().cloned().chain(["d".to_string()]).collect();
    assert_eq!(add(e), full);

    let mut e = entry(2);
    e.artists = vec!["語".repeat(256), "Other".into()];
    let kept = add(e);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0], "語".repeat(213));
}

#[test]
fn a_peers_entry_is_cleaned_or_refused() {
    let (mut host, _, guest) = session();
    let refused = |host: &mut Host, e: Entry| {
        host.handle(
            guest,
            Action::Add {
                entries: vec![e],
                position: Position::End,
            },
            0,
        )
        .err()
    };

    let mut e = entry(1);
    e.title = format!("  A\u{1b}[31mtitle{}  ", "x".repeat(600));
    e.artists = vec!["".into(), "One".into(), "\u{0}".into()];
    e.album = Some("   ".into());
    e.gain = Some(Gain {
        track_gain_db: Some(f32::NAN),
        track_peak: Some(0.9),
        album_gain_db: Some(f32::INFINITY),
        album_peak: None,
    });
    host.handle(
        guest,
        Action::Add {
            entries: vec![e],
            position: Position::End,
        },
        0,
    )
    .unwrap();
    let kept = &host.state().queue()[0];
    assert!(kept.title.starts_with("A[31mtitle"));
    assert_eq!(kept.title.chars().count(), 512);
    assert_eq!(kept.artists, vec!["One".to_string()]);
    assert_eq!(kept.album, None);
    assert_eq!(
        kept.gain,
        Some(Gain {
            track_gain_db: None,
            track_peak: Some(0.9),
            album_gain_db: None,
            album_peak: None,
        })
    );

    let mut dsd = entry(2);
    dsd.codec = "dsf".into();
    assert_eq!(refused(&mut host, dsd), Some(Refusal::NotShareable));

    let mut big = entry(3);
    big.size = MAX_FILE_BYTES + 1;
    assert_eq!(refused(&mut host, big), Some(Refusal::TooLarge));

    for broken in [
        Entry {
            title: " ".into(),
            ..entry(4)
        },
        Entry {
            codec: "FLAC".into(),
            ..entry(4)
        },
        Entry {
            codec: "../x".into(),
            ..entry(4)
        },
        Entry {
            size: 0,
            ..entry(4)
        },
        Entry {
            duration_ms: 0,
            ..entry(4)
        },
        Entry {
            channels: 9,
            ..entry(4)
        },
        Entry {
            sample_rate: 0,
            ..entry(4)
        },
        Entry {
            full_hash: Some("ABC".into()),
            cover: None,
            ..entry(4)
        },
    ] {
        assert_eq!(refused(&mut host, broken), Some(Refusal::InvalidEntry));
    }
    // A refused batch adds nothing, not even its valid entries.
    let before = host.state().queue().len();
    let mut bad = entry(6);
    bad.size = 0;
    assert_eq!(
        host.handle(
            guest,
            Action::Add {
                entries: vec![entry(5), bad],
                position: Position::End,
            },
            0,
        )
        .err(),
        Some(Refusal::InvalidEntry)
    );
    assert_eq!(host.state().queue().len(), before);
}

#[test]
fn an_entry_id_is_never_taken_twice_even_after_removal() {
    let (mut host, _, guest) = session();
    add(&mut host, guest, &[1]);
    host.handle(guest, Action::Remove { entry: id(1) }, 0)
        .unwrap();
    let again = host.handle(
        guest,
        Action::Add {
            entries: vec![entry(1)],
            position: Position::End,
        },
        0,
    );
    assert_eq!(again.err(), Some(Refusal::DuplicateEntry));
    let twice = host.handle(
        guest,
        Action::Add {
            entries: vec![entry(2), entry(2)],
            position: Position::End,
        },
        0,
    );
    assert_eq!(twice.err(), Some(Refusal::DuplicateEntry));
}

#[test]
fn the_queue_is_capped_on_what_is_left_to_play() {
    let (mut host, me, _) = session();
    let entries: Vec<Entry> = (0..MAX_UPCOMING as u32)
        .map(|n| {
            let mut bytes = [0u8; 16];
            bytes[..4].copy_from_slice(&n.to_be_bytes());
            Entry {
                id: EntryId::from_bytes(bytes),
                ..entry(0)
            }
        })
        .collect();
    host.handle(
        me,
        Action::Add {
            entries,
            position: Position::End,
        },
        0,
    )
    .unwrap();
    let more = host.handle(
        me,
        Action::Add {
            entries: vec![entry(0xff)],
            position: Position::End,
        },
        0,
    );
    assert_eq!(more.err(), Some(Refusal::QueueFull));
}

#[test]
fn guests_add_at_the_end_and_the_host_anywhere() {
    let (mut host, me, guest) = session();
    add(&mut host, me, &[1, 2]);
    let next = host.handle(
        guest,
        Action::Add {
            entries: vec![entry(3)],
            position: Position::Next,
        },
        0,
    );
    assert_eq!(next.err(), Some(Refusal::NotAllowed));

    host.handle(me, Action::Play { entry: None }, 0).unwrap();
    host.handle(
        me,
        Action::Add {
            entries: vec![entry(3)],
            position: Position::Next,
        },
        0,
    )
    .unwrap();
    host.handle(
        me,
        Action::Add {
            entries: vec![entry(4)],
            position: Position::After(id(3)),
        },
        0,
    )
    .unwrap();
    assert_eq!(ids(host.state().queue()), vec![id(1), id(3), id(4), id(2)]);
}

#[test]
fn only_what_is_left_to_play_is_readable() {
    let (mut host, me, guest) = session();
    add(&mut host, guest, &[1, 2, 3, 4]);
    host.handle(me, Action::Play { entry: None }, 0).unwrap();
    assert!(host.state().readable(id(1)).is_some());
    host.handle(me, Action::Next, 10).unwrap();
    assert!(host.state().readable(id(1)).is_none(), "played");
    assert!(host.state().readable(id(2)).is_some(), "playing");
    assert!(host.state().readable(id(3)).is_some(), "upcoming");
    host.handle(guest, Action::Remove { entry: id(3) }, 20)
        .unwrap();
    assert!(host.state().readable(id(3)).is_none(), "removed");
    assert!(host.state().readable(id(9)).is_none(), "never added");
    // The played entry stays listed, for the panel.
    assert_eq!(host.state().played()[0].id, id(1));

    host.handle(me, Action::EndSession, 30).unwrap();
    assert!(host.state().readable(id(2)).is_none(), "ended");
    assert_eq!(
        host.handle(me, Action::Next, 40).err(),
        Some(Refusal::SessionEnded)
    );
}

#[test]
fn playing_skips_the_entries_of_whoever_is_away() {
    let (mut host, me, guest) = session();
    add(&mut host, guest, &[1, 2]);
    add(&mut host, me, &[3]);
    host.connection_lost(guest);
    host.handle(me, Action::Play { entry: None }, 100).unwrap();
    let state = host.state();
    assert_eq!(state.current().map(|e| e.id), Some(id(3)));
    assert_eq!(state.cursor(), 2, "the skipped entries count as played");
    assert!(state.readable(id(1)).is_none());
    assert_eq!(
        host.handle(me, Action::Play { entry: Some(id(1)) }, 100)
            .err(),
        Some(Refusal::EntryGone)
    );

    // Back before their turn comes: their next entry plays.
    let (mut host, me, guest) = session();
    add(&mut host, me, &[1]);
    add(&mut host, guest, &[2]);
    host.handle(me, Action::Play { entry: None }, 0).unwrap();
    host.connection_lost(guest);
    host.reconnected(guest);
    host.handle(me, Action::Ended { entry: id(1) }, 180_000)
        .unwrap();
    assert_eq!(host.state().current().map(|e| e.id), Some(id(2)));

    // An away guest cannot add.
    // Asked while still connected, so that it is the state asked for that is
    // refused and not the state the guest is in.
    assert_eq!(
        host.handle(
            guest,
            Action::SetState {
                state: ParticipantState::Away
            },
            0
        )
        .err(),
        Some(Refusal::NotAllowed),
        "only the host marks someone away"
    );
    host.connection_lost(guest);
    let away = host.handle(
        guest,
        Action::Add {
            entries: vec![entry(7)],
            position: Position::End,
        },
        0,
    );
    assert_eq!(away.err(), Some(Refusal::NotAllowed));
}

#[test]
fn nothing_to_play_is_said_and_the_end_of_the_queue_stops() {
    let (mut host, me, _) = session();
    assert_eq!(
        host.handle(me, Action::Play { entry: None }, 0).err(),
        Some(Refusal::NothingToPlay)
    );
    add(&mut host, me, &[1]);
    host.handle(me, Action::Play { entry: None }, 0).unwrap();
    host.handle(me, Action::Next, 5).unwrap();
    let state = host.state();
    assert_eq!(state.current(), None);
    assert_eq!(state.cursor(), 1);
    assert_eq!(state.anchor(), Anchor::idle(5));
}

#[test]
fn a_late_end_report_does_not_skip_twice() {
    let (mut host, me, _) = session();
    add(&mut host, me, &[1, 2, 3]);
    host.handle(me, Action::Play { entry: None }, 0).unwrap();
    host.handle(me, Action::Next, 1_000).unwrap();
    // The player reports the end of 1 after the user already skipped it.
    let ops = host
        .handle(me, Action::Ended { entry: id(1) }, 1_200)
        .unwrap();
    assert!(ops.is_empty());
    assert_eq!(host.state().current().map(|e| e.id), Some(id(2)));
    host.handle(me, Action::Ended { entry: id(2) }, 181_000)
        .unwrap();
    assert_eq!(host.state().current().map(|e| e.id), Some(id(3)));
}

#[test]
fn removing_what_plays_skips_it_for_everyone() {
    let (mut host, me, guest) = session();
    add(&mut host, guest, &[1]);
    add(&mut host, me, &[2]);
    host.handle(me, Action::Play { entry: None }, 0).unwrap();
    assert_eq!(
        host.handle(guest, Action::Remove { entry: id(2) }, 0).err(),
        Some(Refusal::NotAllowed),
        "a guest removes only their own"
    );
    let ops = host
        .handle(guest, Action::Remove { entry: id(1) }, 50)
        .unwrap();
    assert_eq!(ops.len(), 2);
    let state = host.state();
    assert_eq!(state.current().map(|e| e.id), Some(id(2)));
    assert!(state.anchor().playing);
    assert_eq!(state.anchor().at_ms, 50);
    assert_eq!(
        host.handle(guest, Action::Remove { entry: id(1) }, 0).err(),
        Some(Refusal::EntryGone)
    );
}

#[test]
fn the_transport_is_the_hosts_unless_the_session_shares_it() {
    let (mut host, me, guest) = session();
    add(&mut host, me, &[1, 2]);
    host.handle(me, Action::Play { entry: None }, 0).unwrap();
    for action in [
        Action::Pause,
        Action::Next,
        Action::Previous,
        Action::Seek { position_ms: 5 },
        Action::Play { entry: Some(id(2)) },
    ] {
        assert_eq!(
            host.handle(guest, action.clone(), 0).err(),
            Some(Refusal::NotAllowed),
            "{action:?}"
        );
    }
    for action in [
        Action::Move {
            entry: id(2),
            position: Position::End,
        },
        Action::SetRights {
            rights: Rights::default(),
        },
        Action::EndSession,
        Action::Ended { entry: id(1) },
        Action::RemoveParticipant { participant: me },
    ] {
        assert_eq!(
            host.handle(guest, action.clone(), 0).err(),
            Some(Refusal::NotAllowed),
            "{action:?}"
        );
    }

    host.handle(
        me,
        Action::SetRights {
            rights: Rights {
                everyone_controls_playback: true,
            },
        },
        0,
    )
    .unwrap();
    host.handle(guest, Action::Pause, 10_000).unwrap();
    let anchor = host.state().anchor();
    assert!(!anchor.playing);
    assert_eq!(anchor.position_ms, 10_000);
    host.handle(
        guest,
        Action::Seek {
            position_ms: 999_999,
        },
        11_000,
    )
    .unwrap();
    assert_eq!(host.state().anchor().position_ms, 180_000, "clamped");
    host.handle(guest, Action::Play { entry: None }, 12_000)
        .unwrap();
    let anchor = host.state().anchor();
    assert!(anchor.playing);
    assert_eq!((anchor.position_ms, anchor.at_ms), (180_000, 12_000));
    host.handle(guest, Action::Previous, 13_000).unwrap();
    assert_eq!(host.state().anchor().position_ms, 0);
}

#[test]
fn a_pause_lands_where_the_host_was() {
    let (mut host, me, _) = session();
    add(&mut host, me, &[1]);
    host.handle(me, Action::Play { entry: None }, 1_000)
        .unwrap();
    host.handle(me, Action::Pause, 4_500).unwrap();
    let anchor = host.state().anchor();
    assert_eq!(
        (anchor.position_ms, anchor.at_ms, anchor.playing),
        (3_500, 4_500, false)
    );
    assert_eq!(anchor.position_at(99_999), 3_500);
    // Pausing again changes nothing and makes no op.
    assert!(host.handle(me, Action::Pause, 5_000).unwrap().is_empty());
}

#[test]
fn the_host_moves_what_has_not_played() {
    let (mut host, me, _) = session();
    add(&mut host, me, &[1, 2, 3, 4]);
    host.handle(me, Action::Play { entry: None }, 0).unwrap();
    host.handle(
        me,
        Action::Move {
            entry: id(4),
            position: Position::Next,
        },
        0,
    )
    .unwrap();
    assert_eq!(ids(host.state().queue()), vec![id(1), id(4), id(2), id(3)]);
    host.handle(
        me,
        Action::Move {
            entry: id(4),
            position: Position::After(id(3)),
        },
        0,
    )
    .unwrap();
    assert_eq!(ids(host.state().queue()), vec![id(1), id(2), id(3), id(4)]);
    for refused in [
        Action::Move {
            entry: id(1),
            position: Position::End,
        },
        Action::Move {
            entry: id(2),
            position: Position::After(id(2)),
        },
    ] {
        assert_eq!(
            host.handle(me, refused.clone(), 0).err(),
            Some(Refusal::NotAllowed),
            "{refused:?}"
        );
    }
}

#[test]
fn a_guest_who_leaves_takes_what_they_had_left_to_play() {
    let (mut host, me, guest) = session();
    add(&mut host, guest, &[1, 2]);
    add(&mut host, me, &[3]);
    add(&mut host, guest, &[4]);
    host.handle(me, Action::Play { entry: None }, 0).unwrap();
    host.handle(guest, Action::Leave, 10).unwrap();
    let state = host.state();
    // The one playing finishes; the others go.
    assert_eq!(ids(state.queue()), vec![id(1), id(3)]);
    assert_eq!(state.current().map(|e| e.id), Some(id(1)));
    assert!(state.participant(guest).is_none());
    assert_eq!(
        host.handle(guest, Action::Next, 0).err(),
        Some(Refusal::UnknownParticipant)
    );
    host.handle(me, Action::Ended { entry: id(1) }, 180_000)
        .unwrap();
    assert_eq!(host.state().current().map(|e| e.id), Some(id(3)));
}

#[test]
fn the_host_removes_a_guest_but_never_itself() {
    let (mut host, me, guest) = session();
    let (other, _) = host.admit("Kim").unwrap();
    assert_eq!(
        host.handle(guest, Action::RemoveParticipant { participant: other }, 0)
            .err(),
        Some(Refusal::NotAllowed),
        "a guest removes nobody"
    );
    assert_eq!(
        host.handle(me, Action::RemoveParticipant { participant: me }, 0)
            .err(),
        Some(Refusal::NotAllowed)
    );
    assert_eq!(
        host.handle(me, Action::Leave, 0).err(),
        Some(Refusal::NotAllowed)
    );
    let ops = host
        .handle(me, Action::RemoveParticipant { participant: guest }, 0)
        .unwrap();
    assert_eq!(
        ops.last().map(|s| &s.op),
        Some(&Op::ParticipantLeft {
            participant: guest,
            removed: true
        })
    );
    assert_eq!(
        host.handle(me, Action::RemoveParticipant { participant: guest }, 0)
            .err(),
        Some(Refusal::UnknownParticipant)
    );
}

#[test]
fn a_reconnection_gets_what_it_missed_or_a_snapshot() {
    let (mut host, me, guest) = session();
    let at = host.seq();
    assert_eq!(host.catch_up(at), CatchUp::UpToDate);
    add(&mut host, guest, &[1]);
    add(&mut host, guest, &[2]);
    match host.catch_up(at) {
        CatchUp::Ops(ops) => assert_eq!(
            ops.iter().map(|s| s.seq).collect::<Vec<_>>(),
            vec![at + 1, at + 2]
        ),
        other => panic!("{other:?}"),
    }
    assert!(
        matches!(host.catch_up(at + 99), CatchUp::Snapshot(_)),
        "from the future"
    );

    // Run past what the log keeps: the first ops are gone.
    for n in 0..LOG_KEPT as u64 {
        host.handle(me, Action::Seek { position_ms: n % 2 }, 0).ok();
        host.handle(
            me,
            Action::SetRights {
                rights: Rights {
                    everyone_controls_playback: n % 2 == 0,
                },
            },
            0,
        )
        .unwrap();
    }
    match host.catch_up(at) {
        CatchUp::Snapshot(snapshot) => {
            assert_eq!(snapshot.seq, host.seq());
            assert_eq!(&snapshot.state, host.state());
        }
        other => panic!("{other:?}"),
    }
    let oldest_kept = host.seq() - LOG_KEPT as u64 + 1;
    assert!(matches!(host.catch_up(oldest_kept - 1), CatchUp::Ops(ops) if ops.len() == LOG_KEPT));
    assert!(matches!(
        host.catch_up(oldest_kept - 2),
        CatchUp::Snapshot(_)
    ));
}

#[test]
fn played_entries_are_trimmed_the_same_way_everywhere() {
    let (mut host, me, _) = session();
    let mut replica = Replica::from_snapshot(host.snapshot()).unwrap();
    let total = MAX_PLAYED_KEPT + 20;
    let entries: Vec<Entry> = (0..total as u32)
        .map(|n| {
            let mut bytes = [1u8; 16];
            bytes[..4].copy_from_slice(&n.to_be_bytes());
            Entry {
                id: EntryId::from_bytes(bytes),
                ..entry(0)
            }
        })
        .collect();
    let last = entries.last().unwrap().id;
    let mut ops = host
        .handle(
            me,
            Action::Add {
                entries,
                position: Position::End,
            },
            0,
        )
        .unwrap();
    ops.extend(host.handle(me, Action::Play { entry: None }, 0).unwrap());
    for t in 1..total as u64 {
        ops.extend(host.handle(me, Action::Next, t).unwrap());
    }
    for op in &ops {
        replica.apply(op).unwrap();
    }
    let state = host.state();
    assert_eq!(state.current().map(|e| e.id), Some(last));
    assert_eq!(state.cursor(), MAX_PLAYED_KEPT);
    assert_eq!(state.queue().len(), MAX_PLAYED_KEPT + 1);
    assert_eq!(replica.state(), state);
}

/// A whole evening of requests from three people, valid and not, in a fixed
/// pseudo-random order: a replica fed every op the host made ends where the
/// host is, at every step, and a replica that joined halfway from a snapshot
/// does too.
#[test]
fn a_replica_follows_the_host_through_an_evening() {
    let mut host = Host::new("Friday", "Alex", 0).unwrap();
    let me = host.host_id();
    let mut replica = Replica::from_snapshot(host.snapshot()).unwrap();
    let mut late: Option<Replica> = None;
    let mut people = vec![me];
    let feed = |ops: Vec<Sequenced>, replica: &mut Replica, late: &mut Option<Replica>| {
        for op in ops {
            assert_eq!(replica.apply(&op), Ok(Applied::Applied));
            if let Some(late) = late.as_mut() {
                assert_eq!(late.apply(&op), Ok(Applied::Applied));
            }
        }
    };
    for name in ["Sam", "Kim"] {
        let (p, ops) = host.admit(name).unwrap();
        people.push(p);
        feed(ops, &mut replica, &mut late);
    }

    let mut seed: u64 = 0x5eed;
    let mut next = move || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (seed >> 33) as u32
    };
    let mut minted: u8 = 0;
    for step in 0..2_000u64 {
        let who = people[next() as usize % people.len()];
        let pick = |n: u32, host: &Host| {
            let q = host.state().queue();
            (!q.is_empty()).then(|| q[n as usize % q.len()].id)
        };
        let now = step * 1_000;
        let ops = match next() % 12 {
            0 | 1 => {
                minted = minted.wrapping_add(1);
                host.handle(
                    who,
                    Action::Add {
                        entries: vec![entry(minted)],
                        position: if next() % 2 == 0 {
                            Position::End
                        } else {
                            Position::Next
                        },
                    },
                    now,
                )
            }
            2 => match pick(next(), &host) {
                Some(entry) => host.handle(who, Action::Remove { entry }, now),
                None => Ok(Vec::new()),
            },
            3 => match (pick(next(), &host), pick(next(), &host)) {
                (Some(entry), Some(after)) => host.handle(
                    who,
                    Action::Move {
                        entry,
                        position: Position::After(after),
                    },
                    now,
                ),
                _ => Ok(Vec::new()),
            },
            4 => host.handle(
                who,
                Action::Play {
                    entry: pick(next(), &host),
                },
                now,
            ),
            5 => host.handle(who, Action::Pause, now),
            6 => host.handle(who, Action::Next, now),
            7 => host.handle(
                who,
                Action::Seek {
                    position_ms: u64::from(next() % 200_000),
                },
                now,
            ),
            8 => match host.state().anchor().entry {
                Some(entry) => host.handle(me, Action::Ended { entry }, now),
                None => Ok(Vec::new()),
            },
            9 => host.handle(
                me,
                Action::SetRights {
                    rights: Rights {
                        everyone_controls_playback: next() % 2 == 0,
                    },
                },
                now,
            ),
            10 => {
                let guest = people[1 + next() as usize % (people.len() - 1)];
                Ok(if next() % 2 == 0 {
                    host.connection_lost(guest)
                } else {
                    host.reconnected(guest)
                })
            }
            _ => host.handle(
                who,
                Action::SetState {
                    state: if next() % 2 == 0 {
                        ParticipantState::Buffering
                    } else {
                        ParticipantState::Listening
                    },
                },
                now,
            ),
        };
        if let Ok(ops) = ops {
            feed(ops, &mut replica, &mut late);
        }
        assert_eq!(replica.state(), host.state(), "step {step}");
        assert_eq!(replica.seq(), host.seq());
        host.state().check().unwrap();
        if step == 1_000 {
            late = Some(Replica::from_snapshot(host.snapshot()).unwrap());
        }
        if let Some(late) = &late {
            assert_eq!(late.state(), host.state(), "late, step {step}");
        }
    }
    assert!(host.seq() > 500, "the evening did things: {}", host.seq());
}

#[test]
fn a_pause_after_the_end_stops_on_the_last_millisecond() {
    let (mut host, me, _) = session();
    add(&mut host, me, &[1]);
    host.handle(me, Action::Play { entry: None }, 0).unwrap();
    // The end has not been reported yet.
    host.handle(me, Action::Pause, 181_000).unwrap();
    assert_eq!(host.state().anchor().position_ms, 180_000);
}

#[test]
fn only_the_host_brings_someone_back_from_away() {
    let (mut host, _, guest) = session();
    host.connection_lost(guest);
    assert_eq!(
        host.handle(
            guest,
            Action::SetState {
                state: ParticipantState::Listening
            },
            0
        )
        .err(),
        Some(Refusal::NotAllowed)
    );
    assert_eq!(
        host.state().participant(guest).unwrap().state,
        ParticipantState::Away
    );
    host.reconnected(guest);
    host.handle(
        guest,
        Action::SetState {
            state: ParticipantState::Buffering,
        },
        0,
    )
    .unwrap();
    assert_eq!(
        host.state().participant(guest).unwrap().state,
        ParticipantState::Buffering
    );
}

#[test]
fn a_paused_entry_whose_owner_left_is_not_resumed() {
    let (mut host, me, guest) = session();
    add(&mut host, guest, &[1]);
    add(&mut host, me, &[2]);
    host.handle(me, Action::Play { entry: None }, 0).unwrap();
    host.handle(me, Action::Pause, 1_000).unwrap();
    host.connection_lost(guest);
    host.handle(me, Action::Play { entry: None }, 2_000)
        .unwrap();
    let state = host.state();
    assert_eq!(state.current().map(|e| e.id), Some(id(2)));
    assert!(state.anchor().playing);

    // Nothing after it: resuming says so instead of playing what cannot play.
    let (mut host, me, guest) = session();
    add(&mut host, guest, &[1]);
    host.handle(me, Action::Play { entry: None }, 0).unwrap();
    host.handle(me, Action::Pause, 1_000).unwrap();
    host.handle(guest, Action::Leave, 1_500).unwrap();
    assert_eq!(
        host.handle(me, Action::Play { entry: None }, 2_000).err(),
        Some(Refusal::NothingToPlay)
    );
}

fn mirrored(ns: &[u8]) -> Vec<Entry> {
    ns.iter().map(|&n| entry(n)).collect()
}

fn playing(n: u8, position_ms: u64, at_ms: u64) -> Anchor {
    Anchor {
        entry: Some(id(n)),
        position_ms,
        at_ms,
        playing: true,
    }
}

#[test]
fn the_hosts_queue_is_mirrored_and_a_move_forward_is_a_transport() {
    let (mut host, me, _) = session();
    let mut replica = Replica::from_snapshot(host.snapshot()).unwrap();

    let ops = host.mirror(mirrored(&[1, 2, 3]), 0, playing(1, 0, 2_000));
    assert!(matches!(
        ops.as_slice(),
        [Sequenced {
            op: Op::Mirror { .. },
            ..
        }]
    ));
    for op in &ops {
        replica.apply(op).unwrap();
    }
    assert_eq!(ids(replica.state().queue()), vec![id(1), id(2), id(3)]);
    assert!(replica.state().queue().iter().all(|e| e.owner == me));
    assert_eq!(replica.state().current().map(|e| e.id), Some(id(1)));

    // Nothing changed: nothing sent.
    assert!(host
        .mirror(mirrored(&[1, 2, 3]), 0, playing(1, 0, 2_000))
        .is_empty());

    // The host's player moved on to the next track.
    let ops = host.mirror(mirrored(&[1, 2, 3]), 1, playing(2, 0, 200_000));
    assert!(matches!(
        ops.as_slice(),
        [Sequenced {
            op: Op::Transport { cursor: 1, .. },
            ..
        }]
    ));
    for op in &ops {
        replica.apply(op).unwrap();
    }
    assert_eq!(replica.state().current().map(|e| e.id), Some(id(2)));
    assert_eq!(replica.state().readable(id(1)), None);
    assert_eq!(replica.state(), host.state());
}

#[test]
fn going_back_and_reordering_are_mirrors() {
    let (mut host, _, _) = session();
    let mut replica = Replica::from_snapshot(host.snapshot()).unwrap();
    let send = |ops: Vec<Sequenced>, replica: &mut Replica| {
        for op in &ops {
            replica.apply(op).unwrap();
        }
    };
    send(
        host.mirror(mirrored(&[1, 2, 3]), 1, playing(2, 0, 1)),
        &mut replica,
    );

    // Previous track: the cursor goes back, which a transport never does.
    let ops = host.mirror(mirrored(&[1, 2, 3]), 0, playing(1, 0, 2));
    assert!(matches!(
        ops.as_slice(),
        [Sequenced {
            op: Op::Mirror { .. },
            ..
        }]
    ));
    send(ops, &mut replica);
    assert_eq!(replica.state().readable(id(1)).map(|e| e.id), Some(id(1)));

    // An album queued next, then a reorder.
    send(
        host.mirror(mirrored(&[1, 7, 8, 2, 3]), 0, playing(1, 5, 3)),
        &mut replica,
    );
    send(
        host.mirror(mirrored(&[1, 8, 7, 2, 3]), 0, playing(1, 5, 3)),
        &mut replica,
    );
    assert_eq!(
        ids(replica.state().queue()),
        vec![id(1), id(8), id(7), id(2), id(3)]
    );
    assert_eq!(replica.state(), host.state());
}

#[test]
fn a_mirror_never_breaks_the_states_rules() {
    let (mut host, _, _) = session();

    // An anchor on an entry that is not under the cursor plays nothing.
    host.mirror(mirrored(&[1, 2]), 0, playing(2, 0, 1));
    assert_eq!(host.state().anchor().entry, None);
    assert!(!host.state().anchor().playing);

    // A position past the listed duration is held at its end.
    host.mirror(mirrored(&[1, 2]), 0, playing(1, 999_999_999, 1));
    assert_eq!(host.state().anchor().position_ms, 180_000);

    // A cursor past the end lands on it; a repeated id is kept once.
    host.mirror(mirrored(&[1, 1, 2]), 9, playing(1, 0, 1));
    assert_eq!(ids(host.state().queue()), vec![id(1), id(2)]);
    assert_eq!(host.state().cursor(), 2);
    assert_eq!(host.state().anchor().entry, None);

    // A cursor on a repeated id stays on the entry it names.
    host.mirror(mirrored(&[1, 1, 2]), 1, playing(1, 0, 1));
    assert_eq!(host.state().cursor(), 0);
    assert_eq!(host.state().anchor().entry, Some(id(1)));

    // The host's own text is cleaned like a guest's.
    let mut odd = entry(4);
    odd.title = "  Line\u{7}  ".into();
    odd.codec = "dsf".into();
    host.mirror(vec![odd], 0, Anchor::idle(1));
    assert_eq!(host.state().queue()[0].title, "Line");
    assert_eq!(host.state().queue()[0].codec, "dsf");
    host.state().check().unwrap();
}

#[test]
fn a_mirror_with_a_repeated_entry_is_refused_by_a_replica() {
    let (host, _, _) = session();
    let mut state = host.state().clone();
    let op = Op::Mirror {
        entries: mirrored(&[1, 1]),
        cursor: 0,
        anchor: Anchor::idle(1),
    };
    assert_eq!(state.apply(&op), Err(ApplyError::DuplicateEntry));
    let op = Op::Mirror {
        entries: mirrored(&[1]),
        cursor: 2,
        anchor: Anchor::idle(1),
    };
    assert_eq!(state.apply(&op), Err(ApplyError::BadCursor));
    assert_eq!(&state, host.state());
}

#[test]
fn control_goes_through_the_host_and_its_switch() {
    let (mut host, me, guest) = session();
    assert_eq!(host.may_control(me), Ok(()));
    assert_eq!(host.may_control(guest), Err(Refusal::NotAllowed));
    assert_eq!(
        host.may_control(ParticipantId(99)),
        Err(Refusal::UnknownParticipant)
    );
    host.handle(
        me,
        Action::SetRights {
            rights: Rights {
                everyone_controls_playback: true,
            },
        },
        1,
    )
    .unwrap();
    assert_eq!(host.may_control(guest), Ok(()));
    host.end();
    assert_eq!(host.may_control(me), Err(Refusal::SessionEnded));
    assert!(host.mirror(mirrored(&[1]), 0, Anchor::idle(2)).is_empty());
}

#[test]
fn a_queue_too_long_from_its_start_keeps_no_more_than_upcoming() {
    let (mut host, _, _) = session();
    let long: Vec<Entry> = (0..(MAX_UPCOMING + 20) as u16)
        .map(|n| {
            let mut bytes = [0u8; 16];
            bytes[..2].copy_from_slice(&n.to_be_bytes());
            bytes[15] = 1;
            Entry {
                id: EntryId::from_bytes(bytes),
                ..entry(0)
            }
        })
        .collect();
    let playing_id = long[0].id;
    host.mirror(
        long,
        0,
        Anchor {
            entry: Some(playing_id),
            position_ms: 0,
            at_ms: 5,
            playing: true,
        },
    );
    let state = host.state();
    // Nothing played yet: the room of the played part is not lent to what
    // follows.
    assert_eq!(state.queue().len(), MAX_UPCOMING);
    assert_eq!(state.cursor(), 0);
}

#[test]
fn a_queue_too_long_is_cut_around_what_plays() {
    let (mut host, _, _) = session();
    let long: Vec<Entry> = (0..700u16)
        .map(|n| {
            let mut bytes = [0u8; 16];
            bytes[..2].copy_from_slice(&n.to_be_bytes());
            bytes[15] = 1;
            Entry {
                id: EntryId::from_bytes(bytes),
                ..entry(0)
            }
        })
        .collect();
    let playing_id = long[650].id;
    host.mirror(
        long,
        650,
        Anchor {
            entry: Some(playing_id),
            position_ms: 1_000,
            at_ms: 5,
            playing: true,
        },
    );
    let state = host.state();
    // 100 played kept before it, then the 50 left of the 700.
    assert_eq!(state.queue().len(), MAX_PLAYED_KEPT + 50);
    assert_eq!(state.current().map(|e| e.id), Some(playing_id));
    assert_eq!(state.cursor(), MAX_PLAYED_KEPT);
    assert!(state.anchor().playing);
}

#[test]
fn a_guests_tracks_are_admitted_then_mirrored_with_their_owner() {
    let (mut host, me, guest) = session();
    let mut odd = entry(9);
    odd.codec = "dsf".into();
    assert_eq!(
        host.admit_entries(guest, vec![odd]),
        Err(Refusal::NotShareable)
    );
    let admitted = host.admit_entries(guest, mirrored(&[5, 6])).unwrap();
    assert!(admitted.iter().all(|e| e.owner == guest));
    // An id is never taken twice, even before it reaches the queue.
    assert_eq!(
        host.admit_entries(guest, mirrored(&[5])),
        Err(Refusal::DuplicateEntry)
    );

    let theirs = admitted[1].clone();
    let mut queue = mirrored(&[1]);
    queue.extend(admitted);
    host.mirror(queue, 0, playing(1, 0, 1));
    // An id the host's queue already shows is not a guest's to take.
    assert_eq!(
        host.admit_entries(guest, mirrored(&[1])),
        Err(Refusal::DuplicateEntry)
    );
    let owners: Vec<ParticipantId> = host.state().queue().iter().map(|e| e.owner).collect();
    assert_eq!(owners, vec![me, guest, guest]);

    // Their owner or the host take them out; another guest does not.
    assert_eq!(host.may_remove(guest, guest), Ok(()));
    assert_eq!(host.may_remove(me, guest), Ok(()));
    let (other, _) = host.admit("Kim").unwrap();
    assert_eq!(host.may_remove(other, guest), Err(Refusal::NotAllowed));

    // Once the owner has left, a stale entry of theirs is the host's.
    host.handle(guest, Action::Leave, 2).unwrap();
    assert_eq!(theirs.owner, guest);
    host.mirror(vec![entry(1), theirs], 0, playing(1, 0, 3));
    assert!(host.state().queue().iter().all(|e| e.owner == me));
    assert_eq!(
        host.admit_entries(guest, mirrored(&[7])),
        Err(Refusal::UnknownParticipant)
    );
}

#[test]
fn the_hosts_transition_reaches_the_guests_once() {
    let (mut host, _, _) = session();
    let mut replica = Replica::from_snapshot(host.snapshot()).unwrap();
    host.mirror(mirrored(&[1, 2]), 0, playing(1, 0, 1));
    let transition = Transition {
        gapless: true,
        crossfade_ms: 5_000,
        smart: true,
        automix: false,
        next: Some(NextTransition {
            after: id(1),
            entry: Some(id(2)),
            crossfade_ms: 3_000,
            same_album: false,
            automix_fade: Some((170_000_000, 175_000_000)),
        }),
    };
    let ops = host.set_transition(transition);
    assert_eq!(ops.len(), 1);
    assert!(host.set_transition(transition).is_empty());
    let CatchUp::Ops(missed) = host.catch_up(replica.seq()) else {
        panic!("the replica is a few ops behind");
    };
    for op in &missed {
        replica.apply(op).unwrap();
    }
    assert_eq!(replica.state().transition(), transition);

    // Prepared after an entry the queue no longer has: only the settings.
    host.mirror(mirrored(&[2]), 0, playing(2, 0, 2));
    host.set_transition(transition);
    assert_eq!(host.state().transition().next, None);
    assert_eq!(host.state().transition().crossfade_ms, 5_000);

    // A next entry taken out of the queue is not named.
    host.mirror(mirrored(&[1, 3]), 0, playing(1, 0, 1));
    host.set_transition(transition);
    let next = host.state().transition().next.expect("prepared after 1");
    assert_eq!(next.entry, None);

    // Nor once named, when it goes out of the queue afterwards: the replica
    // forgets it along with the host.
    host.mirror(mirrored(&[1, 2]), 0, playing(1, 0, 1));
    host.set_transition(transition);
    let mut replica = Replica::from_snapshot(host.snapshot()).unwrap();
    assert_eq!(
        replica.state().transition().next.and_then(|n| n.entry),
        Some(id(2))
    );
    let seq = replica.seq();
    host.mirror(mirrored(&[1]), 0, playing(1, 0, 1));
    let CatchUp::Ops(missed) = host.catch_up(seq) else {
        panic!("the replica is a few ops behind");
    };
    for op in &missed {
        replica.apply(op).unwrap();
    }
    for transition in [host.state().transition(), replica.state().transition()] {
        let next = transition.next.expect("still prepared after 1");
        assert_eq!(next.entry, None);
    }
}
