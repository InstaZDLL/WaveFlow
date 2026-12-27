use waveflow_core::playback::channels::ChannelLayout;
use waveflow_core::playback::fan_out::{Blocked, Choices};

use super::{ExtraOutputs, OutputState, Snapshot};

/// The rules with nothing opened: supported, and no worker.
fn outputs() -> std::sync::Arc<ExtraOutputs> {
    ExtraOutputs::with(true, false)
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

    outputs.apply(None, Some(true));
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
    outputs.apply(None, Some(true));
    assert!(!outputs.snapshot().enabled);
    outputs.apply(Some(devices(&["cable", "tv"])), Some(true));
    assert!(outputs.snapshot().enabled);
    // One deselected: still on. The last one: off.
    outputs.apply(Some(devices(&["tv"])), None);
    assert!(outputs.snapshot().enabled);
    outputs.apply(Some(devices(&[])), None);
    assert!(!outputs.snapshot().enabled);
    // Selecting one again does not turn them on: only the switch does.
    outputs.apply(Some(devices(&["tv"])), None);
    assert!(!outputs.snapshot().enabled);
}

#[test]
fn off_is_heard_at_once_whatever_the_worker_is_doing() {
    let outputs = outputs();
    outputs.load_profile(1, devices(&["cable"]));
    // Nothing is copied while they are off.
    assert_eq!(outputs.copy_level(1.0), 0.0);
    outputs.apply(None, Some(true));
    assert_eq!(outputs.copy_level(1.0), 1.0);
    // Each way of stopping them silences the copy in the call itself.
    outputs.apply(None, Some(false));
    assert_eq!(outputs.copy_level(1.0), 0.0);
    outputs.apply(None, Some(true));
    outputs.before_exclusive_open();
    assert_eq!(outputs.copy_level(1.0), 0.0);
    outputs.main_mode(Some((false, false)));
    assert_eq!(outputs.copy_level(1.0), 1.0);
    outputs.apply(Some(devices(&[])), None);
    assert_eq!(outputs.copy_level(1.0), 0.0);
}

#[test]
fn a_profile_that_is_left_takes_its_outputs_with_it() {
    let outputs = outputs();
    outputs.load_profile(1, devices(&["cable"]));
    outputs.apply(None, Some(true));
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
    outputs.apply(None, Some(true));
    let snapshot = outputs.snapshot();
    assert!(!snapshot.supported);
    assert!(!snapshot.enabled);
}

#[test]
fn an_output_that_owns_its_device_blocks_them_and_gives_them_back() {
    let outputs = outputs();
    outputs.load_profile(1, devices(&["cable"]));
    outputs.apply(None, Some(true));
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
    outputs.apply(None, Some(true));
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
    outputs.apply(None, Some(true));
    assert_eq!(outputs.copy_level(1.0), 1.0);
    // Any volume but zero is the main output's own business.
    assert_eq!(outputs.copy_level(0.02), 1.0);
    assert_eq!(outputs.copy_level(0.0), 0.0);
    outputs.set_fade(0.25);
    assert_eq!(outputs.copy_level(0.8), 0.25);
    outputs.set_fade(7.0);
    assert_eq!(outputs.copy_level(0.8), 1.0);
}
