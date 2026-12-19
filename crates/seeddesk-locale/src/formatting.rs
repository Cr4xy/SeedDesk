//! Display formatting, independent of serialization and the process locale.
use crate::{decimal_text, format_date, format_date_regional, Civil, Preferences};
use std::{
    ffi::CString,
    os::raw::{c_char, c_int},
};

impl Preferences {
    /// Interface language for names, with the region's ordering conventions.
    pub fn presentation_locale(&self) -> String {
        let country = self
            .regional_locale()
            .split_once('_')
            .map_or("GB", |(_, c)| c);
        format!("{}_{}", self.language.locale(), country)
    }
    /// Format an already rounded ASCII decimal without losing integer precision.
    /// This is display text; files and protocols keep the original ASCII value.
    pub fn number_text(&self, ascii: &str, grouping: bool) -> String {
        let body = ascii
            .strip_prefix('-')
            .or_else(|| ascii.strip_prefix('+'))
            .unwrap_or(ascii);
        let mut parts = body.split('.');
        let whole = parts.next().unwrap_or("");
        let fraction = parts.next();
        if whole.is_empty()
            || !whole.bytes().all(|b| b.is_ascii_digit())
            || fraction.is_some_and(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
            || parts.next().is_some()
            || ascii.len() > 512
        {
            return ascii.to_owned();
        }
        let places = fraction.map_or(0, str::len).min(100) as c_int;
        let formatted = decimal_text(self.regional_locale(), ascii, places, grouping)
            .unwrap_or_else(|_| ascii.to_owned());
        if ascii.starts_with('+') && !formatted.starts_with('+') {
            format!("+{formatted}")
        } else {
            formatted
        }
    }

    pub fn decimal(&self, value: f64, places: usize) -> String {
        self.number_text(
            &format!("{value:.places$}", places = places.min(100)),
            self.region.is_some(),
        )
    }

    /// A calendar date always visible, regardless of the panel clock's switches.
    pub fn display_date(&self, value: Civil) -> String {
        if self.region.is_none() {
            return format!("{:04}-{:02}-{:02}", value.year, value.month, value.day);
        }
        format_date(self.regional_locale(), value, "yMMdd").unwrap_or_else(|_| "—".into())
    }

    pub fn display_time(&self, value: Civil, seconds: bool) -> String {
        let mut preferences = self.clone();
        preferences.show_seconds = Some(seconds);
        preferences.time_label(value)
    }

    pub fn display_hour(&self, value: Civil) -> String {
        if !self.uses_twelve_hour_clock() {
            return format!("{:02}", value.hour);
        }
        format_date(&self.presentation_locale(), value, "ha").unwrap_or_else(|_| "—".into())
    }

    pub fn uses_twelve_hour_clock(&self) -> bool {
        match self.hour_cycle {
            Some(crate::HourCycle::Twelve) => true,
            Some(crate::HourCycle::TwentyFour) => false,
            None => {
                static TWELVE: std::sync::LazyLock<[bool; 3]> = std::sync::LazyLock::new(|| {
                    crate::Region::ALL.map(|region| {
                        let locale = CString::new(region.locale()).expect("supported region");
                        // SAFETY: a live terminated string, no retained pointer.
                        unsafe { sd_locale_twelve_hour(locale.as_ptr()) == 1 }
                    })
                });
                self.region.is_some_and(|region| {
                    TWELVE[crate::Region::ALL
                        .iter()
                        .position(|each| *each == region)
                        .expect("supported region")]
                })
            }
        }
    }

    pub fn named_date(&self, value: Civil, style: DateStyle) -> String {
        let skeleton = match style {
            DateStyle::Weekday => "EEE",
            DateStyle::FullWeekday => "EEEE",
            DateStyle::DayMonth => "MMMd",
            DateStyle::DayMonthYear => "yMMMd",
            DateStyle::LongDate => "yMMMMEEEEd",
            DateStyle::MonthYear => "yMMM",
            DateStyle::Month => "MMMM",
            DateStyle::ShortMonth => "MMM",
        };
        format_date_regional(
            &self.presentation_locale(),
            self.regional_locale(),
            value,
            skeleton,
        )
        .unwrap_or_else(|_| "—".into())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateStyle {
    Weekday,
    FullWeekday,
    DayMonth,
    DayMonthYear,
    LongDate,
    MonthYear,
    Month,
    ShortMonth,
}

extern "C" {
    fn sd_locale_twelve_hour(locale: *const c_char) -> c_int;
}

pub fn english_month_name(month: u8) -> &'static str {
    match month {
        1 => "January",
        2 => "February",
        3 => "March",
        4 => "April",
        5 => "May",
        6 => "June",
        7 => "July",
        8 => "August",
        9 => "September",
        10 => "October",
        11 => "November",
        _ => "December",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FirstWeekday, HourCycle, Language, Region};

    #[test]
    fn numbers_retain_precision_and_follow_the_region() {
        let p = Preferences {
            region: Some(Region::Germany),
            ..Preferences::default()
        };
        assert_eq!(
            p.number_text("340282366920938463463374607431768211455", true),
            "340.282.366.920.938.463.463.374.607.431.768.211.455"
        );
        assert_eq!(p.decimal(-1234.5, 2), "-1.234,50");
        assert_eq!(p.number_text("1234.50", false), "1234,50");
        assert_eq!(p.number_text("1e3", true), "1e3");
        assert_eq!(p.number_text("NaN", true), "NaN");
        for region in [Region::UnitedKingdom, Region::UnitedStates] {
            assert_eq!(
                Preferences {
                    region: Some(region),
                    ..p.clone()
                }
                .decimal(1234.5, 2),
                "1,234.50"
            );
        }
    }

    #[test]
    fn display_readouts_ignore_panel_visibility_and_honor_clock_overrides() {
        let mut p = Preferences {
            region: Some(Region::UnitedStates),
            show_date: Some(false),
            show_seconds: Some(true),
            first_weekday: Some(FirstWeekday::Wednesday),
            ..Preferences::default()
        };
        let value = Civil {
            year: 2026,
            month: 10,
            day: 4,
            hour: 13,
            minute: 49,
            second: 5,
        };
        assert_eq!(p.display_date(value), "10/04/2026");
        assert!(p.display_time(value, false).contains("PM"));
        assert!(p.display_hour(value).starts_with('1'));
        assert!(p.display_hour(value).contains("PM"));
        p.hour_cycle = Some(HourCycle::TwentyFour);
        assert_eq!(p.display_hour(value), "13");
        assert!(!p.uses_twelve_hour_clock());
        assert_eq!(p.display_time(value, false), "13:49");
        assert_eq!(p.display_time(value, true), "13:49:05");
        assert_eq!(p.first_day(), 2);
        p.region = Some(Region::Germany);
        p.hour_cycle = None;
        assert!(!p.uses_twelve_hour_clock());
        assert!(!Preferences::default().uses_twelve_hour_clock());
        assert_eq!(p.display_date(value), "04.10.2026");
        assert_eq!(p.named_date(value, DateStyle::DayMonthYear), "4. Oct 2026");
        p.language = Language::German;
        p.region = Some(Region::UnitedStates);
        assert_eq!(p.named_date(value, DateStyle::DayMonthYear), "Okt. 4, 2026");
        p.region = Some(Region::UnitedKingdom);
        assert!(p.named_date(value, DateStyle::LongDate).contains("Oktober"));
    }
}
