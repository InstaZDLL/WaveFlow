//! Holding a follower at its distance from the main output while their two
//! clocks drift apart.
//!
//! The follower measures, once a period, how far it is from where it should
//! be, and this turns the error into a correction of its resampling ratio: a
//! proportional and an integral term, critically damped. The integral ends up
//! holding the clocks' difference, so the error itself settles at zero rather
//! than at the offset a proportional term alone would need.
//!
//! The figures are a trade. A faster loop holds the distance tighter and lets
//! more of the measurement's jitter through as pitch. With [`NATURAL_RAD_S`],
//! two clocks 200 ppm apart part by 0.74 ms at the worst, some ten seconds
//! after the start, and are back together within the minute, while a
//! callback's few milliseconds of jitter move the pitch by a fraction of a
//! cent, where the ear needs about five.

/// Natural frequency of the loop, in radians per second.
const NATURAL_RAD_S: f64 = 0.1;

/// Time constant of the filter the measurement goes through first. Short
/// against the loop, or it would make it ring.
const SMOOTHING_S: f64 = 0.5;

/// The most the ratio is ever bent, either way: 1.7 cents, which nobody
/// hears, and well past what two sound cards differ by (each is usually
/// within 100 ppm). An error this cannot absorb is a jump, not a drift, and
/// is dealt with as one.
pub const MAX_CORRECTION: f64 = 1e-3;

/// The loop's state. One per follower, started again at every
/// resynchronisation except for what it learned of the clocks.
#[derive(Debug, Clone, Default)]
pub struct DriftControl {
    error: Option<f64>,
    /// The clocks' difference as learned so far.
    integral: f64,
}

impl DriftControl {
    /// Take one measurement and return the correction to play the next
    /// period at. `error` is how far behind its place the follower is, in
    /// seconds (positive: too much audio between it and the main output, so
    /// it reads faster), and `dt` how long that period is.
    pub fn update(&mut self, error: f64, dt: f64) -> f64 {
        let smoothed = match self.error {
            None => error,
            Some(prev) => prev + (error - prev) * (dt / (SMOOTHING_S + dt)),
        };
        self.error = Some(smoothed);
        self.integral = (self.integral + NATURAL_RAD_S * NATURAL_RAD_S * smoothed * dt)
            .clamp(-MAX_CORRECTION, MAX_CORRECTION);
        (self.integral + 2.0 * NATURAL_RAD_S * smoothed).clamp(-MAX_CORRECTION, MAX_CORRECTION)
    }

    /// The follower jumped to its place: the error is gone, the clocks'
    /// difference is not.
    pub fn restart(&mut self) {
        self.error = None;
    }

    /// The smoothed error, in seconds.
    pub fn error(&self) -> f64 {
        self.error.unwrap_or(0.0)
    }
}
