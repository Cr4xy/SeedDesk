use super::*;
use std::cell::Cell;

const GIB: u64 = 1 << 30;

fn bytes(total: u64, available: u64) -> Reading {
    Reading {
        total_bytes: total,
        available_bytes: available,
        total_inodes: 0,
        available_inodes: 0,
    }
}

fn inodes(total: u64, available: u64) -> Reading {
    Reading {
        total_bytes: 0,
        available_bytes: 0,
        total_inodes: total,
        available_inodes: available,
    }
}

#[test]
fn a_filesystem_keeps_the_larger_of_one_gib_and_one_percent() {
    assert!(!bytes(50 * GIB, GIB).below_reserve());
    assert!(bytes(50 * GIB, GIB - 1).below_reserve());
    assert!(!bytes(1000 * GIB, 10 * GIB).below_reserve());
    assert!(bytes(1000 * GIB, 10 * GIB - 1).below_reserve());
    assert!(bytes(1000 * GIB, 0).below_reserve());
}

#[test]
fn a_small_filesystem_keeps_a_tenth_of_itself() {
    const MIB: u64 = 1 << 20;
    assert_eq!(bytes(2 * MIB, 0).reserve_bytes(), 2 * MIB / 10);
    assert!(!bytes(2 * MIB, 2 * MIB / 10).below_reserve());
    assert!(bytes(2 * MIB, 2 * MIB / 10 - 1).below_reserve());
    assert_eq!(bytes(4 * GIB, 0).reserve_bytes(), 4 * GIB / 10);
    // From 10 GiB up the cap no longer applies.
    assert_eq!(bytes(10 * GIB, 0).reserve_bytes(), GIB);
    assert_eq!(bytes(50 * GIB, 0).reserve_bytes(), GIB);
    assert_eq!(bytes(1000 * GIB, 0).reserve_bytes(), 10 * GIB);
}

#[test]
fn file_entries_keep_one_percent_of_their_count() {
    assert!(!inodes(1_000_000, 10_000).below_reserve());
    assert!(inodes(1_000_000, 9_999).below_reserve());
    // Either measure stops an operation on its own.
    let mut reading = bytes(1000 * GIB, 500 * GIB);
    reading.total_inodes = 1_000_000;
    reading.available_inodes = 9_999;
    assert!(reading.below_reserve());
}

#[test]
fn a_measure_the_filesystem_does_not_state_is_not_judged() {
    // A filesystem stating no size and no file entries, as some network and
    // virtual ones do, and Btrfs, which states no count of file entries.
    assert!(!bytes(0, 0).below_reserve());
    assert!(!inodes(0, 0).below_reserve());
    assert!(!bytes(1000 * GIB, 500 * GIB).below_reserve());
}

#[test]
fn counts_become_bytes_by_the_filesystem_block() {
    assert_eq!(
        Reading::counted(4096, 1 << 20, 1 << 10, 500, 7),
        Reading {
            total_bytes: 4 * GIB,
            available_bytes: 4 << 20,
            total_inodes: 500,
            available_inodes: 7,
        }
    );
    // A count no u64 holds is the most there is, never a small wrapped one.
    assert_eq!(
        Reading::counted(4096, u64::MAX, 1, 0, 0).total_bytes,
        u64::MAX
    );
}

#[test]
fn a_real_reading_states_room_within_the_filesystem() {
    let directory = crate::test_support::Directory::new("space-reserve-reading");
    let reading = Reading::of(&rustix::fs::statvfs(&directory.path).unwrap());
    assert!(reading.total_bytes > 0);
    assert!(reading.available_bytes <= reading.total_bytes);
    assert!(reading.available_inodes <= reading.total_inodes);
}

fn watch<'a>(
    clock: &'a Cell<Instant>,
    readings: &'a Cell<Reading>,
    looks: &'a Cell<u32>,
) -> Reserve<'a> {
    Reserve::new(
        move || {
            looks.set(looks.get() + 1);
            Ok(readings.get())
        },
        move || clock.get(),
    )
}

#[test]
fn a_watch_looks_at_once_and_then_once_per_interval() {
    let start = Instant::now();
    let clock = Cell::new(start);
    let readings = Cell::new(bytes(100 * GIB, 50 * GIB));
    let looks = Cell::new(0);
    let mut reserve = watch(&clock, &readings, &looks);
    reserve.check().unwrap();
    assert_eq!(looks.get(), 1, "the first look is made at once");
    clock.set(start + CHECK_INTERVAL - Duration::from_millis(1));
    reserve.check().unwrap();
    assert_eq!(looks.get(), 1, "no second look within the interval");
    clock.set(start + CHECK_INTERVAL);
    reserve.check().unwrap();
    assert_eq!(looks.get(), 2);
    assert!(!reserve.reached());
}

#[test]
fn reaching_the_reserve_stops_for_good_with_the_plain_sentence() {
    let start = Instant::now();
    let clock = Cell::new(start);
    let readings = Cell::new(bytes(100 * GIB, 2 * GIB));
    let looks = Cell::new(0);
    let mut reserve = watch(&clock, &readings, &looks);
    reserve.check().unwrap();
    readings.set(bytes(100 * GIB, GIB / 2));
    clock.set(start + CHECK_INTERVAL);
    let error = reserve.check().unwrap_err();
    assert_eq!(error.text, "There is not enough free space to finish.");
    assert!(reserve.reached());
    // Room freed elsewhere afterwards does not restart the stopped work.
    readings.set(bytes(100 * GIB, 50 * GIB));
    clock.set(start + 10 * CHECK_INTERVAL);
    assert!(reserve.check().is_err());
    assert_eq!(looks.get(), 2, "a reached reserve is not measured again");
}

#[test]
fn a_look_that_fails_stops_the_work_and_says_why() {
    let mut reserve = Reserve::new(
        || Err(std::io::ErrorKind::NotConnected.into()),
        Instant::now,
    );
    let error = reserve.check().unwrap_err();
    assert!(
        error
            .text
            .starts_with("Could not check how much free space is left there: "),
        "{}",
        error.text
    );
    assert!(!reserve.reached(), "it is not the reserve that stopped it");
    assert_eq!(reserve.stopped(), Some(&error));
    assert!(reserve.check().is_err(), "the stopped work stays stopped");
}

#[test]
fn a_test_watch_states_nothing_and_never_stops_the_work() {
    let mut reserve = Reserve::unmeasured();
    reserve.check().unwrap();
    assert!(reserve.stopped().is_none());
}

#[test]
fn shares_of_a_filesystem_are_rounded_up_so_none_is_ever_zero() {
    for total in [1, 7, 99] {
        assert!(inodes(total, 0).below_reserve(), "{total}");
        assert!(!inodes(total, 1).below_reserve(), "{total}");
    }
    assert!(inodes(150, 1).below_reserve());
    assert!(!inodes(150, 2).below_reserve());
    let total = 300 * GIB + 1;
    assert_eq!(bytes(total, 0).reserve_bytes(), total.div_ceil(100));
}

#[test]
fn copy_and_move_need_only_what_is_free_and_judge_no_unstated_size() {
    assert!(bytes(10 * GIB, GIB).holds(GIB));
    assert!(!bytes(10 * GIB, GIB).holds(GIB + 1));
    // The reserve is for operations whose size is unknown, never for these.
    assert!(bytes(10 * GIB, GIB / 2).below_reserve() && bytes(10 * GIB, GIB / 2).holds(GIB / 2));
    assert!(bytes(0, 0).holds(u64::MAX));
}
