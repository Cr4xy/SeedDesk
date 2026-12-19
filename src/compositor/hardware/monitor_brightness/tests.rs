use super::*;
use std::{collections::VecDeque, sync::atomic::AtomicUsize, time::Duration};

fn target() -> PhysicalOutputTarget {
    PhysicalOutputTarget {
        name: "card0-DP-1".into(),
        incarnation: 7,
        capability_revision: 9,
        monitor_fingerprint: Some("a".repeat(64)),
    }
}

fn binding() -> Binding {
    Binding {
        target: target(),
        bus: 2,
        adapter: "/fixture/i2c-2".into(),
        connector: "/fixture/DP-1".into(),
        connector_inode: (1, 2),
        adapter_inode: (1, 3),
        edid: vec![0; 128],
    }
}

#[derive(Default)]
struct Facts {
    bindings: Vec<Binding>,
    discoveries: usize,
    validations: usize,
}
struct FakeTopology(Arc<Mutex<Facts>>);

impl Topology for FakeTopology {
    fn discover(&mut self, _: &[PhysicalOutputTarget]) -> Result<Vec<Binding>, Failure> {
        let mut facts = self.0.lock().unwrap();
        facts.discoveries += 1;
        Ok(facts.bindings.clone())
    }
    fn validate(&mut self, binding: &Binding) -> Result<(), Failure> {
        let mut facts = self.0.lock().unwrap();
        facts.validations += 1;
        if facts.bindings.contains(binding) {
            Ok(())
        } else {
            Err(Failure::Changed)
        }
    }
}

type Hook = Box<dyn FnOnce(&Guard) + Send>;
struct FakeTransport {
    replies: VecDeque<Result<Reading, Failure>>,
    writes: Vec<u16>,
    hook: Option<Hook>,
    clock: Duration,
    delay: Duration,
    quarantine: bool,
    dropped: Arc<AtomicUsize>,
}
impl Transport for FakeTransport {
    fn read(&mut self, _: &Binding, _: &Guard) -> Result<Reading, Failure> {
        self.clock += self.delay;
        self.replies.pop_front().unwrap_or(Ok(Reading {
            level: 40,
            maximum: 100,
        }))
    }
    fn write(
        &mut self,
        _: &Binding,
        level: u16,
        _: u16,
        guard: &Guard,
    ) -> Result<Reading, Failure> {
        guard.check()?;
        self.writes.push(level);
        self.clock += self.delay;
        if let Some(hook) = self.hook.take() {
            hook(guard);
        }
        self.replies.pop_front().unwrap_or(Ok(Reading {
            level,
            maximum: 100,
        }))
    }
    fn quarantined(&mut self) -> bool {
        self.quarantine
    }
}
impl Drop for FakeTransport {
    fn drop(&mut self) {
        self.dropped.fetch_add(1, Ordering::Relaxed);
    }
}

fn power_result(request: u64, outcome: PowerOutcome) -> PowerResult {
    PowerResult { request, outcome }
}

struct Fixture {
    monitor: Arc<MonitorBrightness>,
    worker: Worker<FakeTopology, FakeTransport>,
    facts: Arc<Mutex<Facts>>,
}

impl Fixture {
    fn new() -> Self {
        let monitor = Arc::new(MonitorBrightness::inert());
        let facts = Arc::new(Mutex::new(Facts {
            bindings: vec![binding()],
            ..Default::default()
        }));
        let worker = Worker {
            shared: Arc::clone(&monitor.shared),
            topology: FakeTopology(Arc::clone(&facts)),
            transport: FakeTransport {
                replies: VecDeque::new(),
                writes: Vec::new(),
                hook: None,
                clock: Duration::ZERO,
                delay: Duration::ZERO,
                quarantine: false,
                dropped: Arc::new(AtomicUsize::new(0)),
            },
            wake: monitor.shared.changed.subscribe().unwrap(),
        };
        monitor.update_targets(vec![target()]);
        monitor.set_active(true);
        Self {
            monitor,
            worker,
            facts,
        }
    }
    fn discovered() -> Self {
        let mut fixture = Self::new();
        fixture.discover();
        fixture
    }
    fn discover(&mut self) {
        assert!(self.worker.step());
        assert_eq!(self.monitor.snapshot().controls.len(), 1);
    }
    fn write(&self, request: u64, level: u32) {
        assert!(self.monitor.submit(PowerOperation::DeviceBrightness {
            request,
            device: binding().id(),
            level
        }));
    }
    fn on_write(&mut self, hook: impl FnOnce(&Guard) + Send + 'static) {
        self.worker.transport.hook = Some(Box::new(hook));
    }
    fn discoveries(&self) -> usize {
        self.facts.lock().unwrap().discoveries
    }
    fn level(&self) -> u32 {
        self.monitor.snapshot().controls[0].level
    }
    fn outcome(&self) -> Option<PowerResult> {
        self.monitor.snapshot().last_result
    }
    #[track_caller]
    fn assert_outcome(&self, outcome: PowerOutcome) {
        assert_eq!(self.outcome().unwrap().outcome, outcome);
    }
    #[track_caller]
    fn assert_result(&self, request: u64, outcome: PowerOutcome) {
        assert_eq!(self.outcome(), Some(power_result(request, outcome)));
    }
}

#[test]
fn latest_request_per_target_is_bounded_and_native_zero_is_permitted() {
    let mut fixture = Fixture::discovered();
    for request in 1..=1000 {
        fixture.write(request, (request % 101) as u32);
        fixture.monitor.take_results();
    }
    assert_eq!(
        fixture.monitor.shared.state.lock().unwrap().pending.len(),
        1
    );
    assert!(fixture.worker.step());
    assert_eq!(fixture.worker.transport.writes, vec![(1000 % 101) as u16]);
    fixture.assert_result(1000, PowerOutcome::Accepted);
    fixture.write(1001, 0);
    assert!(fixture.worker.step());
    assert_eq!(fixture.level(), 0);
    fixture.write(1002, 101);
    fixture.assert_outcome(PowerOutcome::Failed);
    assert!(!fixture.worker.step());
}

#[test]
fn worker_rediscovers_only_on_topology_resume_or_explicit_refresh() {
    let mut fixture = Fixture::discovered();
    for _ in 0..100 {
        assert!(!fixture.worker.step());
        fixture.monitor.update_targets(vec![target()]);
    }
    assert_eq!(fixture.discoveries(), 1);
    fixture.monitor.refresh(4);
    assert!(fixture.worker.step());
    assert_eq!(fixture.discoveries(), 2);
    fixture.monitor.set_active(false);
    fixture.monitor.set_active(true);
    assert!(fixture.worker.step());
    assert_eq!(fixture.discoveries(), 3);
}

#[test]
fn inactive_and_sleep_boundaries_cancel_queued_and_inflight_writes() {
    let mut fixture = Fixture::discovered();
    fixture.write(1, 60);
    fixture.monitor.set_active(false);
    assert!(!fixture.worker.step());
    assert!(fixture.worker.transport.writes.is_empty());
    fixture.assert_outcome(PowerOutcome::Unavailable);
    fixture.monitor.set_active(true);
    fixture.discover();
    fixture.write(2, 60);
    let monitor = Arc::clone(&fixture.monitor);
    fixture.on_write(move |_| monitor.set_active(false));
    assert!(fixture.worker.step());
    fixture.assert_result(2, PowerOutcome::Unavailable);
    assert_eq!(fixture.level(), 40);
    assert!(!fixture.monitor.snapshot().controls[0].writable);
}

#[test]
fn a_delayed_superseded_transfer_cannot_publish_old_success_or_readback() {
    let mut fixture = Fixture::discovered();
    fixture.write(1, 60);
    let monitor = Arc::clone(&fixture.monitor);
    fixture.worker.transport.delay = Duration::from_secs(100);
    fixture.on_write(move |_| {
        monitor.submit(PowerOperation::DeviceBrightness {
            request: 2,
            device: binding().id(),
            level: 70,
        });
    });
    assert!(fixture.worker.step());
    assert_eq!(fixture.level(), 40);
    assert_ne!(
        fixture.outcome(),
        Some(power_result(1, PowerOutcome::Accepted))
    );
    assert!(fixture.worker.step());
    fixture.assert_result(2, PowerOutcome::Accepted);
    assert_eq!(fixture.worker.transport.writes, vec![60, 70]);
    assert_eq!(fixture.worker.transport.clock, Duration::from_secs(200));
}

#[test]
fn disconnect_or_swap_before_dispatch_and_after_readback_never_succeeds() {
    let mut fixture = Fixture::discovered();
    fixture.write(1, 60);
    fixture.facts.lock().unwrap().bindings.clear();
    assert!(fixture.worker.step());
    assert!(fixture.worker.transport.writes.is_empty());
    fixture.assert_outcome(PowerOutcome::DeviceChanged);
    fixture.facts.lock().unwrap().bindings = vec![binding()];
    fixture.monitor.refresh(2);
    fixture.discover();
    fixture.write(3, 60);
    let facts = Arc::clone(&fixture.facts);
    fixture.on_write(move |_| {
        facts.lock().unwrap().bindings[0].target.monitor_fingerprint = Some("b".repeat(64));
    });
    assert!(fixture.worker.step());
    fixture.assert_outcome(PowerOutcome::DeviceChanged);
    assert!(fixture.monitor.snapshot().controls.is_empty());
}

#[test]
fn stale_incarnation_and_capability_revision_refuse_old_controls() {
    for change_incarnation in [false, true] {
        let mut fixture = Fixture::discovered();
        fixture.write(1, 60);
        let mut changed = target();
        if change_incarnation {
            changed.incarnation += 1;
        } else {
            changed.capability_revision += 1;
        }
        fixture.monitor.update_targets(vec![changed]);
        fixture.assert_outcome(PowerOutcome::DeviceChanged);
        fixture.write(2, 60);
        fixture.assert_result(2, PowerOutcome::DeviceChanged);
        assert!(fixture.worker.step());
        assert!(fixture.worker.transport.writes.is_empty());
    }
}

#[test]
fn duplicate_bus_or_edid_is_unavailable_and_never_probed() {
    for duplicate_bus in [false, true] {
        let mut fixture = Fixture::new();
        let mut other = binding();
        other.target.name = "card0-HDMI-A-1".into();
        if duplicate_bus {
            other.target.monitor_fingerprint = Some("b".repeat(64));
        } else {
            other.bus = 3;
        }
        fixture
            .monitor
            .update_targets(vec![target(), other.target.clone()]);
        fixture.facts.lock().unwrap().bindings.push(other);
        fixture.monitor.refresh(1);
        assert!(fixture.worker.step());
        assert!(fixture.monitor.snapshot().controls.is_empty());
        fixture.assert_outcome(PowerOutcome::DeviceChanged);
        assert_eq!(fixture.worker.transport.clock, Duration::ZERO);
    }
}

#[test]
fn failed_refused_and_mismatched_readbacks_never_become_success() {
    for response in [
        Err(Failure::Io),
        Err(Failure::Unavailable),
        Err(Failure::Reply),
        Ok(Reading {
            level: 59,
            maximum: 100,
        }),
        Ok(Reading {
            level: 60,
            maximum: 99,
        }),
    ] {
        let mut fixture = Fixture::discovered();
        fixture.write(1, 60);
        fixture.worker.transport.replies.push_back(response);
        assert!(fixture.worker.step());
        assert_ne!(fixture.outcome().unwrap().outcome, PowerOutcome::Accepted);
        assert_eq!(fixture.level(), 40);
    }
}

#[test]
fn quarantine_stops_dispatch_until_death_and_a_fresh_explicit_refresh() {
    let mut fixture = Fixture::discovered();
    fixture.write(1, 60);
    fixture.worker.transport.quarantine = true;
    fixture
        .worker
        .transport
        .replies
        .push_back(Err(Failure::Timeout));
    assert!(fixture.worker.step());
    assert!(fixture.monitor.snapshot().quarantined);
    fixture.write(2, 70);
    fixture.assert_outcome(PowerOutcome::Busy);
    assert!(!fixture.worker.step());
    fixture.monitor.refresh(3);
    assert!(fixture.worker.step());
    fixture.assert_outcome(PowerOutcome::Busy);
    fixture.worker.transport.quarantine = false;
    assert!(!fixture.worker.step());
    fixture.monitor.refresh(4);
    fixture.discover();
    fixture.write(5, 70);
    assert!(fixture.worker.step());
    fixture.assert_outcome(PowerOutcome::Accepted);
    assert_eq!(fixture.worker.transport.writes, vec![60, 70]);
}

#[test]
fn dropping_the_owner_cancels_work_and_releases_the_transport_without_dispatch() {
    let mut fixture = Fixture::discovered();
    fixture.write(1, 60);
    let dropped = Arc::clone(&fixture.worker.transport.dropped);
    drop(fixture.monitor);
    assert!(!fixture.worker.step());
    assert!(fixture.worker.transport.writes.is_empty());
    drop(fixture.worker);
    assert_eq!(dropped.load(Ordering::Relaxed), 1);
}

#[test]
fn publications_are_readable_after_observable_changes() {
    let fixture = Fixture::new();
    let wake = fixture.monitor.publications();
    fixture.monitor.set_active(false);
    assert!(seeddesk_wait::ready(
        &*wake,
        seeddesk_wait::Interest::Readable,
        &seeddesk_wait::Now
    )
    .unwrap());
}

#[test]
fn completion_publication_retains_every_superseded_and_cancelled_request_once() {
    let mut fixture = Fixture::discovered();
    fixture.write(1, 50);
    fixture.write(2, 60);
    fixture.write(3, 70);
    fixture.monitor.set_active(false);
    let results = fixture.monitor.take_results();
    assert_eq!(
        results,
        vec![
            power_result(1, PowerOutcome::Busy),
            power_result(2, PowerOutcome::Busy),
            power_result(3, PowerOutcome::Unavailable),
        ]
    );
    assert!(fixture.monitor.take_results().is_empty());
    assert!(!fixture.worker.step());
    assert!(fixture.monitor.take_results().is_empty());
}

#[test]
fn keyboard_refreshes_do_not_discover_or_reserve_monitor_requests() {
    let mut fixture = Fixture::discovered();
    assert!(!fixture.monitor.submit(PowerOperation::RefreshBrightness {
        request: 1,
        kind: BrightnessKind::Keyboard
    }));
    assert!(fixture.monitor.take_results().is_empty());
    assert!(!fixture.worker.step());
    assert_eq!(fixture.discoveries(), 1);
}

#[test]
fn monitor_observations_leave_capacity_for_all_sixteen_keyboard_controls() {
    let mut fixture = Fixture::new();
    let bindings: Vec<_> = (0..48)
        .map(|index| {
            let mut binding = binding();
            binding.bus = index;
            binding.target.name = format!("card0-DP-{}", index + 1);
            binding.target.monitor_fingerprint = Some(format!("{index:064x}"));
            binding
        })
        .collect();
    fixture.monitor.update_targets(
        bindings
            .iter()
            .map(|binding| binding.target.clone())
            .collect(),
    );
    fixture.facts.lock().unwrap().bindings = bindings;
    assert!(fixture.worker.step());
    let mut controls = fixture.monitor.snapshot().controls;
    assert_eq!(controls.len(), 48);
    controls.extend((0..16).map(|index| BrightnessControl {
        id: format!("kbd:{index}"),
        name: "Keyboard".into(),
        kind: BrightnessKind::Keyboard,
        level: 0,
        maximum: 3,
        writable: true,
        output: None,
    }));
    assert_eq!(controls.len(), 64);
    crate::desktop_protocol::validate_power_state(&crate::desktop_protocol::PowerState {
        brightness_controls: controls,
        ..Default::default()
    })
    .unwrap();
    let mut extra = binding();
    extra.target.name = "card0-DP-49".into();
    extra.bus = 49;
    extra.target.monitor_fingerprint = Some(format!("{:064x}", 49));
    fixture.facts.lock().unwrap().bindings.push(extra);
    let targets = fixture
        .facts
        .lock()
        .unwrap()
        .bindings
        .iter()
        .map(|binding| binding.target.clone())
        .collect();
    fixture.monitor.update_targets(targets);
    assert!(fixture.worker.step());
    assert!(fixture.monitor.snapshot().controls.len() <= 48);
}
