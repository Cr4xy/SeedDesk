//! Use host TZif via jiff (matching timedated/libc) because ICU's bundled tzdata can lag by years.
use jiff::{
    civil::DateTime,
    tz::{AmbiguousOffset, TimeZone},
    Timestamp,
};
use seeddesk_locale::Civil;
use std::{cell::RefCell, fs::File, io::Read, path::Path};

const UNAVAILABLE: &str = "The selected time zone is unavailable.";
const INVALID: &str = "Enter a valid date and time.";
const GAP: &str = "This date and time does not exist in the selected time zone. Check the date and daylight-saving change.";
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CivilResolution {
    Unique(i64),
    Ambiguous { earlier: i64, later: i64 },
}

/// One requested instant in a named zone, retained until another deliberate
/// lookup. This is a snapshot, never a running clock or a machine preference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub zone: String,
    pub microseconds: i64,
    pub civil: Civil,
    pub offset: String,
}

fn snapshot_in(name: &str, zone: TimeZone, t: Timestamp) -> Snapshot {
    let d = zone.to_datetime(t);
    Snapshot {
        zone: name.to_owned(),
        microseconds: t.as_microsecond(),
        civil: Civil {
            year: d.year().into(),
            month: d.month() as u8,
            day: d.day() as u8,
            hour: d.hour() as u8,
            minute: d.minute() as u8,
            second: d.second() as u8,
        },
        offset: format!("UTC{}", zone.to_offset(t)),
    }
}

/// Read installed host rules once, then sample the machine's current instant.
/// Called by the Settings model actor, never its window's input/render thread.
pub fn current(name: &str) -> Result<Snapshot, crate::service_locale::DeferredText> {
    let zone = zone(name)?;
    let t = Timestamp::try_from(std::time::SystemTime::now())
        .map_err(|_| crate::service_locale::deferred("The current time is unavailable.", &[]))?;
    Ok(snapshot_in(name, zone, t))
}

fn zone(name: &str) -> Result<TimeZone, crate::service_locale::DeferredText> {
    if !crate::pages::time::service::valid_zone(name) {
        return Err(crate::service_locale::deferred(UNAVAILABLE, &[]));
    }
    let file = File::open(Path::new("/usr/share/zoneinfo").join(name))
        .map_err(|_| crate::service_locale::deferred(UNAVAILABLE, &[]))?;
    if !file
        .metadata()
        .map_err(|_| crate::service_locale::deferred(UNAVAILABLE, &[]))?
        .is_file()
    {
        return Err(crate::service_locale::deferred(UNAVAILABLE, &[]));
    }
    let mut data = Vec::new();
    file.take(1_048_577)
        .read_to_end(&mut data)
        .map_err(|_| crate::service_locale::deferred(UNAVAILABLE, &[]))?;
    if data.len() > 1_048_576 {
        return Err(crate::service_locale::deferred(UNAVAILABLE, &[]));
    }
    TimeZone::tzif(name, &data).map_err(|_| crate::service_locale::deferred(UNAVAILABLE, &[]))
}
pub fn resolve(
    name: &str,
    civil: Civil,
) -> Result<CivilResolution, crate::service_locale::DeferredText> {
    if !(1..=9999).contains(&civil.year) {
        return Err(crate::service_locale::deferred(INVALID, &[]));
    }
    let datetime = DateTime::new(
        civil.year as i16,
        civil.month as i8,
        civil.day as i8,
        civil.hour as i8,
        civil.minute as i8,
        civil.second as i8,
        0,
    )
    .map_err(|_| crate::service_locale::deferred(INVALID, &[]))?;
    let candidate = zone(name)?.to_ambiguous_timestamp(datetime);
    match candidate.offset() {
        AmbiguousOffset::Gap { .. } => Err(crate::service_locale::deferred(GAP, &[])),
        AmbiguousOffset::Fold { .. } => Ok(CivilResolution::Ambiguous {
            earlier: candidate
                .earlier()
                .map_err(|_| crate::service_locale::deferred(INVALID, &[]))?
                .as_microsecond(),
            later: candidate
                .later()
                .map_err(|_| crate::service_locale::deferred(INVALID, &[]))?
                .as_microsecond(),
        }),
        AmbiguousOffset::Unambiguous { .. } => Ok(CivilResolution::Unique(
            candidate
                .unambiguous()
                .map_err(|_| crate::service_locale::deferred(INVALID, &[]))?
                .as_microsecond(),
        )),
    }
}
/// The machine's clock now, in microseconds since 1970.
pub fn now() -> Option<i64> {
    Timestamp::try_from(std::time::SystemTime::now())
        .ok()
        .map(Timestamp::as_microsecond)
}

/// The rules of the zone the page shows, read from disk once: the page is described again every
/// time its clock moves. What the person sets or looks up reads them anew instead.
#[derive(Default)]
pub struct Shown(RefCell<Option<(String, TimeZone)>>);

impl Shown {
    fn zone(&self, name: &str) -> Result<TimeZone, crate::service_locale::DeferredText> {
        let mut kept = self.0.borrow_mut();
        if let Some((_, rules)) = kept.as_ref().filter(|(kept, _)| kept == name) {
            return Ok(rules.clone());
        }
        let rules = zone(name)?;
        *kept = Some((name.to_owned(), rules.clone()));
        Ok(rules)
    }

    pub fn at(
        &self,
        name: &str,
        microseconds: i64,
    ) -> Result<Civil, crate::service_locale::DeferredText> {
        let t = Timestamp::from_microsecond(microseconds)
            .map_err(|_| crate::service_locale::deferred(INVALID, &[]))?;
        Ok(snapshot_in(name, self.zone(name)?, t).civil)
    }

    pub fn offset_label(
        &self,
        name: &str,
        microseconds: i64,
    ) -> Result<String, crate::service_locale::DeferredText> {
        let t = Timestamp::from_microsecond(microseconds)
            .map_err(|_| crate::service_locale::deferred(INVALID, &[]))?;
        Ok(snapshot_in(name, self.zone(name)?, t).offset)
    }

    /// Stand rules in for a zone, as if they had been read.
    #[cfg(test)]
    pub fn keep(&self, name: &str, rules: &str) {
        let rules = TimeZone::posix(rules).unwrap();
        self.0.replace(Some((name.to_owned(), rules)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn at(name: &str, t: i64) -> Result<Civil, crate::service_locale::DeferredText> {
        Shown::default().at(name, t)
    }
    #[test]
    fn the_shown_zones_rules_are_read_once_and_again_for_another_zone() {
        let shown = Shown::default();
        // A name no database has: only kept rules can answer for it.
        shown.keep("Fixture/Zone", "JST-9");
        for _ in 0..2 {
            assert_eq!(shown.at("Fixture/Zone", 0).unwrap().hour, 9);
            assert_eq!(shown.offset_label("Fixture/Zone", 0).unwrap(), "UTC+09");
        }
        assert_eq!(shown.at("UTC", 0).unwrap().hour, 0);
        assert!(shown.at("Fixture/Zone", 0).is_err(), "one zone is kept");
        assert_eq!(shown.at("UTC", 0).unwrap().hour, 0);
    }
    #[test]
    fn named_zone_snapshots_use_one_fixed_instant_and_controlled_rules() {
        let utc: Timestamp = "2028-12-31T23:30:00Z".parse().unwrap();
        let tokyo = snapshot_in("Asia/Tokyo", TimeZone::posix("JST-9").unwrap(), utc);
        assert_eq!(tokyo.zone, "Asia/Tokyo");
        assert_eq!(tokyo.microseconds, utc.as_microsecond());
        assert_eq!(tokyo.civil, Civil::parse("2029-01-01 08:30:00").unwrap());
        assert_eq!(tokyo.offset, "UTC+09");

        let zone = TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap();
        let before: Timestamp = "2028-03-12T06:59:59Z".parse().unwrap();
        let after: Timestamp = "2028-03-12T07:00:00Z".parse().unwrap();
        let before = snapshot_in("America/New_York", zone.clone(), before);
        let after = snapshot_in("America/New_York", zone, after);
        assert_eq!(before.civil, Civil::parse("2028-03-12 01:59:59").unwrap());
        assert_eq!(after.civil, Civil::parse("2028-03-12 03:00:00").unwrap());
        assert_eq!(before.offset, "UTC-05");
        assert_eq!(after.offset, "UTC-04");
        assert_eq!(after.microseconds - before.microseconds, 1_000_000);
    }
    #[test]
    fn daylight_saving_gaps_are_rejected_and_folds_preserve_both_instants() {
        assert!(resolve(
            "Europe/Berlin",
            Civil::parse("2026-03-29 02:30:00").unwrap()
        )
        .is_err());
        let date = Civil::parse("2026-10-25 02:30:00").unwrap();
        let CivilResolution::Ambiguous { earlier, later } = resolve("Europe/Berlin", date).unwrap()
        else {
            panic!("both occurrences must be offered")
        };
        assert_eq!(later - earlier, 3_600_000_000);
        assert_eq!(at("Europe/Berlin", earlier).unwrap(), date);
        assert_eq!(at("Europe/Berlin", later).unwrap(), date);
        assert!(resolve(
            "America/New_York",
            Civil::parse("2026-03-08 02:30:00").unwrap()
        )
        .is_err());
        assert!(resolve("Not/A_Zone", date).is_err());
    }
    #[test]
    fn strict_dates_roundtrip_and_zone_paths_are_bounded() {
        for value in [
            "2024-02-29 00:00:00",
            "2024-12-31 23:59:59",
            "2025-01-01 00:00:00",
        ] {
            let c = Civil::parse(value).unwrap();
            let CivilResolution::Unique(t) = resolve("UTC", c).unwrap() else {
                panic!()
            };
            assert_eq!(at("UTC", t).unwrap(), c);
        }
        for name in [
            "/etc/passwd",
            "../etc/passwd",
            "Europe//Berlin",
            "Europe/",
            "",
        ] {
            assert!(resolve(name, Civil::EXAMPLE).is_err());
        }
    }
}
