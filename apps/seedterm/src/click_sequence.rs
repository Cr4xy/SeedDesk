//! Click grouping uses the source event clock, independently of event delivery.

const INTERVAL_MILLISECONDS: u32 = 400;
const TRAVEL_LOGICAL_PIXELS: f64 = 4.0;

#[derive(Default)]
pub struct ClickSequence {
    last: Option<(u32, f64, f64)>,
    count: u32,
}

impl ClickSequence {
    pub fn press(&mut self, time: u32, x: f64, y: f64, scale: i32) -> u32 {
        let travel = f64::from(scale.max(1)) * TRAVEL_LOGICAL_PIXELS;
        let same = self.last.is_some_and(|(when, last_x, last_y)| {
            time.wrapping_sub(when) <= INTERVAL_MILLISECONDS
                && (x - last_x).abs() <= travel
                && (y - last_y).abs() <= travel
        });
        self.count = if same { (self.count % 3) + 1 } else { 1 };
        self.last = Some((time, x, y));
        self.count
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_presses_keep_their_source_intervals_and_triple_click_cycle() {
        let mut clicks = ClickSequence::default();
        // A delivery batch must not turn the 700 ms source gap into a pair.
        let counts: Vec<_> = [100, 260, 420, 580, 1280]
            .into_iter()
            .map(|time| clicks.press(time, 10.0, 20.0, 1))
            .collect();
        assert_eq!(counts, [1, 2, 3, 1, 1]);
    }

    #[test]
    fn source_wrap_preserves_a_pair_but_reversed_time_starts_again() {
        let mut clicks = ClickSequence::default();
        assert_eq!(clicks.press(u32::MAX - 100, 0.0, 0.0, 1), 1);
        assert_eq!(clicks.press(59, 0.0, 0.0, 1), 2);
        assert_eq!(clicks.press(58, 0.0, 0.0, 1), 1);
    }

    #[test]
    fn pointer_lifetime_and_scaled_travel_separate_gestures() {
        let mut clicks = ClickSequence::default();
        assert_eq!(clicks.press(100, 10.0, 20.0, 2), 1);
        assert_eq!(clicks.press(260, 18.0, 20.0, 2), 2);
        assert_eq!(clicks.press(420, 27.0, 20.0, 2), 1);
        clicks.clear();
        assert_eq!(clicks.press(580, 27.0, 20.0, 2), 1);
    }
}
