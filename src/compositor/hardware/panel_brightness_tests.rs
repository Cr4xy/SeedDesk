use super::super::session_brightness::AttributeWriter;
use super::*;
use std::os::unix::fs::symlink;

fn edid() -> Vec<u8> {
    let mut bytes = vec![0u8; 128];
    bytes[..8].copy_from_slice(&[0, 255, 255, 255, 255, 255, 255, 0]);
    bytes[8..10].copy_from_slice(&0x4c2du16.to_be_bytes());
    bytes[10..12].copy_from_slice(&1u16.to_le_bytes());
    bytes[18] = 1;
    bytes[19] = 4;
    bytes[127] = 0u8.wrapping_sub(
        bytes[..127]
            .iter()
            .fold(0u8, |sum, byte| sum.wrapping_add(*byte)),
    );
    bytes
}
struct Fixture {
    _root: tempfile::TempDir,
    topology: Topology,
    target: PhysicalOutputTarget,
    connector: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let backlights = root.path().join("backlights");
        let drm = root.path().join("drm");
        let connector = root.path().join("devices/gpu/card0-eDP-1");
        fs::create_dir_all(&backlights).unwrap();
        fs::create_dir_all(&drm).unwrap();
        fs::create_dir_all(&connector).unwrap();
        seeddesk_atomic_file::write(connector.join("edid"), edid()).unwrap();
        seeddesk_atomic_file::write(connector.join("status"), "connected\n").unwrap();
        symlink(&connector, drm.join("card0-eDP-1")).unwrap();
        let target = PhysicalOutputTarget {
            name: "card0-eDP-1".into(),
            incarnation: 1,
            capability_revision: 2,
            monitor_fingerprint: DisplayMonitorIdentity::from_edid(&edid())
                .fingerprint()
                .map(str::to_owned),
        };
        Self {
            _root: root,
            topology: Topology { backlights, drm },
            target,
            connector,
        }
    }
    fn light(&self, name: &str, device: &Path) -> PathBuf {
        let path = self.topology.backlights.join(name);
        fs::create_dir_all(&path).unwrap();
        symlink(device, path.join("device")).unwrap();
        seeddesk_atomic_file::write(path.join("brightness"), "500").unwrap();
        seeddesk_atomic_file::write(path.join("max_brightness"), "1000").unwrap();
        path
    }
    fn discover(&self) -> Vec<Binding> {
        self.topology.discover(std::slice::from_ref(&self.target))
    }
}

#[test]
fn panel_association_requires_kernel_ancestry_exact_edid_and_unambiguous_control() {
    let f = Fixture::new();
    f.light("friendly-panel-name", f.connector.parent().unwrap());
    assert!(
        f.discover().is_empty(),
        "a shared GPU ancestor is not a connector association"
    );
    let light = f.light("kernel-panel", &f.connector);
    let found = f.discover();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].path, light);
    assert_eq!(found[0].light.target, f.target);
    f.light("second-panel-control", &f.connector);
    assert!(
        f.discover().is_empty(),
        "multiple controls may not guess a preferred provider"
    );
}

#[test]
fn complete_discovery_keeps_valid_panels_beyond_old_inventory_cutoffs() {
    let f = Fixture::new();
    for index in 0..65 {
        f.light(&format!("unrelated-{index}"), f.connector.parent().unwrap());
    }
    let mut targets = Vec::new();
    for index in 1..=17 {
        let name = format!("card0-eDP-{index}");
        let connector = f.connector.parent().unwrap().join(&name);
        if index != 1 {
            fs::create_dir_all(&connector).unwrap();
            seeddesk_atomic_file::write(connector.join("edid"), edid()).unwrap();
            seeddesk_atomic_file::write(connector.join("status"), "connected\n").unwrap();
            symlink(&connector, f.topology.drm.join(&name)).unwrap();
        }
        f.light(&format!("panel-{index}"), &connector);
        targets.push(PhysicalOutputTarget {
            name,
            ..f.target.clone()
        });
    }
    let discovered = f.topology.discover(&targets);
    assert_eq!(
        discovered.len(),
        targets.len(),
        "kernel enumeration order must not discard a supported target"
    );
    for target in &targets {
        assert!(discovered
            .iter()
            .any(|binding| &binding.light.target == target));
    }
    let observation = PowerState {
        panel_backlights: discovered
            .iter()
            .map(|binding| binding.light.clone())
            .collect(),
        ..PowerState::default()
    };
    validate_power_state(&observation).unwrap();
}

#[test]
fn native_writes_revalidate_custody_before_logind_is_asked_by_name() {
    let f = Fixture::new();
    let path = f.light("panel", &f.connector);
    let binding = f.discover().remove(0);
    assert!(binding.light.writable);
    let mut logind = AttributeWriter::new(&f.topology.backlights);
    assert_eq!(
        f.topology.write(&binding, 600, &mut logind, || true),
        Ok(600)
    );
    assert_eq!(logind.writes, vec![("backlight", "panel".to_owned(), 600)]);
    assert_eq!(fs::read_to_string(path.join("brightness")).unwrap(), "600");
    assert_eq!(
        f.topology.write(&binding, 700, &mut logind, || false),
        Err(PowerOutcome::DeviceChanged)
    );
    assert_eq!(fs::read_to_string(path.join("brightness")).unwrap(), "600");
    fs::rename(&path, f.topology.backlights.join("retired")).unwrap();
    let replacement = f.light("panel", &f.connector);
    assert_eq!(
        f.topology.write(&binding, 700, &mut logind, || true),
        Err(PowerOutcome::DeviceChanged)
    );
    assert_eq!(logind.writes.len(), 1, "a replaced panel reached logind");
    assert_eq!(
        fs::read_to_string(replacement.join("brightness")).unwrap(),
        "500"
    );
}

#[test]
fn a_logind_refusal_is_reported_and_an_unreached_level_is_put_back() {
    struct Logind {
        answer: PowerOutcome,
        writes: Vec<u32>,
    }
    impl BrightnessWriter for Logind {
        fn set(&mut self, subsystem: &'static str, name: &str, value: u32) -> PowerOutcome {
            assert_eq!((subsystem, name), ("backlight", "panel"));
            self.writes.push(value);
            self.answer
        }
    }
    let f = Fixture::new();
    f.light("panel", &f.connector);
    let binding = f.discover().remove(0);
    for answer in [PowerOutcome::Unavailable, PowerOutcome::Failed] {
        let mut logind = Logind {
            answer,
            writes: Vec::new(),
        };
        assert_eq!(
            f.topology.write(&binding, 700, &mut logind, || true),
            Err(answer)
        );
        assert_eq!(logind.writes, [700]);
    }
    // logind answered, but the panel still reads its old level: the old
    // level is asked for again.
    let mut logind = Logind {
        answer: PowerOutcome::Accepted,
        writes: Vec::new(),
    };
    assert_eq!(
        f.topology.write(&binding, 700, &mut logind, || true),
        Err(PowerOutcome::Failed)
    );
    assert_eq!(logind.writes, [700, 500]);
}

#[test]
fn disconnect_monitor_replacement_and_changed_native_range_are_unavailable() {
    let f = Fixture::new();
    let path = f.light("panel", &f.connector);
    let binding = f.discover().remove(0);
    let mut logind = AttributeWriter::new(&f.topology.backlights);
    seeddesk_atomic_file::write(f.connector.join("status"), "disconnected").unwrap();
    assert!(f.discover().is_empty());
    assert_eq!(
        f.topology.write(&binding, 700, &mut logind, || true),
        Err(PowerOutcome::DeviceChanged)
    );
    seeddesk_atomic_file::write(f.connector.join("status"), "connected").unwrap();
    seeddesk_atomic_file::write(path.join("max_brightness"), "900").unwrap();
    assert_eq!(
        f.topology.write(&binding, 700, &mut logind, || true),
        Err(PowerOutcome::DeviceChanged)
    );
    seeddesk_atomic_file::write(f.connector.join("edid"), []).unwrap();
    assert!(f.discover().is_empty());
    assert!(logind.writes.is_empty());
    assert_eq!(fs::read_to_string(path.join("brightness")).unwrap(), "500");
}

#[test]
fn native_manual_and_percentage_requests_fence_older_automatic_work() {
    let f = Fixture::new();
    f.light("panel", &f.connector);
    let binding = f.discover().remove(0);
    let monitor = PanelBrightness::inert();
    {
        let mut state = monitor.shared.state.lock().unwrap();
        state.active = true;
        state.automatic = Some(f.target.clone());
        state.devices = vec![binding.clone()];
    }
    let automatic = |request, manual_serial| PowerOperation::PanelBrightness {
        request,
        target: f.target.clone(),
        device: binding.light.id.clone(),
        level: 600,
        manual_serial,
    };
    assert!(monitor.submit(&automatic(1, 0)));
    assert!(monitor.submit(&PowerOperation::Brightness {
        request: 2,
        device: binding.legacy_id.clone(),
        percent: 30
    }));
    assert_eq!(monitor.snapshot()[0].manual_serial, 1);
    let queued = monitor
        .shared
        .state
        .lock()
        .unwrap()
        .pending
        .values()
        .next()
        .unwrap()
        .clone();
    assert_eq!(queued.request, 2);
    assert_eq!(queued.level, 300);
    assert!(!queued.automatic);
    assert!(monitor.submit(&automatic(3, 0)));
    assert!(monitor
        .take_results()
        .iter()
        .any(|result| result.request == 3 && result.outcome == PowerOutcome::DeviceChanged));
    assert!(monitor.submit(&PowerOperation::DeviceBrightness {
        request: 4,
        device: binding.light.id.clone(),
        level: 0
    }));
    assert_eq!(
        monitor.snapshot()[0].manual_serial,
        2,
        "a refused manual request still means stop automatic changes"
    );
    assert!(monitor
        .take_results()
        .iter()
        .any(|result| result.request == 4 && result.outcome == PowerOutcome::Failed));
    monitor.permit_automatic(None);
    assert!(monitor.submit(&automatic(5, 2)));
    assert!(monitor
        .take_results()
        .iter()
        .any(|result| result.request == 5 && result.outcome == PowerOutcome::DeviceChanged));
}
