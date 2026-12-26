//! The parametric equalizer: filters whose type, frequency, gain and Q are
//! the user's, with a preamp in front of them.
//!
//! This module is the part that does not depend on a player: the setting
//! itself and its bounds, the filters it becomes at a given sample rate
//! and what they do to a signal ([`chain`]), and the text files such
//! settings travel in ([`text`]). The desktop player's six-band equalizer
//! is another thing, with a chain of its own; the two are never summed.

use serde::{Deserialize, Serialize};

pub mod chain;
pub mod text;

/// The most filters one setting holds.
///
/// The parametric files headphone databases publish carry ten, and the
/// longest layout those tools write is a 31-band third-octave equalizer,
/// so 32 takes every file of the kind whole. It is also what bounds the
/// work on the decoder thread, which runs every filter on every sample of
/// every channel.
pub const MAX_FILTERS: usize = 32;

/// Bounds of a filter's frequency, in Hz: one octave under the audible
/// band, where a rumble filter sits, up to just over it.
pub const FREQ_HZ: (f64, f64) = (10.0, 24_000.0);

/// Bounds of a filter's gain, in dB.
pub const GAIN_DB: (f64, f64) = (-30.0, 30.0);

/// Bounds of a filter's Q. Below, a filter is a level change; above, it
/// rings for longer than a note.
pub const Q: (f64, f64) = (0.1, 30.0);

/// Bounds of a preamp set by hand, in dB.
pub const PREAMP_DB: (f64, f64) = (-40.0, 12.0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterKind {
    /// A bell around the frequency.
    Peaking,
    /// Everything below the frequency.
    LowShelf,
    /// Everything above the frequency.
    HighShelf,
}

/// One filter. For a shelf the frequency is the middle of the slope, where
/// half the gain (in dB) is reached.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EqFilter {
    pub enabled: bool,
    pub kind: FilterKind,
    pub freq_hz: f64,
    pub gain_db: f64,
    pub q: f64,
}

/// The gain ahead of the filters. The value set by hand is kept while the
/// automatic one is in use, so going back to it finds it again.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Preamp {
    pub auto: bool,
    pub db: f64,
}

impl Default for Preamp {
    fn default() -> Self {
        Self {
            auto: true,
            db: 0.0,
        }
    }
}

/// A whole parametric setting. The default has no filter, and leaves the
/// signal untouched.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ParametricEq {
    pub preamp: Preamp,
    pub filters: Vec<EqFilter>,
}

/// A setting the user keeps under a name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EqProfile {
    pub name: String,
    pub setting: ParametricEq,
}

/// `value` within `bounds`, or `None` for one that is not a number.
fn bounded(value: f64, (low, high): (f64, f64)) -> Option<f64> {
    value.is_finite().then(|| value.clamp(low, high))
}

/// Whether `value` is a number inside `bounds`.
fn within(value: f64, (low, high): (f64, f64)) -> bool {
    // A NaN is inside nothing.
    (low..=high).contains(&value)
}

impl ParametricEq {
    /// The setting with everything in bounds, for one that comes from
    /// outside (a command, a stored row): values are brought to the
    /// nearest bound, a filter holding something that is not a number is
    /// dropped, and so is whatever comes after [`MAX_FILTERS`]. The chain
    /// is only ever built from a setting that went through here.
    pub fn sanitized(self) -> Self {
        let preamp = Preamp {
            auto: self.preamp.auto,
            db: bounded(self.preamp.db, PREAMP_DB).unwrap_or(0.0),
        };
        let filters = self
            .filters
            .into_iter()
            .filter_map(|f| {
                Some(EqFilter {
                    freq_hz: bounded(f.freq_hz, FREQ_HZ)?,
                    gain_db: bounded(f.gain_db, GAIN_DB)?,
                    q: bounded(f.q, Q)?,
                    ..f
                })
            })
            .take(MAX_FILTERS)
            .collect();
        Self { preamp, filters }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peak(freq_hz: f64, gain_db: f64, q: f64) -> EqFilter {
        EqFilter {
            enabled: true,
            kind: FilterKind::Peaking,
            freq_hz,
            gain_db,
            q,
        }
    }

    #[test]
    fn a_setting_from_outside_is_brought_into_bounds() {
        let setting = ParametricEq {
            preamp: Preamp {
                auto: false,
                db: f64::NAN,
            },
            filters: vec![
                peak(1.0, 99.0, 0.0),
                peak(f64::INFINITY, 0.0, 1.0),
                peak(1e9, -99.0, 1e9),
            ],
        }
        .sanitized();
        assert_eq!(setting.preamp.db, 0.0);
        assert_eq!(
            setting.filters,
            vec![peak(10.0, 30.0, 0.1), peak(24_000.0, -30.0, 30.0)]
        );
    }

    #[test]
    fn a_setting_holds_no_more_than_its_limit() {
        let setting = ParametricEq {
            preamp: Preamp::default(),
            filters: vec![peak(100.0, 1.0, 1.0); MAX_FILTERS + 5],
        }
        .sanitized();
        assert_eq!(setting.filters.len(), MAX_FILTERS);
    }

    /// The words the frontend and the stored rows spell.
    #[test]
    fn a_setting_is_stored_under_stable_names() {
        let setting = ParametricEq {
            preamp: Preamp {
                auto: false,
                db: -6.5,
            },
            filters: vec![EqFilter {
                kind: FilterKind::LowShelf,
                ..peak(105.0, 5.5, 0.7)
            }],
        };
        let json = serde_json::to_value(&setting).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "preamp": { "auto": false, "db": -6.5 },
                "filters": [{
                    "enabled": true,
                    "kind": "low_shelf",
                    "freq_hz": 105.0,
                    "gain_db": 5.5,
                    "q": 0.7,
                }],
            })
        );
        assert_eq!(
            serde_json::from_value::<ParametricEq>(json).unwrap(),
            setting
        );
    }
}
