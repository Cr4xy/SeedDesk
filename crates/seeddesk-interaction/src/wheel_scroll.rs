//! Preserve wheel detents across legacy and high-resolution pointer events.

#[derive(Debug, Default)]
pub struct WheelScroll {
    horizontal_remainder: i32,
    vertical_remainder: i32,
}

impl WheelScroll {
    pub fn horizontal(&mut self, discrete: i32, value120: i32, absolute: f64) -> (i32, f64) {
        axis(&mut self.horizontal_remainder, discrete, value120, absolute)
    }

    pub fn vertical(&mut self, discrete: i32, value120: i32, absolute: f64) -> (i32, f64) {
        axis(&mut self.vertical_remainder, discrete, value120, absolute)
    }
}

fn axis(remainder: &mut i32, discrete: i32, value120: i32, absolute: f64) -> (i32, f64) {
    if value120 != 0 {
        let total = i64::from(*remainder) + i64::from(value120);
        *remainder = (total % 120) as i32;
        // Wheel pixels accompany the same motion. Letting the pixel fallback
        // consume a partial detent would count it again when a step completes.
        ((total / 120) as i32, 0.0)
    } else {
        if discrete != 0 || absolute != 0.0 {
            *remainder = 0;
        }
        (discrete, absolute)
    }
}

#[cfg(test)]
mod tests {
    use super::WheelScroll;

    #[test]
    fn new_wheel_events_preserve_legacy_detents_in_both_directions() {
        let mut scroll = WheelScroll::default();
        assert_eq!(scroll.vertical(0, 240, 30.0), (2, 0.0));
        assert_eq!(scroll.vertical(0, -120, -15.0), (-1, 0.0));
        assert_eq!(scroll.vertical(-1, 0, -15.0), (-1, -15.0));
    }

    #[test]
    fn partial_steps_accumulate_without_double_counting_pixels_or_other_axes() {
        let mut scroll = WheelScroll::default();
        assert_eq!(scroll.vertical(0, 30, 3.75), (0, 0.0));
        assert_eq!(scroll.horizontal(0, -60, -7.5), (0, 0.0));
        assert_eq!(scroll.vertical(0, 90, 11.25), (1, 0.0));
        assert_eq!(scroll.horizontal(0, -60, -7.5), (-1, 0.0));
        assert_eq!(scroll.vertical(0, 60, 7.5), (0, 0.0));
        assert_eq!(scroll.vertical(0, -60, -7.5), (0, 0.0));
        assert_eq!(scroll.vertical(0, -120, -15.0), (-1, 0.0));
    }

    #[test]
    fn touchpad_pixels_remain_continuous_and_large_wheel_values_do_not_overflow() {
        let mut scroll = WheelScroll::default();
        assert_eq!(scroll.vertical(0, 0, 0.25), (0, 0.25));
        assert_eq!(scroll.horizontal(0, 0, -31.5), (0, -31.5));
        scroll.vertical(0, 119, 1.0);
        assert_eq!(scroll.vertical(0, i32::MAX, 1.0).0, 17_895_698);
        assert_eq!(scroll.vertical(0, i32::MIN, -1.0).0, -17_895_697);
    }
}
