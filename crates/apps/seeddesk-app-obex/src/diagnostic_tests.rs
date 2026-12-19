use super::*;

#[test]
fn admission_requires_uniform_nonzero_account_ids_and_zero_caps_on_both_processes() {
    let account: BTreeMap<String, Vec<u64>> = [
        ("Uid", vec![1000; 4]),
        ("Gid", vec![1000; 4]),
        ("CapEff", vec![0]),
        ("CapPrm", vec![0]),
        ("CapAmb", vec![0]),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value))
    .collect();
    verify_account_credentials(&account, &account).unwrap();
    for key in ["Uid", "Gid"] {
        for values in [
            vec![0; 4],
            vec![1000, 1000, 0, 1000],
            vec![1000, 1000, 1001, 1000],
            vec![1000],
        ] {
            let mut invalid = account.clone();
            invalid.insert(key.into(), values);
            // Equality with the daemon is insufficient if both receipts have
            // privileged, nonuniform or incomplete account identities.
            assert!(verify_account_credentials(&invalid, &invalid).is_err());
            assert!(verify_account_credentials(&account, &invalid).is_err());
        }
    }
    for key in ["CapEff", "CapPrm", "CapAmb"] {
        let mut privileged = account.clone();
        privileged.insert(key.into(), vec![1]);
        assert!(verify_account_credentials(&privileged, &account).is_err());
        assert!(verify_account_credentials(&account, &privileged).is_err());
        assert!(verify_account_credentials(&privileged, &privileged).is_err());
        privileged.remove(key);
        assert!(verify_account_credentials(&privileged, &account).is_err());
    }
    let mut other_group = account.clone();
    other_group.insert("Gid".into(), vec![1001; 4]);
    assert!(verify_account_credentials(&account, &other_group).is_err());
}

#[test]
fn held_process_probe_checks_its_image_and_rejects_a_stale_incarnation() {
    let mut probe = ProcessProbe::open(std::process::id()).unwrap();
    probe.verify_current().unwrap();
    let executable = std::fs::metadata("/proc/self/exe").unwrap();
    assert_eq!(
        probe.executable_identity().unwrap(),
        (executable.dev(), executable.ino())
    );
    probe.start_ticks = probe.start_ticks.wrapping_add(1);
    assert!(probe.verify_current().is_err());
}

#[test]
fn stat_observations_handle_parentheses_and_preserve_the_exact_process_identity() {
    let tail = (3..=22)
        .map(|field| field.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    let text = format!("42 (fixed ) helper) {tail}");
    let stat = parse_stat(&text, 42).unwrap();
    assert_eq!(stat.start_ticks, 22);
    assert_eq!(stat.user_ticks, 14);
    assert_eq!(stat.system_ticks, 15);
    assert_eq!(stat.minor_faults, 10);
    assert_eq!(stat.major_faults, 12);
    assert_eq!(stat.threads, 20);
    assert!(parse_stat(&text, 43).is_err());
    assert!(parse_stat("42 (helper) S 0", 42).is_err());
}

#[test]
fn missing_counters_stay_absent_and_malformed_units_never_become_measurements() {
    let values = parse_counters(
        "Rss: 12 kB\nPrivate_Dirty: 0 kB\n",
        &["Rss", "Pss", "Private_Dirty"],
        Some("kB"),
    )
    .unwrap();
    assert_eq!(values["Rss"], 12);
    assert_eq!(values["Private_Dirty"], 0);
    assert!(!values.contains_key("Pss"));
    assert!(parse_counters("Rss: 12 bytes", &["Rss"], Some("kB")).is_err());
    assert!(parse_counters("Rss: 1 kB\nRss: 2 kB", &["Rss"], Some("kB")).is_err());
    assert!(parse_counters("Rss: -1 kB", &["Rss"], Some("kB")).is_err());
    assert!(parse_counters("", &["Rss"], Some("kB")).is_err());
}

#[test]
fn clock_frequency_requires_the_kernel_receipt_and_has_no_default() {
    let vector = |pairs: &[(usize, usize)]| {
        pairs
            .iter()
            .flat_map(|(key, value)| key.to_ne_bytes().into_iter().chain(value.to_ne_bytes()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        parse_clock_ticks(&vector(&[(6, 4096), (17, 250), (0, 0)])).unwrap(),
        250
    );
    assert!(parse_clock_ticks(&vector(&[(17, 0), (0, 0)])).is_err());
    assert!(parse_clock_ticks(&vector(&[(0, 0), (17, 250)])).is_err());
    assert!(parse_clock_ticks(&[17]).is_err());
}
