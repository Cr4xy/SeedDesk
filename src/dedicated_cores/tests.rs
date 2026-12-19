use std::collections::BTreeSet;

use super::hierarchy::unified_group;
use super::*;

#[test]
fn a_request_reads_back_exactly_as_it_was_written() {
    for wanted in [
        Wanted::Ask,
        Wanted::GiveBack,
        Wanted::Cores(1),
        Wanted::Cores(255),
    ] {
        let request = CoresRequest {
            pid: 4242,
            start_ticks: 0x0102_0304_0506_0708,
            wanted,
        };
        let bytes = request.encode();
        assert_eq!(&bytes[..4], b"SDC1");
        assert_eq!(CoresRequest::decode(&bytes), Some(request));
    }
    let bytes = CoresRequest {
        pid: 7,
        start_ticks: 9,
        wanted: Wanted::Cores(4),
    }
    .encode();
    assert_eq!(&bytes[16..], &4_u32.to_le_bytes());
}

#[test]
fn a_request_for_no_process_or_an_impossible_number_of_cores_is_refused() {
    let request = |pid: u32, cores: u32| {
        let mut bytes = CoresRequest {
            pid,
            start_ticks: 1,
            wanted: Wanted::Ask,
        }
        .encode();
        bytes[16..].copy_from_slice(&cores.to_le_bytes());
        CoresRequest::decode(&bytes)
    };
    assert_eq!(request(0, 1), None);
    assert_eq!(request(1, 1), None);
    assert_eq!(request(u32::MAX, 1), None, "no PID is that large");
    assert_eq!(request(4242, 256), None);
    assert_eq!(request(4242, u32::MAX - 1), None);
    assert!(request(4242, ASK_ONLY).is_some());
    let mut priority = request(4242, 1).map(CoresRequest::encode).unwrap();
    priority[..4].copy_from_slice(b"SDP1");
    assert_eq!(
        CoresRequest::decode(&priority),
        None,
        "a priority request is not one"
    );
}

#[test]
fn every_outcome_and_answer_survives_its_bytes_and_nothing_else_is_one() {
    for byte in 0..=u8::MAX {
        match CoresOutcome::from_byte(byte) {
            Some(outcome) => assert_eq!(outcome.byte(), byte),
            None => assert!(byte == 0 || byte > 8, "byte {byte}"),
        }
    }
    let answer = CoresAnswer {
        outcome: CoresOutcome::NotThatMany,
        held: 2,
        most: 6,
    };
    assert_eq!(CoresAnswer::decode(answer.encode()), Some(answer));
    assert_eq!(CoresAnswer::decode([0, 1, 2]), None);
}

/// A two-cache desktop: sixteen cores, each with two CPUs, the first eight
/// sharing the larger cache. The launch's reserve is cores 0 to 3.
fn two_cache_desktop() -> CoreMap {
    let cores = (0..16_u32)
        .map(|core| {
            let (cache, bytes) = if core < 8 {
                ((0..16).collect(), 64 << 20)
            } else {
                ((16..32).collect(), 32 << 20)
            };
            (BTreeSet::from([2 * core, 2 * core + 1]), cache, bytes)
        })
        .collect();
    CoreMap::from_topology(cores, &cpus("0-7")).expect("a two-cache desktop topology")
}

fn cpus(list: &str) -> BTreeSet<u32> {
    crate::resource_control::parse_cpu_list(list).expect("a CPU list")
}

fn list(cpus: &BTreeSet<u32>) -> String {
    crate::resource_control::format_cpu_list(cpus)
}

#[test]
fn a_few_cores_come_from_the_large_cache_and_leave_the_reserve_at_home() {
    let map = two_cache_desktop();
    let undivided = map.undivided();
    assert_eq!(list(&map.background_cpus(&undivided)), "8-31");
    assert_eq!(map.most_dedicated(), 8);
    let four = map.dedicate(&undivided, 1, 4).expect("four cores are free");
    assert_eq!(list(&map.dedicated_cpus(&four, 1)), "8-15");
    assert_eq!(list(&map.reserve_cpus(&four)), "0-7");
    assert_eq!(list(&map.background_cpus(&four)), "16-31");
    let one = map.dedicate(&undivided, 1, 1).expect("one core is free");
    assert_eq!(list(&map.dedicated_cpus(&one, 1)), "8-9");
}

#[test]
fn eight_cores_take_the_whole_large_cache_and_the_reserve_moves_out_of_its_way() {
    let map = two_cache_desktop();
    let eight = map
        .dedicate(&map.undivided(), 1, 8)
        .expect("eight cores are free");
    assert_eq!(list(&map.dedicated_cpus(&eight, 1)), "0-15");
    assert_eq!(list(&map.reserve_cpus(&eight)), "16-23");
    assert_eq!(
        list(&map.background_cpus(&eight)),
        "24-31",
        "background work keeps what neither has, as many cores as before"
    );
}

#[test]
fn the_reserve_takes_what_the_dedicated_cache_has_left_so_compilers_stay_off_it() {
    let map = two_cache_desktop();
    let six = map
        .dedicate(&map.undivided(), 1, 6)
        .expect("six cores are free");
    assert_eq!(list(&map.dedicated_cpus(&six, 1)), "0-3,8-15");
    assert_eq!(list(&map.reserve_cpus(&six)), "4-7,16-19");
    let background = map.background_cpus(&six);
    assert_eq!(list(&background), "20-31");
    assert!(
        background.iter().all(|cpu| *cpu / 2 >= 8),
        "no compiler shares the dedicated program's cache"
    );
}

#[test]
fn two_dedications_share_one_maximum() {
    let map = two_cache_desktop();
    let first = map.dedicate(&map.undivided(), 1, 4).expect("four cores");
    assert_eq!(map.most_for(&first, None), 4);
    assert_eq!(map.most_for(&first, Some(1)), 8);
    assert_eq!(map.dedicate(&first, 2, 5), None, "only four are left");
    let both = map.dedicate(&first, 2, 4).expect("four more");
    assert_eq!(
        list(&map.dedicated_cpus(&both, 1)),
        "8-15",
        "the first keeps its cores"
    );
    assert_eq!(
        list(&map.dedicated_cpus(&both, 2)),
        "0-7",
        "the second takes the rest of the large cache"
    );
    assert_eq!(list(&map.reserve_cpus(&both)), "16-23");
    assert_eq!(list(&map.background_cpus(&both)), "24-31");
    assert_eq!(map.most_for(&both, None), 0);
    assert_eq!(map.dedicate(&both, 3, 1), None);

    // The first ends: the reserve takes the cores it left on the cache the
    // second still uses, rather than staying where compilers would go.
    let second = map.give_back(&both, 1);
    assert_eq!(list(&map.reserve_cpus(&second)), "8-15");
    assert_eq!(list(&map.background_cpus(&second)), "16-31");
    assert_eq!(map.give_back(&second, 2), map.undivided());
}

#[test]
fn a_dedication_that_grows_or_shrinks_keeps_the_cores_it_had() {
    let map = two_cache_desktop();
    let four = map.dedicate(&map.undivided(), 1, 4).expect("four");
    let six = map.dedicate(&four, 1, 6).expect("six");
    assert!(map
        .dedicated_cpus(&four, 1)
        .is_subset(&map.dedicated_cpus(&six, 1)));
    let two = map.dedicate(&six, 1, 2).expect("two");
    assert!(map
        .dedicated_cpus(&two, 1)
        .is_subset(&map.dedicated_cpus(&six, 1)));
    assert_eq!(map.dedicate(&two, 1, 0).expect("none"), map.undivided());
}

#[test]
fn a_dedication_wider_than_every_cache_spans_the_largest_first() {
    let cores = (0..4_u32)
        .map(|core| {
            let cache = if core < 2 { cpus("0-1") } else { cpus("2-3") };
            (BTreeSet::from([core]), cache, if core < 2 { 1 } else { 2 })
        })
        .collect();
    let map = CoreMap::from_topology(cores, &BTreeSet::new()).expect("a machine");
    assert_eq!(map.most_dedicated(), 2);
    let two = map.dedicate(&map.undivided(), 1, 2).expect("two");
    assert_eq!(
        list(&map.dedicated_cpus(&two, 1)),
        "2-3",
        "the larger cache's"
    );
    assert_eq!(list(&map.background_cpus(&two)), "0-1");
}

#[test]
fn a_machine_too_small_to_spare_a_core_offers_none() {
    let single = |count: u32, reserve: &str| {
        let cores = (0..count)
            .map(|core| (BTreeSet::from([core]), (0..count).collect(), 1))
            .collect();
        let reserve = if reserve.is_empty() {
            BTreeSet::new()
        } else {
            cpus(reserve)
        };
        CoreMap::from_topology(cores, &reserve).expect("a machine")
    };
    assert_eq!(single(1, "").most_dedicated(), 0);
    assert_eq!(single(2, "0").most_dedicated(), 0);
    let map = single(2, "0");
    assert_eq!(map.dedicate(&map.undivided(), 1, 1), None);
    assert_eq!(single(8, "0-1").most_dedicated(), 4);
}

#[test]
fn a_reserve_that_splits_a_core_or_a_cpu_in_two_cores_is_no_machine() {
    let cores = vec![(cpus("0,2"), cpus("0-3"), 1), (cpus("1,3"), cpus("0-3"), 1)];
    assert!(CoreMap::from_topology(cores.clone(), &cpus("0")).is_err());
    assert!(CoreMap::from_topology(cores, &cpus("0,2")).is_ok());
    let twice = vec![(cpus("0-1"), cpus("0-2"), 1), (cpus("1-2"), cpus("0-2"), 1)];
    assert!(CoreMap::from_topology(twice, &BTreeSet::new()).is_err());
}

#[test]
fn only_numbered_top_level_groups_are_dedications() {
    assert!(is_dedication_group("/seeddesk-dedicated-cores-12"));
    for group in [
        "seeddesk-dedicated-cores-12",
        "/seeddesk-dedicated-cores-",
        "/seeddesk-dedicated-cores-1x",
        "/user.slice/seeddesk-dedicated-cores-1",
        "/seeddesk-background-work.service",
    ] {
        assert!(!is_dedication_group(group), "{group}");
    }
}

#[test]
fn the_kernels_records_are_read_as_the_kernel_writes_them() {
    assert_eq!(
        unified_group("12:pids:/x\n0::/user.slice/a\n"),
        Some("/user.slice/a")
    );
}
