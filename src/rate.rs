//! How many bits per second the picture may use. The tablet reports once a
//! second how the link is doing; losses or a growing delay lower the rate at
//! once, and it climbs back slowly.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const FLOOR: u32 = 2_500_000;

pub struct Rate {
    now: u32,
    /// Recent round trips; the smallest is the link without a queue.
    trips: VecDeque<f64>,
    /// No increase before this.
    hold: Instant,
}

impl Rate {
    pub fn new(ceiling: u32) -> Rate {
        Rate { now: ceiling, trips: VecDeque::new(), hold: Instant::now() }
    }

    /// `lost` is the lost share of packets (0..1), `trip` the round trip in ms.
    /// Returns the rate to use from now on.
    pub fn report(&mut self, lost: f64, trip: Option<f64>, ceiling: u32, at: Instant) -> u32 {
        let lost = if lost.is_finite() { lost.clamp(0.0, 1.0) } else { 0.0 };
        let mut queue = 0.0;
        if let Some(trip) = trip.filter(|t| t.is_finite() && *t >= 0.0) {
            self.trips.push_back(trip);
            if self.trips.len() > 30 {
                self.trips.pop_front();
            }
            queue = trip - self.trips.iter().copied().fold(f64::INFINITY, f64::min);
        }
        let factor = if lost > 0.10 {
            0.6
        } else if lost > 0.03 || queue > 80.0 {
            0.8
        } else {
            1.0
        };
        if factor < 1.0 {
            self.now = (f64::from(self.now) * factor) as u32;
            self.hold = at + Duration::from_secs(4);
        } else if lost < 0.01 && queue < 30.0 && at >= self.hold {
            self.now = self.now.saturating_add(self.now / 12);
        }
        self.now = self.now.clamp(FLOOR.min(ceiling), ceiling);
        self.now
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOP: u32 = 20_000_000;

    #[test]
    fn losses_lower_the_rate_and_calm_restores_it() {
        let mut rate = Rate::new(TOP);
        let mut at = Instant::now();
        assert_eq!(rate.report(0.0, Some(4.0), TOP, at), TOP);
        assert_eq!(rate.report(0.2, Some(4.0), TOP, at), 12_000_000);
        // Not straight back up.
        assert_eq!(rate.report(0.0, Some(4.0), TOP, at), 12_000_000);
        for _ in 0..30 {
            at += Duration::from_secs(1);
            rate.report(0.0, Some(4.0), TOP, at);
        }
        assert_eq!(rate.report(0.0, Some(4.0), TOP, at), TOP);
    }

    #[test]
    fn a_growing_queue_counts_as_trouble() {
        let mut rate = Rate::new(TOP);
        let at = Instant::now();
        rate.report(0.0, Some(5.0), TOP, at);
        assert!(rate.report(0.0, Some(150.0), TOP, at) < TOP);
    }

    #[test]
    fn stays_within_bounds_whatever_is_reported() {
        let mut rate = Rate::new(TOP);
        let at = Instant::now();
        for _ in 0..50 {
            rate.report(1.0, Some(f64::NAN), TOP, at);
        }
        assert_eq!(rate.report(f64::NAN, None, TOP, at), FLOOR);
        assert_eq!(rate.report(0.0, None, 1_000_000, at), 1_000_000);
    }
}
