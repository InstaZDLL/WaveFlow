use super::*;

#[test]
fn the_fade_goes_from_the_start_volume_to_silence() {
    assert_eq!(fade_volume(0.8, 0), 0.8);
    assert!((fade_volume(0.8, FADE_STEPS / 2) - 0.4).abs() < 1e-6);
    assert_eq!(fade_volume(0.8, FADE_STEPS), 0.0);
    // A step past the end stays silent rather than wrapping around.
    assert_eq!(fade_volume(0.8, FADE_STEPS + 3), 0.0);
}

#[test]
fn the_fade_only_goes_down() {
    let mut last = fade_volume(0.6, 0);
    for step in 1..=FADE_STEPS {
        let volume = fade_volume(0.6, step);
        assert!(volume <= last, "step {step}: {volume} > {last}");
        last = volume;
    }
}

#[test]
fn a_duration_counts_down_to_zero_and_not_below() {
    let now = Instant::now();
    let total = Duration::from_secs(600);
    let mode = Mode::Duration {
        deadline: now + Duration::from_secs(90),
        total,
    };
    assert_eq!(
        status_of(mode, now),
        Status::Duration {
            remaining_ms: 90_000,
            total_ms: 600_000
        }
    );
    assert_eq!(
        status_of(mode, now + Duration::from_secs(120)),
        Status::Duration {
            remaining_ms: 0,
            total_ms: 600_000
        }
    );
}

/// The shape `useSleepTimer` reads: `kind` in kebab case, the two counts
/// in camel case.
#[test]
fn the_status_serializes_as_the_interface_reads_it() {
    let json = |s: Status| serde_json::to_value(s).unwrap();
    assert_eq!(json(Status::Off), serde_json::json!({ "kind": "off" }));
    assert_eq!(
        json(Status::EndOfTrack),
        serde_json::json!({ "kind": "end-of-track" })
    );
    assert_eq!(
        json(Status::Fading),
        serde_json::json!({ "kind": "fading" })
    );
    assert_eq!(
        json(Status::Duration {
            remaining_ms: 5,
            total_ms: 9
        }),
        serde_json::json!({ "kind": "duration", "remainingMs": 5, "totalMs": 9 })
    );
}

#[test]
fn a_duration_is_held_to_what_the_menus_offer() {
    assert_eq!(duration_of(30.0), Duration::from_secs(30 * 60));
    assert_eq!(duration_of(10_000.0), Duration::from_secs(720 * 60));
    assert_eq!(duration_of(-5.0), Duration::from_millis(1));
    assert_eq!(duration_of(f64::NAN), Duration::from_millis(1));
    assert_eq!(duration_of(f64::INFINITY), Duration::from_millis(1));
}
