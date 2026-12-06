//! A guest coming back after its connection dropped (lot 7).

use super::*;

/// What a replica does with a resumption: the catch-up, then the ops the
/// host broadcast after it.
fn come_back(replica: &mut Replica, catch_up: CatchUp, ops: &[Sequenced]) {
    match catch_up {
        CatchUp::UpToDate => {}
        CatchUp::Ops(missed) => {
            for op in &missed {
                replica.apply(op).unwrap();
            }
        }
        CatchUp::Snapshot(snapshot) => *replica = Replica::from_snapshot(snapshot).unwrap(),
    }
    for op in ops {
        replica.apply(op).unwrap();
    }
}

#[test]
fn a_guest_back_from_a_drop_gets_what_it_missed_and_its_tracks_again() {
    let (mut host, me, guest) = session();
    add(&mut host, me, &[1]);
    add(&mut host, guest, &[2]);
    host.handle(me, Action::Play { entry: None }, 0).unwrap();
    let mut replica = Replica::from_snapshot(host.snapshot()).unwrap();

    // The connection drops: the guest is away and its track is skipped.
    host.connection_lost(guest);
    host.handle(me, Action::Next, 10).unwrap();
    assert_eq!(
        host.state().current(),
        None,
        "the away guest's track is skipped"
    );
    add(&mut host, me, &[3]);
    let missed_from = replica.seq();

    let (catch_up, ops) = host.resume(guest, missed_from).unwrap();
    match &catch_up {
        CatchUp::Ops(missed) => {
            assert_eq!(missed.first().map(|s| s.seq), Some(missed_from + 1));
            assert_eq!(
                missed.last().map(|s| s.seq),
                Some(host.seq() - ops.len() as u64)
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        ops.iter().map(|s| &s.op).collect::<Vec<_>>(),
        vec![&Op::ParticipantStateChanged {
            participant: guest,
            state: ParticipantState::Listening,
        }]
    );
    come_back(&mut replica, catch_up, &ops);
    assert_eq!(replica.state(), host.state());
    assert_eq!(replica.seq(), host.seq());
    assert_eq!(
        host.state().participant(guest).unwrap().state,
        ParticipantState::Listening
    );
    // Its entries can play again.
    add(&mut host, guest, &[4]);
    host.handle(me, Action::Play { entry: Some(id(4)) }, 20)
        .unwrap();
    assert_eq!(host.state().current().map(|e| e.id), Some(id(4)));
}

#[test]
fn a_guest_that_missed_more_than_the_log_starts_again_from_a_snapshot() {
    let (mut host, me, guest) = session();
    let mut replica = Replica::from_snapshot(host.snapshot()).unwrap();
    host.connection_lost(guest);
    for n in 0..=LOG_KEPT as u64 {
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
    let (catch_up, ops) = host.resume(guest, replica.seq()).unwrap();
    assert!(matches!(catch_up, CatchUp::Snapshot(_)), "{catch_up:?}");
    come_back(&mut replica, catch_up, &ops);
    assert_eq!(replica.state(), host.state());
    assert_eq!(replica.seq(), host.seq());
}

/// The host may not have seen the drop yet (a connection that went silent
/// rather than closed): the guest is still listed as listening, so nothing
/// changes but the catch-up.
#[test]
fn a_guest_back_before_the_host_saw_it_go_changes_nothing() {
    let (mut host, me, guest) = session();
    let replica = Replica::from_snapshot(host.snapshot()).unwrap();
    let (catch_up, ops) = host.resume(guest, replica.seq()).unwrap();
    assert_eq!(catch_up, CatchUp::UpToDate);
    assert!(ops.is_empty());
    add(&mut host, me, &[1]);
    let (catch_up, ops) = host.resume(guest, replica.seq()).unwrap();
    assert!(matches!(catch_up, CatchUp::Ops(ref missed) if missed.len() == 1));
    assert!(ops.is_empty());
}

#[test]
fn only_a_guest_still_in_the_session_comes_back() {
    let (mut host, me, guest) = session();
    assert_eq!(host.resume(me, 0).err(), Some(Refusal::NotAllowed));
    assert_eq!(
        host.resume(ParticipantId(42), 0).err(),
        Some(Refusal::UnknownParticipant)
    );

    // Left on purpose: decision 13, not the same participant again.
    host.handle(guest, Action::Leave, 0).unwrap();
    assert_eq!(
        host.resume(guest, 0).err(),
        Some(Refusal::UnknownParticipant)
    );

    // Removed by the host.
    let (other, _) = host.admit("Kim").unwrap();
    host.connection_lost(other);
    host.handle(me, Action::RemoveParticipant { participant: other }, 0)
        .unwrap();
    assert_eq!(
        host.resume(other, 0).err(),
        Some(Refusal::UnknownParticipant)
    );

    // Nobody comes back to a session that is over.
    let (late, _) = host.admit("Lou").unwrap();
    host.connection_lost(late);
    host.end();
    assert_eq!(host.resume(late, 0).err(), Some(Refusal::SessionEnded));
}

/// Each op fits a frame, not every run of them: ops that would come to
/// more than one message are sent as the snapshot, which fits.
#[test]
fn a_catch_up_too_long_for_one_frame_is_a_snapshot() {
    let (mut host, me, guest) = session();
    let replica = Replica::from_snapshot(host.snapshot()).unwrap();
    host.connection_lost(guest);
    add(&mut host, me, &[1, 2, 3]);
    let after = replica.seq();
    let CatchUp::Ops(ops) = host.catch_up(after) else {
        panic!("a short catch-up is the ops");
    };
    let size =
        crate::wavesync::wire::encode(&crate::wavesync::wire::HostMessage::Ops { ops }).len();
    assert!(matches!(host.catch_up_within(after, size), CatchUp::Ops(_)));
    let CatchUp::Snapshot(snapshot) = host.catch_up_within(after, size - 1) else {
        panic!("one byte too many is the snapshot");
    };
    assert_eq!(snapshot.seq, host.seq());
    assert_eq!(&snapshot.state, host.state());
}
