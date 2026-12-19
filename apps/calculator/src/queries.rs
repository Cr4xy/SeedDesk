//! Deliberate offline queries. Unit names and ISO dates are literal inputs,
//! never variables, regional guesses, elapsed hours or exchange rates.
use crate::locale::{self, Error};

#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    Conversion {
        quantity: f64,
        source: &'static str,
        target: &'static str,
        result: f64,
    },
    Days {
        start: String,
        end: String,
        days: i32,
    },
}
impl Answer {
    pub fn message(
        &self,
        number: fn(f64) -> String,
    ) -> seeddesk_app_services::regional::OwnedMessage {
        match self {
            Self::Conversion {
                quantity,
                source,
                target,
                result,
            } => locale::owned(
                "{quantity} {source} = {result} {target}",
                &[
                    ("quantity", &number(*quantity)),
                    ("source", source),
                    ("target", target),
                    ("result", &number(*result)),
                ],
                None,
            ),
            Self::Days { start, end, days } => locale::owned(
                "Calendar days, end minus start: {end} - {start} = {days}",
                &[("start", start), ("end", end), ("days", &days.to_string())],
                None,
            ),
        }
    }
}

/// Return None for ordinary mathematics, including user definitions named
/// `convert` or `days`. The colon explicitly selects this query grammar.
pub fn read(input: &str) -> Option<Result<Answer, Error>> {
    let mut words = input.split_whitespace();
    match words.next()? {
        "convert:" => Some({
            let quantity = words.next();
            let source = words.next();
            let to = words.next();
            let target = words.next();
            match (quantity, source, to, target, words.next()) {
                (Some(quantity), Some(source), Some("to"), Some(target), None) => {
                    convert(quantity, source, target)
                }
                _ => Err(locale::error("Use convert: 12 in to cm.", &[])),
            }
        }),
        "days:" => Some({
            let start = words.next();
            let to = words.next();
            let end = words.next();
            match (start, to, end, words.next()) {
                (Some(start), Some("to"), Some(end), None) => days(start, end),
                _ => Err(locale::error("Use days: 2028-02-28 to 2028-03-02.", &[])),
            }
        }),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dimension {
    Length,
    Mass,
    Duration,
}
struct Unit {
    name: &'static str,
    dimension: Dimension,
    scale: f64,
}
fn unit(name: &str) -> Option<Unit> {
    use Dimension::*;
    // Finite adopted definitions: centimetres, grams and seconds are the
    // respective bases. International inch = 2.54 cm exactly; pound =
    // 453.59237 g exactly. No affine unit is treated as a multiplier.
    let (name, dimension, scale) = match name {
        "mm" => ("mm", Length, 0.1),
        "cm" => ("cm", Length, 1.0),
        "m" => ("m", Length, 100.0),
        "km" => ("km", Length, 100_000.0),
        "in" | "inch" | "inches" => ("in", Length, 2.54),
        "ft" | "foot" | "feet" => ("ft", Length, 30.48),
        "yd" | "yard" | "yards" => ("yd", Length, 91.44),
        "mi" | "mile" | "miles" => ("mi", Length, 160_934.4),
        "g" => ("g", Mass, 1.0),
        "kg" => ("kg", Mass, 1000.0),
        "oz" => ("oz", Mass, 28.349_523_125),
        "lb" => ("lb", Mass, 453.592_37),
        "s" => ("s", Duration, 1.0),
        "min" => ("min", Duration, 60.0),
        "h" => ("h", Duration, 3600.0),
        _ => return None,
    };
    Some(Unit {
        name,
        dimension,
        scale,
    })
}
pub fn convert(quantity: &str, source: &str, target: &str) -> Result<Answer, Error> {
    let supplied_nonzero = quantity
        .split(['e', 'E'])
        .next()
        .unwrap_or_default()
        .bytes()
        .any(|byte| matches!(byte, b'1'..=b'9'));
    let quantity: f64 = quantity
        .parse()
        .ok()
        .filter(|n: &f64| n.is_finite())
        .ok_or_else(|| locale::error("Enter a finite number using a decimal point.", &[]))?;
    let unsupported = || {
        locale::error(
            "Supported units: mm, cm, m, km, in, ft, yd, mi; g, kg, oz, lb; s, min, h.",
            &[],
        )
    };
    let source = unit(source).ok_or_else(unsupported)?;
    let target = unit(target).ok_or_else(unsupported)?;
    if source.dimension != target.dimension {
        return Err(locale::error(
            "The source and target units measure different quantities.",
            &[],
        ));
    }
    let result = quantity * (source.scale / target.scale);
    if !result.is_finite() || (result == 0.0 && supplied_nonzero) {
        return Err(locale::error(
            "This conversion is outside the supported number range.",
            &[],
        ));
    }
    Ok(Answer::Conversion {
        quantity,
        source: source.name,
        target: target.name,
        result,
    })
}

/// Proleptic Gregorian ISO civil dates, years 0001 through 9999. The format's
/// four-digit year is a date convention, independent of machine time zones.
fn ordinal(text: &str) -> Option<i32> {
    if text.len() != 10
        || !text.bytes().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
    {
        return None;
    }
    let year: i32 = text[..4].parse().ok()?;
    let month: usize = text[5..7].parse().ok()?;
    let day: i32 = text[8..].parse().ok()?;
    if year == 0 {
        return None;
    }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let months = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let length = *months.get(month.checked_sub(1)?)?;
    if !(1..=length).contains(&day) {
        return None;
    }
    let before = year - 1;
    Some(
        365 * before + before / 4 - before / 100
            + before / 400
            + months[..month - 1].iter().sum::<i32>()
            + day,
    )
}
pub fn days(start: &str, end: &str) -> Result<Answer, Error> {
    let invalid = || {
        locale::error(
            "Enter valid ISO dates as YYYY-MM-DD, with years 0001 to 9999.",
            &[],
        )
    };
    let start_day = ordinal(start).ok_or_else(invalid)?;
    let end_day = ordinal(end).ok_or_else(invalid)?;
    Ok(Answer::Days {
        start: start.to_owned(),
        end: end.to_owned(),
        days: end_day - start_day,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::Outcome;
    use crate::test_support::{analyse, with_region};

    fn copied(input: &str) -> Option<String> {
        analyse(input).recordable()
    }

    #[test]
    fn conversion_definitions_and_labels_are_explicit() {
        for (input, answer) in [
            ("convert: 1 in to cm", "1 in = 2.54 cm"),
            ("convert: 12 inches to cm", "12 in = 30.48 cm"),
            ("convert: 2.54 cm to in", "2.54 cm = 1 in"),
            ("convert: 1 ft to in", "1 ft = 12 in"),
            ("convert: 1 mi to km", "1 mi = 1.609344 km"),
            ("convert: 1 lb to g", "1 lb = 453.59237 g"),
            ("convert: 90 min to h", "90 min = 1.5 h"),
            ("convert: 0 cm to in", "0 cm = 0 in"),
            ("convert: -2 m to cm", "−2 m = −200 cm"),
        ] {
            let analysis = analyse(input);
            assert_eq!(analysis.answer(), answer, "{input}");
            let copied = analysis.recordable().unwrap();
            let words: Vec<_> = copied.split_whitespace().collect();
            let Outcome::Query(Answer::Conversion {
                quantity, result, ..
            }) = analysis.outcome
            else {
                panic!("a conversion");
            };
            let read_number = |text: &str| {
                text.replace(crate::format::MINUS, "-")
                    .parse::<f64>()
                    .unwrap()
            };
            assert_eq!(
                read_number(words[0]).to_bits(),
                quantity.to_bits(),
                "{copied}"
            );
            assert_eq!(
                read_number(words[3]).to_bits(),
                result.to_bits(),
                "{copied}"
            );
        }
    }

    #[test]
    fn query_history_reformats_numbers_but_retains_fixed_clipboard_bytes() {
        let analysis = analyse("convert: 12 in to cm");
        let history = analysis.history_value().unwrap();
        let fixed = analysis.recordable();
        with_region(seeddesk_app_services::regional::Region::Germany, || {
            assert_eq!(history.display(), "12 in = 30,48 cm");
            assert_eq!(analysis.recordable(), fixed);
        });
        assert_eq!(fixed.as_deref(), Some("1.2e1 in = 3.048e1 cm"));
    }

    #[test]
    fn unsupported_incompatible_and_unrepresentable_conversions_have_no_answer() {
        for input in [
            "convert:",
            "convert: 12 in cm",
            "convert: 12 in to cm extra",
            "convert: 1 in to kg",
            "convert: 1 USD to EUR",
            "convert: 1 C to F",
            "convert: 1 M to m",
            "convert: NaN m to cm",
            "convert: inf m to cm",
            "convert: 1,2 m to cm",
            "convert: 1e308 km to mm",
            "convert: 5e-324 mm to km",
            "convert: 1e-9999 mm to mm",
        ] {
            let analysis = analyse(input);
            assert!(
                matches!(analysis.outcome, Outcome::Trouble { .. }),
                "{input}"
            );
            assert!(analysis.recordable().is_none(), "{input}");
        }
        assert!(analyse("convert: 1 in to kg")
            .answer()
            .contains("different quantities"));
        assert!(analyse("convert: 1 USD to EUR")
            .answer()
            .starts_with("Supported units:"));
    }

    #[test]
    fn calendar_days_use_validated_dates_and_signed_end_minus_start() {
        for (start, end, expected) in [
            ("2028-02-28", "2028-03-02", 3),
            ("2028-03-02", "2028-02-28", -3),
            ("2028-02-29", "2028-02-29", 0),
            ("2000-02-28", "2000-03-01", 2),
            ("1900-02-28", "1900-03-01", 1),
            ("2026-03-28", "2026-03-30", 2),
            ("2026-12-31", "2027-01-01", 1),
            ("0001-01-01", "9999-12-31", 3_652_058),
        ] {
            assert_eq!(
                days(start, end).unwrap(),
                Answer::Days {
                    start: start.into(),
                    end: end.into(),
                    days: expected,
                }
            );
        }
        assert_eq!(
            copied("days: 2028-02-28 to 2028-03-02").as_deref(),
            Some("Calendar days, end minus start: 2028-03-02 - 2028-02-28 = 3")
        );
    }

    #[test]
    fn invalid_dates_and_partial_queries_are_never_normalized() {
        for invalid in [
            "2027-02-29",
            "1900-02-29",
            "2028-02-30",
            "2028-04-31",
            "0000-01-01",
            "2028-00-01",
            "2028-13-01",
            "2028-01-00",
            "2028-2-01",
            "2028/02/01",
            "2028-02-01T12:00",
            "éééé-01-01",
            "10000-01-01",
        ] {
            assert!(days(invalid, "2028-03-02").is_err(), "{invalid}");
            assert!(days("2028-02-28", invalid).is_err(), "{invalid}");
        }
        for input in [
            "days:",
            "days: 2028-02-28 2028-03-02",
            "days: 2028-02-28 to 2028-03-02 extra",
        ] {
            assert!(copied(input).is_none());
        }
        for input in ["convert=2", "days(x)=x+1", "convert = 2", "days + 2", "2+2"] {
            assert!(read(input).is_none(), "{input}");
        }
    }
}
