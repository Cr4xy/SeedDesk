//! Display formatting uses locale-aware 12-digit rounding via [`axis::number_with_digits`]; copying
//! emits shortest exact parseable decimals via [`crate::analysis::Analysis::recordable`]. `ANS`
//! reads [`crate::app::App::last_answer`] directly, bypassing display rounding.

use seeddesk_app_widgets::chart::axis;

pub const MINUS: char = axis::MINUS;

const ANSWER_DIGITS: usize = 12;
/// How many a readout beside a curve is shown to, where the room is narrow and
/// the last digits move as fast as the pointer.
const READOUT_DIGITS: usize = 6;

pub fn number(value: f64) -> String {
    with_digits(value, ANSWER_DIGITS)
}

/// One answer for explicit copying or numeric history, in every region.
pub fn copied_number(value: f64) -> String {
    axis::number_for_copy(value)
}

pub fn copied_complex(re: f64, im: f64) -> String {
    complex_with(re, im, copied_number, true)
}

/// One complex number, its real part first: `1 + 2i`, `−i`, `3`.
pub fn complex(re: f64, im: f64) -> String {
    complex_with(re, im, number, false)
}

pub fn complex_readout(re: f64, im: f64) -> String {
    complex_with(re, im, readout, false)
}

fn complex_with(re: f64, im: f64, number: fn(f64) -> String, exact_units: bool) -> String {
    if re.is_nan() || im.is_nan() {
        return "undefined".to_owned();
    }
    // Display can abbreviate a rounded unit; copying may abbreviate only an
    // exact unit component.
    let imaginary = |value: f64| {
        let written = number(value);
        if value == 1.0 || (!exact_units && written == "1") {
            "i".to_owned()
        } else if value == -1.0 || (!exact_units && written == format!("{MINUS}1")) {
            format!("{MINUS}i")
        } else {
            format!("{written}i")
        }
    };
    if im == 0.0 {
        return number(re);
    }
    if re == 0.0 {
        return imaginary(im);
    }
    let sign = if im < 0.0 { MINUS } else { '+' };
    format!("{} {sign} {}", number(re), imaginary(im.abs()))
}

pub fn readout(value: f64) -> String {
    with_digits(value, READOUT_DIGITS)
}

pub fn with_digits(value: f64, digits: usize) -> String {
    axis::number_with_digits(value, digits)
}

#[cfg(test)]
mod tests {
    use super::{number, readout, with_digits, MINUS};
    use crate::eval::Angle;
    use crate::test_support::{
        close_within, eval_complex_in, eval_rad, with_all_regions, with_region,
    };
    use seeddesk_app_services::regional::Region;

    #[test]
    fn a_whole_number_is_written_as_one() {
        assert_eq!(number(0.0), "0");
        assert_eq!(number(42.0), "42");
        assert_eq!(number(-7.0), format!("{MINUS}7"));
        assert_eq!(number(1_000_000.0), "1000000");
    }

    #[test]
    fn twelve_digits_is_where_an_answer_stops() {
        assert_eq!(number(0.1 + 0.2), "0.3", "and not 0.30000000000000004");
        assert_eq!(number(1.0 / 3.0), "0.333333333333");
        assert_eq!(number(2.0_f64.sqrt()), "1.41421356237");
        assert_eq!(
            number(std::f64::consts::PI),
            "3.14159265359",
            "which is the pi a calculator shows"
        );
    }

    #[test]
    fn a_number_too_big_or_too_small_to_read_is_written_as_a_power_of_ten() {
        assert_eq!(number(1.5e20), "1.5\u{d7}10^20");
        assert_eq!(number(-2.5e-9), format!("{MINUS}2.5\u{d7}10^{MINUS}9"));
        assert_eq!(number(1e12), "1\u{d7}10^12");
        assert_eq!(
            number(999_999_999_999.0),
            "999999999999",
            "and just below the edge it is still digits"
        );
        assert_eq!(number(0.0001), "0.0001");
    }

    #[test]
    fn a_calculation_without_an_answer_says_so_in_words() {
        assert_eq!(number(f64::NAN), "undefined");
        assert_eq!(number(f64::INFINITY), "\u{221e}");
        assert_eq!(number(f64::NEG_INFINITY), format!("{MINUS}\u{221e}"));
    }

    #[test]
    fn a_readout_is_shorter_than_an_answer() {
        assert_eq!(readout(1.0 / 3.0), "0.333333");
        assert_eq!(readout(-12.3456789), format!("{MINUS}12.3457"));
        assert!(readout(std::f64::consts::PI).len() < number(std::f64::consts::PI).len());
        assert_eq!(with_digits(1.0 / 3.0, 3), "0.333");
    }

    #[test]
    fn an_answer_can_be_read_back_as_the_number_it_is() {
        // An answer is copied out of this window and pasted back into it, so
        // every one of these has to be something the reader accepts again.
        for value in [
            0.0,
            -7.0,
            1.0 / 3.0,
            1.5e20,
            -2.5e-9,
            f64::INFINITY,
            std::f64::consts::PI,
        ] {
            let written = number(value);
            let read = eval_rad(&written);
            let same = if value.is_finite() {
                close_within(read, value, 1e-9)
            } else {
                read == value
            };
            assert!(same, "{written:?} read back as {read} rather than {value}");
        }
    }

    #[test]
    fn copied_answers_parse_back_in_every_region() {
        with_all_regions(|_| {
            for (re, im) in [
                (1234.5, 0.0),
                (1.0 / 3.0, 2.5e-9),
                (-7.0, -1.5),
                (0.1 + 0.2, 1.0_f64.next_up()),
                (f64::MAX, f64::from_bits(1)),
                (f64::MIN_POSITIVE, -f64::from_bits(1)),
                (0.0, -1.0_f64.next_down()),
            ] {
                let written = super::copied_complex(re, im);
                let read = eval_complex_in(&written, Angle::Radians, 1000);
                assert_eq!(read.re.to_bits(), re.to_bits(), "{written}");
                assert_eq!(read.im.to_bits(), im.to_bits(), "{written}");
            }
            assert_eq!(super::copied_number(1000.0), "1e3");
            assert_eq!(super::copied_number(1.0 / 3.0), format!("{:e}", 1.0 / 3.0));
            assert_eq!(super::copied_complex(0.0, 1.0), "i");
            assert_ne!(super::copied_complex(0.0, 1.0_f64.next_up()), "i");
        });
    }

    #[test]
    fn regional_answers_keep_their_precision_and_scientific_shape() {
        with_region(Region::Germany, || {
            assert_eq!(number(1234.5), "1.234,5");
            assert_eq!(number(2.5e-9), "2,5×10^−9");
            assert_eq!(
                seeddesk_app_widgets::chart::axis::number_label(0.25, 0.25),
                "0,25"
            );
        });
    }
}
