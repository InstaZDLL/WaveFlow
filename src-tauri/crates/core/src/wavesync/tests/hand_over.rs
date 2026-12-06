//! A host handing its session to a guest (lot 7).

use super::*;

/// A session hosted by `p1`, with the guests `p2` and `p3`.
fn three() -> (Host, ParticipantId, ParticipantId, ParticipantId) {
    let (mut host, me, x) = session();
    let (g, _) = host.admit("Kim").unwrap();
    (host, me, x, g)
}

#[test]
fn the_guest_handed_the_session_hosts_it_and_the_old_host_leaves() {
    let (mut host, me, x, g) = three();
    add(&mut host, me, &[1, 2]);
    add(&mut host, x, &[3]);
    add(&mut host, g, &[4]);
    host.handle(me, Action::Play { entry: None }, 0).unwrap();
    let mut x_replica = Replica::from_snapshot(host.snapshot()).unwrap();
    let mut g_replica = Replica::from_snapshot(host.snapshot()).unwrap();

    let ops = host.hand_over(x).unwrap();
    assert_eq!(
        ops[0].op,
        Op::HostChanged { participant: x },
        "the new host is named first"
    );
    for op in &ops {
        x_replica.apply(op).unwrap();
        g_replica.apply(op).unwrap();
    }
    let state = x_replica.state();
    assert_eq!(state.participant(x).unwrap().role, Role::Host);
    assert!(
        state.participant(me).is_none(),
        "the old host is gone, as a guest leaving is"
    );
    // Its track playing finishes; the one it had still to play went with it.
    assert_eq!(ids(state.queue()), vec![id(1), id(3), id(4)]);
    assert_eq!(state.current().map(|e| e.id), Some(id(1)));
    assert_eq!(g_replica.state(), x_replica.state());

    // Nothing more is taken from the old host, nor made by it.
    assert_eq!(
        host.handle(me, Action::Next, 10),
        Err(Refusal::SessionEnded)
    );
    let seq = host.seq();
    assert!(host.connection_lost(g).is_empty());
    assert!(host.mirror(Vec::new(), 0, host.state().anchor()).is_empty());
    assert_eq!(host.seq(), seq);
    assert_eq!(host.hand_over(g), Err(Refusal::SessionEnded));
    assert!(host.end().is_empty(), "the session goes on elsewhere");

    // The new host goes on from the same sequence.
    let next = host.next_participant();
    let snapshot = Snapshot {
        seq: x_replica.seq(),
        state: x_replica.state().clone(),
    };
    let mut new = Host::take_over(snapshot, x, next, host.revoked()).unwrap();
    assert_eq!(new.host_id(), x);
    assert_eq!(new.seq(), host.seq());
    assert_eq!(new.catch_up(g_replica.seq()), CatchUp::UpToDate);
    assert!(
        matches!(new.catch_up(g_replica.seq() - 1), CatchUp::Snapshot(_)),
        "the old host's log did not come along"
    );

    // The other guest comes back to it with the seq it stands at.
    let (catch_up, back) = new.resume(g, g_replica.seq()).unwrap();
    assert_eq!(catch_up, CatchUp::UpToDate);
    for op in &back {
        g_replica.apply(op).unwrap();
    }
    assert_eq!(g_replica.state(), new.state());

    // The new host's player goes on, and a guest's control goes through it.
    new.handle(g, Action::Pause, 20).unwrap_err();
    new.handle(x, Action::Next, 20).unwrap();
    assert_eq!(new.state().current().map(|e| e.id), Some(id(3)));

    // A newcomer never gets the number of someone who left.
    let (newcomer, _) = new.admit("Lou").unwrap();
    assert!(newcomer.0 >= next, "{newcomer:?}");
    assert_ne!(newcomer, me);
}

#[test]
fn only_a_present_guest_is_handed_the_session() {
    let (mut host, me, x, g) = three();
    assert_eq!(host.hand_over(me), Err(Refusal::NotAllowed));
    assert_eq!(
        host.hand_over(ParticipantId(42)),
        Err(Refusal::UnknownParticipant)
    );
    host.connection_lost(g);
    assert_eq!(
        host.hand_over(g),
        Err(Refusal::NotAllowed),
        "a guest away cannot take it"
    );
    host.end();
    assert_eq!(host.hand_over(x), Err(Refusal::SessionEnded));
}

#[test]
fn a_session_is_taken_over_only_by_the_host_it_names() {
    let (mut host, me, x, _) = three();
    let before = host.snapshot();
    assert_eq!(
        Host::take_over(before.clone(), x, 9, []).map(|_| ()),
        Err(Refusal::NotAllowed),
        "a guest the old host did not hand it to"
    );
    assert_eq!(
        Host::take_over(before.clone(), ParticipantId(42), 9, []).map(|_| ()),
        Err(Refusal::UnknownParticipant)
    );
    assert!(Host::take_over(before, me, 9, []).is_ok());
    host.end();
    assert_eq!(
        Host::take_over(host.snapshot(), me, 9, []).map(|_| ()),
        Err(Refusal::SessionEnded)
    );
}

#[test]
fn a_replica_refuses_a_change_of_host_that_cannot_be() {
    let (host, me, x, _) = three();
    let mut state = host.state().clone();
    assert_eq!(
        state.apply(&Op::HostChanged { participant: me }),
        Err(ApplyError::HostCannotChange),
        "already the host"
    );
    assert_eq!(
        state.apply(&Op::HostChanged {
            participant: ParticipantId(42)
        }),
        Err(ApplyError::UnknownParticipant)
    );
    state.apply(&Op::HostChanged { participant: x }).unwrap();
    assert_eq!(state.participant(me).unwrap().role, Role::Guest);
    assert_eq!(state.participant(x).unwrap().role, Role::Host);
    assert_eq!(state.check(), Ok(()), "one host still");
}

#[test]
fn an_id_revoked_before_the_hand_over_is_never_taken_again() {
    let (mut host, _, x, g) = three();
    add(&mut host, g, &[1, 2]);
    host.handle(g, Action::Remove { entry: id(2) }, 10).unwrap();
    assert_eq!(host.revoked(), vec![id(2)], "what is queued is not revoked");
    let mut replica = Replica::from_snapshot(host.snapshot()).unwrap();
    for op in &host.hand_over(x).unwrap() {
        replica.apply(op).unwrap();
    }
    let snapshot = Snapshot {
        seq: replica.seq(),
        state: replica.state().clone(),
    };
    let mut new = Host::take_over(snapshot, x, host.next_participant(), host.revoked()).unwrap();
    for n in [1, 2] {
        assert_eq!(
            new.handle(
                g,
                Action::Add {
                    entries: vec![entry(n)],
                    position: Position::End,
                },
                20,
            ),
            Err(Refusal::DuplicateEntry),
            "entry {n}"
        );
    }
}

#[test]
fn a_session_with_too_many_revoked_ids_is_not_handed_over() {
    let (mut host, me, x, g) = three();
    // Revoked up to the limit, one of the host's own still to come: its
    // departure would revoke one more.
    for n in 0..MAX_REVOKED_HANDED {
        let mut e = entry(0);
        let [a, b, c, d, ..] = (n as u64).to_le_bytes();
        e.id = EntryId::from_bytes([a, b, c, d, 0xee, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        host.handle(
            g,
            Action::Add {
                entries: vec![e.clone()],
                position: Position::End,
            },
            1,
        )
        .unwrap();
        host.handle(g, Action::Remove { entry: e.id }, 1).unwrap();
    }
    assert_eq!(host.revoked().len(), MAX_REVOKED_HANDED);
    add(&mut host, me, &[1, 2]);
    host.handle(me, Action::Play { entry: None }, 2).unwrap();
    assert_eq!(host.hand_over(x), Err(Refusal::NotAllowed));
    assert_eq!(
        host.state().participant(me).unwrap().role,
        Role::Host,
        "nothing changed"
    );

    // At the limit with nothing of the host's still to come (its last
    // entry playing, which goes on), it is.
    host.handle(me, Action::Next, 3).unwrap();
    assert_eq!(host.state().current().map(|e| e.id), Some(id(2)));
    assert!(host.hand_over(x).is_ok());
    assert_eq!(host.revoked().len(), MAX_REVOKED_HANDED);
}

/// A session hosted by `me` for an hour, its first entry playing, handed
/// to `x`: the new host and the other guest's replica, as of the hand-over.
fn handed_after_an_hour() -> (Host, Replica, ParticipantId) {
    let (mut host, me, x, g) = three();
    add(&mut host, x, &[1, 2, 3]);
    host.handle(me, Action::Play { entry: None }, 3_600_000)
        .unwrap();
    let mut g_replica = Replica::from_snapshot(host.snapshot()).unwrap();
    let mut x_replica = Replica::from_snapshot(host.snapshot()).unwrap();
    for op in &host.hand_over(x).unwrap() {
        x_replica.apply(op).unwrap();
        g_replica.apply(op).unwrap();
    }
    let snapshot = Snapshot {
        seq: x_replica.seq(),
        state: x_replica.state().clone(),
    };
    let new = Host::take_over(snapshot, x, host.next_participant(), host.revoked()).unwrap();
    (new, g_replica, g)
}

#[test]
fn the_new_host_restarts_the_clock_before_a_guest_comes_back() {
    let (mut new, mut g_replica, g) = handed_after_an_hour();
    assert_eq!(
        new.state().anchor().at_ms,
        3_600_000,
        "the old host's clock, which the new one does not share"
    );
    // The new host's player is 42 s into the entry, its clock just started.
    let ops = new.restart_clock(Anchor {
        entry: Some(id(1)),
        position_ms: 42_000,
        at_ms: 5,
        playing: true,
    });
    assert_eq!(ops.len(), 1);

    // The guest coming back finds it first, in the new clock.
    let (catch_up, back) = new.resume(g, g_replica.seq()).unwrap();
    let CatchUp::Ops(missed) = catch_up else {
        panic!("the restart is in the log: {catch_up:?}");
    };
    for op in missed.iter().chain(&back) {
        g_replica.apply(op).unwrap();
    }
    assert_eq!(g_replica.state(), new.state());
    let anchor = g_replica.state().anchor();
    assert_eq!(anchor.entry, Some(id(1)));
    assert_eq!(anchor.position_at(1_005), 43_000, "it plays on from there");
}

#[test]
fn the_clock_restarts_on_the_entry_the_new_hosts_player_went_on_to() {
    let (mut new, _, _) = handed_after_an_hour();
    new.restart_clock(Anchor {
        entry: Some(id(2)),
        position_ms: 999_999,
        at_ms: 5,
        playing: true,
    });
    assert_eq!(new.state().current().map(|e| e.id), Some(id(2)));
    assert_eq!(
        new.state().anchor().position_ms,
        180_000,
        "never past the entry's end"
    );
}

#[test]
fn the_clock_restarts_on_nothing_when_the_player_holds_nothing_of_the_queue() {
    let (mut new, _, _) = handed_after_an_hour();
    let cursor = new.state().cursor();
    for held in [None, Some(id(9))] {
        new.restart_clock(Anchor {
            entry: held,
            position_ms: 1_000,
            at_ms: 5,
            playing: true,
        });
        assert_eq!(new.state().cursor(), cursor, "{held:?}");
        assert_eq!(new.state().anchor(), Anchor::idle(5), "{held:?}");
    }
}

#[test]
fn a_hand_over_with_more_revoked_ids_than_a_host_sends_is_refused() {
    let (mut host, _, x, _) = three();
    let mut replica = Replica::from_snapshot(host.snapshot()).unwrap();
    for op in &host.hand_over(x).unwrap() {
        replica.apply(op).unwrap();
    }
    let snapshot = Snapshot {
        seq: replica.seq(),
        state: replica.state().clone(),
    };
    let revoked = |n: usize| {
        (0..n).map(|n| {
            let [a, b, c, d, ..] = (n as u64).to_le_bytes();
            EntryId::from_bytes([a, b, c, d, 0xee, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
        })
    };
    let next = host.next_participant();
    assert!(Host::take_over(snapshot.clone(), x, next, revoked(MAX_REVOKED_HANDED)).is_ok());
    assert_eq!(
        Host::take_over(snapshot, x, next, revoked(MAX_REVOKED_HANDED + 1)).err(),
        Some(Refusal::NotAllowed)
    );
}

#[test]
fn a_host_taken_over_at_the_last_number_lets_no_one_else_in() {
    let (mut host, _, x, _) = three();
    let mut replica = Replica::from_snapshot(host.snapshot()).unwrap();
    for op in &host.hand_over(x).unwrap() {
        replica.apply(op).unwrap();
    }
    let snapshot = Snapshot {
        seq: replica.seq(),
        state: replica.state().clone(),
    };
    // The last number is never given: the one after it would wrap round.
    let mut new = Host::take_over(snapshot, x, u32::MAX - 1, []).unwrap();
    let (last, _) = new.admit("Lou").unwrap();
    assert_eq!(last, ParticipantId(u32::MAX - 1));
    assert_eq!(new.admit("Sam").err(), Some(Refusal::SessionFull));
    assert_eq!(new.state().participant(last).unwrap().name, "Lou");
}
