use waveflow_core::playback::channels::ChannelLayout;
use waveflow_core::playback::fan_out::{Blocked, Choices};

use super::stream::ExtraStream;
use super::{Copied, ExtraOutputs, MainCopy, OutputState, Snapshot};

/// The rules with nothing opened: supported, and no worker.
fn outputs() -> std::sync::Arc<ExtraOutputs> {
    ExtraOutputs::for_test()
}

fn devices(selected: &[&str]) -> Choices {
    let rows: Vec<String> = ["cable", "speakers", "tv"]
        .iter()
        .map(|id| {
            format!(
                r#"{{"id": "{id}", "name": "{id}", "selected": {}}}"#,
                selected.contains(id)
            )
        })
        .collect();
    Choices::parse(&format!("[{}]", rows.join(",")))
}

/// What a command does with profile 1's devices and the switch: off is
/// its own call, everything else comes with the devices.
fn apply(outputs: &std::sync::Arc<ExtraOutputs>, choices: Option<Choices>, enabled: Option<bool>) {
    if (choices.is_none(), enabled) == (true, Some(false)) {
        return outputs.turn_off();
    }
    let choices = choices.unwrap_or_else(|| outputs.lock().choices.clone());
    outputs.apply_for(1, choices, enabled, outputs.offs());
}

fn state_of(snapshot: &Snapshot, id: &str) -> OutputState {
    snapshot
        .outputs
        .iter()
        .find(|output| output.id == id)
        .map(|output| output.state)
        .expect("a device of the profile")
}

/// A main output's stream opening on `device`, as its thread reports it.
fn open_main(outputs: &std::sync::Arc<ExtraOutputs>, device: &str) -> u64 {
    let (pending, _copy) = outputs.new_main();
    outputs.main_opened(
        pending,
        48_000,
        ChannelLayout::from_count(2),
        Some(device.to_string()),
    )
}

#[test]
fn a_launch_and_a_profile_switch_leave_them_off() {
    let outputs = outputs();
    // A launch: the profile's devices come back, selected as they were, and
    // nothing plays.
    outputs.load_profile(1, devices(&["cable"]));
    let snapshot = outputs.snapshot();
    assert!(!snapshot.enabled);
    assert!(snapshot
        .outputs
        .iter()
        .any(|o| o.id == "cable" && o.selected));
    assert_eq!(state_of(&snapshot, "cable"), OutputState::Off);

    apply(&outputs, None, Some(true));
    assert!(outputs.snapshot().enabled);
    // The same profile read again (a window reading the player's state)
    // turns nothing off.
    outputs.load_profile(1, devices(&[]));
    let snapshot = outputs.snapshot();
    assert!(snapshot.enabled);
    assert!(snapshot
        .outputs
        .iter()
        .any(|o| o.id == "cable" && o.selected));

    // Another profile: its own devices, and the switch off.
    outputs.load_profile(2, devices(&["tv"]));
    let snapshot = outputs.snapshot();
    assert!(!snapshot.enabled);
    assert!(snapshot.outputs.iter().any(|o| o.id == "tv" && o.selected));
    assert!(!snapshot
        .outputs
        .iter()
        .any(|o| o.id == "cable" && o.selected));
    // And back to the first one: off again, whatever it was when it was left.
    outputs.load_profile(1, devices(&["cable"]));
    assert!(!outputs.snapshot().enabled);
}

#[test]
fn the_switch_needs_a_device_to_stay_on() {
    let outputs = outputs();
    outputs.load_profile(1, devices(&[]));
    apply(&outputs, None, Some(true));
    assert!(!outputs.snapshot().enabled);
    apply(&outputs, Some(devices(&["cable", "tv"])), Some(true));
    assert!(outputs.snapshot().enabled);
    // One deselected: still on. The last one: off.
    apply(&outputs, Some(devices(&["tv"])), None);
    assert!(outputs.snapshot().enabled);
    apply(&outputs, Some(devices(&[])), None);
    assert!(!outputs.snapshot().enabled);
    // Selecting one again does not turn them on: only the switch does.
    apply(&outputs, Some(devices(&["tv"])), None);
    assert!(!outputs.snapshot().enabled);
}

#[test]
fn off_is_heard_at_once_whatever_the_worker_is_doing() {
    let outputs = outputs();
    outputs.load_profile(1, devices(&["cable"]));
    // Nothing is copied while they are off.
    assert_eq!(outputs.copy_level(1.0), 0.0);
    apply(&outputs, None, Some(true));
    assert_eq!(outputs.copy_level(1.0), 1.0);
    // Each way of stopping them silences the copy in the call itself.
    apply(&outputs, None, Some(false));
    assert_eq!(outputs.copy_level(1.0), 0.0);
    apply(&outputs, None, Some(true));
    outputs.before_exclusive_open();
    assert_eq!(outputs.copy_level(1.0), 0.0);
    outputs.main_mode(Some((false, false)));
    assert_eq!(outputs.copy_level(1.0), 1.0);
    apply(&outputs, Some(devices(&[])), None);
    assert_eq!(outputs.copy_level(1.0), 0.0);
}

#[test]
fn a_profile_that_is_left_takes_its_outputs_with_it() {
    let outputs = outputs();
    outputs.load_profile(1, devices(&["cable"]));
    apply(&outputs, None, Some(true));
    // The switch starts: off before the next profile is there.
    outputs.profile_left();
    assert!(!outputs.snapshot().enabled);
    assert_eq!(outputs.copy_level(1.0), 0.0);
    // A switch that failed and came back to the same profile: off still.
    outputs.load_profile(1, devices(&["cable"]));
    assert!(!outputs.snapshot().enabled);
}

#[test]
fn a_system_that_cannot_open_a_second_device_never_turns_them_on() {
    let outputs = ExtraOutputs::with(false, false);
    outputs.load_profile(1, devices(&["cable"]));
    apply(&outputs, None, Some(true));
    let snapshot = outputs.snapshot();
    assert!(!snapshot.supported);
    assert!(!snapshot.enabled);
}

#[test]
fn an_output_that_owns_its_device_blocks_them_and_gives_them_back() {
    let outputs = outputs();
    outputs.load_profile(1, devices(&["cable"]));
    apply(&outputs, None, Some(true));
    open_main(&outputs, "headphones");
    assert_eq!(outputs.snapshot().blocked, None);
    assert_eq!(
        state_of(&outputs.snapshot(), "cable"),
        OutputState::Starting
    );

    // An exclusive open: closed from before it is tried, whatever comes of
    // it.
    outputs.before_exclusive_open();
    assert_eq!(state_of(&outputs.snapshot(), "cable"), OutputState::Off);
    outputs.main_mode(Some((true, false)));
    let snapshot = outputs.snapshot();
    assert_eq!(snapshot.blocked, Some(Blocked::Exclusive));
    assert_eq!(state_of(&snapshot, "cable"), OutputState::Off);
    // The switch is still the session's: nothing was turned off.
    assert!(snapshot.enabled);

    // A DoP track, then a track on a shared stream again.
    outputs.before_exclusive_open();
    outputs.main_mode(Some((true, true)));
    assert_eq!(outputs.snapshot().blocked, Some(Blocked::Dop));
    outputs.main_mode(Some((false, false)));
    let snapshot = outputs.snapshot();
    assert_eq!(snapshot.blocked, None);
    assert!(snapshot.enabled);
    assert_eq!(state_of(&snapshot, "cable"), OutputState::Starting);
}

#[test]
fn an_exclusive_open_that_is_refused_blocks_nothing() {
    let outputs = outputs();
    outputs.load_profile(1, devices(&["cable"]));
    apply(&outputs, None, Some(true));
    // Asked for exclusive, opened shared: the fallback every backend has.
    outputs.before_exclusive_open();
    outputs.main_mode(Some((false, false)));
    assert_eq!(outputs.snapshot().blocked, None);
    // An open that failed altogether leaves what blocked them as it was.
    outputs.main_mode(Some((true, false)));
    outputs.before_exclusive_open();
    outputs.main_mode(None);
    assert_eq!(outputs.snapshot().blocked, Some(Blocked::Exclusive));
}

#[test]
fn a_main_output_that_closes_after_the_next_one_opened_changes_nothing() {
    let outputs = outputs();
    let first = open_main(&outputs, "headphones");
    // A rebuild opens the next stream before it closes the last.
    let second = open_main(&outputs, "speakers");
    assert_ne!(first, second);
    outputs.main_closed(first);
    assert_eq!(
        outputs.lock().main.as_ref().map(|main| main.id),
        Some(second)
    );
    outputs.main_closed(second);
    assert!(outputs.lock().main.is_none());
}

#[test]
fn the_copy_follows_the_mute_and_the_sleep_fade_only() {
    let outputs = outputs();
    outputs.load_profile(1, devices(&["cable"]));
    apply(&outputs, None, Some(true));
    assert_eq!(outputs.copy_level(1.0), 1.0);
    // Any volume but zero is the main output's own business.
    assert_eq!(outputs.copy_level(0.02), 1.0);
    assert_eq!(outputs.copy_level(0.0), 0.0);
    outputs.set_fade(0.25);
    assert_eq!(outputs.copy_level(0.8), 0.25);
    outputs.set_fade(7.0);
    assert_eq!(outputs.copy_level(0.8), 1.0);
}

#[test]
fn an_order_to_turn_them_on_given_before_they_were_turned_off_does_nothing() {
    let outputs = outputs();
    outputs.load_profile(1, devices(&["cable"]));
    // On is asked for, and waits for its devices to be read.
    let asked_at = outputs.offs();
    // Off is asked for meanwhile, and is heard at once.
    outputs.turn_off();
    assert_eq!(outputs.copy_level(1.0), 0.0);
    // The first order arrives: its devices are taken, the switch is not.
    outputs.apply_for(1, devices(&["cable", "tv"]), Some(true), asked_at);
    let snapshot = outputs.snapshot();
    assert!(!snapshot.enabled);
    assert_eq!(outputs.copy_level(1.0), 0.0);
    assert!(snapshot.outputs.iter().any(|o| o.id == "tv" && o.selected));
    // One given after the last off turns them on.
    apply(&outputs, None, Some(true));
    assert!(outputs.snapshot().enabled);
    // A device adjusted from then on carries no count, and moves no switch.
    outputs.apply_for(1, devices(&["cable", "tv"]), None, 0);
    assert!(outputs.snapshot().enabled);
    // And so with a profile that was left in between.
    let asked_at = outputs.offs();
    outputs.profile_left();
    outputs.apply_for(1, devices(&["cable"]), Some(true), asked_at);
    assert!(!outputs.snapshot().enabled);
}

#[test]
fn devices_that_could_not_be_read_are_read_again() {
    let outputs = outputs();
    // Another profile's row cannot be read: nothing of the last one stays,
    // and the profile is not taken as loaded.
    outputs.load_profile(1, devices(&["cable"]));
    apply(&outputs, None, Some(true));
    outputs.load_failed(2);
    let snapshot = outputs.snapshot();
    assert!(!snapshot.enabled && snapshot.outputs.is_empty());
    assert_eq!(outputs.copy_level(1.0), 0.0);
    // So the next restore, which reads it, brings its devices.
    outputs.load_profile(2, devices(&["tv"]));
    assert!(outputs
        .snapshot()
        .outputs
        .iter()
        .any(|o| o.id == "tv" && o.selected));

    // The same profile read again and failing changes nothing: neither
    // its devices nor the switch.
    outputs.apply_for(2, devices(&["tv"]), Some(true), outputs.offs());
    outputs.load_failed(2);
    let snapshot = outputs.snapshot();
    assert!(snapshot.enabled);
    assert!(snapshot.outputs.iter().any(|o| o.id == "tv" && o.selected));
}

/// A worker's own state, and what its passes opened.
struct Worker {
    open: Vec<ExtraStream>,
    copied: Option<Copied>,
    not_before: Vec<(String, std::time::Instant)>,
}

impl Worker {
    fn new() -> Self {
        Self {
            open: Vec::new(),
            copied: None,
            not_before: Vec::new(),
        }
    }

    /// One pass, with `during` run in place of each open, once the device
    /// it is for is known. Returns the devices it opened and whether
    /// another pass is due at once.
    fn pass(
        &mut self,
        outputs: &ExtraOutputs,
        mut during: impl FnMut(&str) -> Result<(), String>,
    ) -> (Vec<String>, bool) {
        let mut opened = Vec::new();
        let mut opener = |id: &str, delay_ms: u32| {
            opened.push(id.to_string());
            during(id).map(|()| ExtraStream::without_a_device(id, delay_ms))
        };
        let pass = outputs.reconcile(
            &mut self.open,
            &mut self.copied,
            &mut self.not_before,
            &mut opener,
        );
        (opened, pass.again)
    }

    fn close(self) {
        self.open.into_iter().for_each(ExtraStream::stop);
    }
}

/// The gain the open output `id` was last given.
fn gain_of(outputs: &ExtraOutputs, id: &str) -> Option<f32> {
    outputs
        .lock()
        .controls
        .iter()
        .find(|(of, _)| of == id)
        .map(|(_, controls)| controls.gain())
}

#[test]
fn a_pass_opens_one_device_after_it_has_served_the_open_ones() {
    let outputs = outputs();
    outputs.load_profile(1, devices(&["cable", "tv"]));
    apply(&outputs, None, Some(true));
    let (pending, copy) = outputs.new_main();
    let mut copy: MainCopy = copy;
    outputs.main_opened(
        pending,
        48_000,
        ChannelLayout::from_count(2),
        Some("headphones".into()),
    );
    let mut worker = Worker::new();

    // The first pass opens one device and asks for the next pass at once.
    let (opened, again) = worker.pass(&outputs, |_| Ok(()));
    assert_eq!(opened, ["cable"]);
    assert!(again);
    // Not served yet: it plays nothing until the pass that follows.
    assert!(copy.writer().is_none());

    // The second one serves it before it opens the other: by the time that
    // driver is waited on, the first output has its history and its volume.
    let mut served = None;
    let (opened, again) = worker.pass(&outputs, |_| {
        served = Some((copy.writer().is_some(), gain_of(&outputs, "cable")));
        Ok(())
    });
    assert_eq!(opened, ["tv"]);
    assert_eq!(served, Some((true, Some(1.0))));
    assert!(again);

    // Both are open: nothing more to open, and no pass is due.
    let (opened, again) = worker.pass(&outputs, |_| Ok(()));
    assert!(opened.is_empty() && !again);
    assert_eq!(gain_of(&outputs, "tv"), Some(1.0));
    let snapshot = outputs.snapshot();
    assert_eq!(state_of(&snapshot, "cable"), OutputState::Playing);
    assert_eq!(state_of(&snapshot, "tv"), OutputState::Playing);
    worker.close();
}

#[test]
fn a_device_unticked_while_another_opens_is_not_opened() {
    let outputs = outputs();
    outputs.load_profile(1, devices(&["cable", "tv"]));
    apply(&outputs, None, Some(true));
    open_main(&outputs, "headphones");
    let mut worker = Worker::new();

    // While the first device opens, slowly, the second is unticked.
    let (opened, again) = worker.pass(&outputs, |_| {
        apply(&outputs, Some(devices(&["cable"])), None);
        Ok(())
    });
    assert_eq!(opened, ["cable"]);
    assert!(again);
    // The pass that follows reads the selection again, and leaves it.
    let (opened, again) = worker.pass(&outputs, |_| Ok(()));
    assert!(opened.is_empty() && !again);
    assert_eq!(state_of(&outputs.snapshot(), "tv"), OutputState::Off);
    worker.close();
}

#[test]
fn a_device_that_would_not_open_is_left_alone_for_a_while_and_holds_no_other_up() {
    let outputs = outputs();
    outputs.load_profile(1, devices(&["cable", "tv"]));
    apply(&outputs, None, Some(true));
    open_main(&outputs, "headphones");
    let mut worker = Worker::new();

    let (opened, again) = worker.pass(&outputs, |_| Err("device not connected".into()));
    assert_eq!(opened, ["cable"]);
    assert!(again);
    // The next pass goes on to the other device, and does not try the
    // first again: its wait began when it failed.
    let (opened, again) = worker.pass(&outputs, |_| Ok(()));
    assert_eq!(opened, ["tv"]);
    assert!(again);
    let (opened, again) = worker.pass(&outputs, |_| Ok(()));
    assert!(opened.is_empty() && !again);
    let snapshot = outputs.snapshot();
    assert_eq!(state_of(&snapshot, "cable"), OutputState::Missing);
    assert_eq!(state_of(&snapshot, "tv"), OutputState::Playing);
    let waits = worker.not_before.iter().find(|(id, _)| id == "cable");
    assert!(waits.is_some_and(|(_, until)| {
        let left = until.saturating_duration_since(std::time::Instant::now());
        left > std::time::Duration::from_secs(4) && left <= super::RETRY
    }));
    worker.close();
}

#[test]
fn devices_that_keep_failing_do_not_keep_another_from_its_turn() {
    let outputs = outputs();
    outputs.load_profile(1, devices(&["cable", "speakers", "tv"]));
    apply(&outputs, None, Some(true));
    open_main(&outputs, "headphones");
    let mut worker = Worker::new();

    // The first two fail, each after longer than a device is left alone
    // for: by the time the second has failed, the first may be tried again.
    for expected in ["cable", "speakers"] {
        let (opened, _) = worker.pass(&outputs, |_| Err("no answer".into()));
        assert_eq!(opened, [expected]);
    }
    let (_, until) = worker
        .not_before
        .iter_mut()
        .find(|(id, _)| id == "cable")
        .unwrap();
    *until = std::time::Instant::now();
    // The third, which never failed, comes before the first again.
    let (opened, _) = worker.pass(&outputs, |_| Ok(()));
    assert_eq!(opened, ["tv"]);
    // It opened: nothing is on record for it any more.
    assert!(!worker.not_before.iter().any(|(id, _)| id == "tv"));
    // And then the one whose failure is the oldest.
    let (_, until) = worker
        .not_before
        .iter_mut()
        .find(|(id, _)| id == "speakers")
        .unwrap();
    *until = std::time::Instant::now();
    let (opened, _) = worker.pass(&outputs, |_| Err("no answer".into()));
    assert_eq!(opened, ["cable"]);
    worker.close();
}

#[test]
fn an_off_that_took_its_turn_does_not_undo_a_later_turn_on() {
    let outputs = outputs();
    outputs.load_profile(1, devices(&["cable"]));
    // A reset is saving. A device is ticked and the outputs turned on
    // after it was asked for, and wait for their turn behind it.
    let asked_at = outputs.offs();
    outputs.apply_for(1, devices(&[]), Some(false), 0);
    outputs.apply_for(1, devices(&["cable"]), None, 0);
    outputs.apply_for(1, devices(&["cable"]), Some(true), asked_at);
    assert!(outputs.snapshot().enabled);
}

#[test]
fn a_device_that_is_away_stays_missing_while_it_is_tried_again() {
    let outputs = outputs();
    outputs.load_profile(1, devices(&["cable"]));
    apply(&outputs, None, Some(true));
    open_main(&outputs, "headphones");
    let mut worker = Worker::new();
    let announced = || outputs.announced.load(std::sync::atomic::Ordering::Relaxed);

    // Never tried: starting. It fails, and the pass that follows says so.
    let (opened, _) = worker.pass(&outputs, |_| Err("device not connected".into()));
    assert_eq!(opened, ["cable"]);
    assert_eq!(
        state_of(&outputs.snapshot(), "cable"),
        OutputState::Starting
    );
    worker.pass(&outputs, |_| Ok(()));
    assert_eq!(state_of(&outputs.snapshot(), "cable"), OutputState::Missing);

    // Its wait is over and it is tried again, twice, and fails each time:
    // missing all along, the pass that opens it included, and the windows
    // are told of nothing.
    let told = announced();
    for _ in 0..2 {
        worker.not_before[0].1 = std::time::Instant::now();
        let mut shown = None;
        let (opened, _) = worker.pass(&outputs, |_| {
            shown = Some(state_of(&outputs.snapshot(), "cable"));
            Err("device not connected".into())
        });
        assert_eq!(opened, ["cable"]);
        assert_eq!(shown, Some(OutputState::Missing));
        let (opened, _) = worker.pass(&outputs, |_| Ok(()));
        assert!(opened.is_empty());
        assert_eq!(state_of(&outputs.snapshot(), "cable"), OutputState::Missing);
    }
    assert_eq!(announced(), told);

    // It comes back: playing, and told once.
    worker.not_before[0].1 = std::time::Instant::now();
    worker.pass(&outputs, |_| Ok(()));
    worker.pass(&outputs, |_| Ok(()));
    assert_eq!(state_of(&outputs.snapshot(), "cable"), OutputState::Playing);
    assert_eq!(announced(), told + 1);
    worker.close();
}
