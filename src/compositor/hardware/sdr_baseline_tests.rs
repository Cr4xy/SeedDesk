//! Deterministic native-property device: no DRM node, timing or driver needed.
use super::*;
use std::cell::{Cell, RefCell};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Failure {
    Test,
    Apply,
    Readback,
    Gamma,
    CopySecond,
    ApplyAndRestore,
}

#[derive(Default)]
struct PropertyDevice {
    properties: RefCell<Vec<NativeSdrProperty>>,
    blobs: RefCell<BTreeMap<u64, Vec<u8>>>,
    copies: RefCell<Vec<u64>>,
    released: RefCell<Vec<u64>>,
    commits: RefCell<Vec<AtomicCommitFlags>>,
    gamma: RefCell<Option<NativeGamma>>,
    gamma_reads: Cell<usize>,
    gamma_writes: Cell<usize>,
    failure: Cell<Option<Failure>>,
}

fn uniform_gamma(values: &[u16]) -> NativeGamma {
    std::array::from_fn(|_| values.to_vec())
}

impl PropertyDevice {
    fn new(names: &[&'static str], failure: Option<Failure>) -> Self {
        let properties = names
            .iter()
            .enumerate()
            .map(|(i, &name)| {
                let kind = if name == "VRR_ENABLED" {
                    property::ValueType::Boolean
                } else {
                    property::ValueType::Blob
                };
                NativeSdrProperty {
                    object: std::num::NonZeroU32::new(if name == "HDR_OUTPUT_METADATA" {
                        2
                    } else {
                        1
                    })
                    .unwrap(),
                    handle: std::num::NonZeroU32::new(i as u32 + 10).unwrap().into(),
                    name,
                    desired: neutral_sdr_property(name, &kind).unwrap().unwrap(),
                    kind,
                    current: if name == "VRR_ENABLED" {
                        1
                    } else {
                        i as u64 + 20
                    },
                    mutable: true,
                    atomic_only: false, // The standard Linux property flags.
                }
            })
            .collect::<Vec<_>>();
        let blobs = properties
            .iter()
            .filter(|p| matches!(p.kind, property::ValueType::Blob))
            .map(|p| (p.current, vec![u32::from(p.handle) as u8; 8]))
            .collect();
        Self {
            properties: RefCell::new(properties),
            blobs: RefCell::new(blobs),
            failure: Cell::new(failure),
            ..Self::default()
        }
    }
    fn semantic_values(&self) -> Vec<Vec<u8>> {
        self.properties
            .borrow()
            .iter()
            .map(|p| {
                if p.current != 0 && matches!(p.kind, property::ValueType::Blob) {
                    self.blobs.borrow()[&p.current].clone()
                } else {
                    p.current.to_le_bytes().to_vec()
                }
            })
            .collect()
    }
    fn copies_released(&self) {
        assert_eq!(*self.copies.borrow(), *self.released.borrow());
    }
}

impl NativeSdrIo for PropertyDevice {
    fn properties(&self) -> Result<Vec<NativeSdrProperty>> {
        Ok(self.properties.borrow().clone())
    }
    fn value(&self, property: &NativeSdrProperty) -> Result<u64> {
        if self.failure.get() == Some(Failure::Readback) {
            self.failure.set(None);
            return Ok(999);
        }
        Ok(self
            .properties
            .borrow()
            .iter()
            .find(|p| p.handle == property.handle)
            .unwrap()
            .current)
    }
    fn legacy_gamma(&self) -> Result<Option<NativeGamma>> {
        self.gamma_reads.set(self.gamma_reads.get() + 1);
        Ok(self.gamma.borrow().clone())
    }
    fn set_gamma(&self, channels: &NativeGamma) -> Result<()> {
        self.gamma_writes.set(self.gamma_writes.get() + 1);
        *self.gamma.borrow_mut() = Some(channels.clone());
        if self.failure.get() == Some(Failure::Gamma) {
            self.failure.set(None);
            bail!("injected gamma write failure");
        }
        Ok(())
    }
    fn read_blob(&self, id: u64) -> Result<Vec<u8>> {
        Ok(self.blobs.borrow()[&id].clone())
    }
    fn copy_blob(&self, bytes: &[u8]) -> Result<u64> {
        if self.failure.get() == Some(Failure::CopySecond) && self.copies.borrow().len() == 1 {
            bail!("injected snapshot allocation failure");
        }
        let id = self.copies.borrow().len() as u64 + 100;
        self.blobs.borrow_mut().insert(id, bytes.to_vec());
        self.copies.borrow_mut().push(id);
        Ok(id)
    }
    fn destroy_blob(&self, id: u64) -> Result<()> {
        self.released.borrow_mut().push(id);
        // Releasing a userspace handle preserves only blobs a property owns.
        if !self.properties.borrow().iter().any(|p| p.current == id) {
            self.blobs.borrow_mut().remove(&id);
        }
        Ok(())
    }
    fn commit(&self, flags: AtomicCommitFlags, values: &NativeSdrValues) -> Result<()> {
        assert!(flags.contains(AtomicCommitFlags::ALLOW_MODESET));
        self.commits.borrow_mut().push(flags);
        if flags.contains(AtomicCommitFlags::TEST_ONLY) {
            ensure!(
                self.failure.get() != Some(Failure::Test),
                "injected TEST_ONLY refusal"
            );
            return Ok(());
        }
        let applying = self.commits.borrow().len() == 2;
        for (property, value) in values {
            assert!(property.mutable);
            // Deliberately accept both legacy-visible and atomic-only flags,
            // just as drm_property_change_valid_get/drm_atomic_set_property do.
            let mut properties = self.properties.borrow_mut();
            let native = properties
                .iter_mut()
                .find(|p| p.handle == property.handle)
                .unwrap();
            if matches!(native.kind, property::ValueType::Blob) {
                assert!(
                    *value == 0 || self.blobs.borrow().contains_key(value),
                    "a released inherited blob id cannot be used for rollback"
                );
                // Inherited blobs have no userspace handle owned by this
                // compositor. Resetting their last property reference frees
                // them; rollback must use the retained copy instead.
                if native.current != 0 && native.current < 100 && native.current != *value {
                    self.blobs.borrow_mut().remove(&native.current);
                }
            }
            native.current = *value;
            drop(properties);
            if applying
                && matches!(
                    self.failure.get(),
                    Some(Failure::Apply | Failure::ApplyAndRestore)
                )
            {
                bail!("injected partial apply failure");
            }
            if !applying && self.failure.get() == Some(Failure::ApplyAndRestore) {
                bail!("injected rollback failure");
            }
        }
        Ok(())
    }
}

#[test]
fn legacy_visible_native_color_properties_reset_atomically_and_verify() {
    for atomic_only in [false, true] {
        let io = PropertyDevice::new(
            &[
                "GAMMA_LUT",
                "DEGAMMA_LUT",
                "CTM",
                "VRR_ENABLED",
                "HDR_OUTPUT_METADATA",
            ],
            None,
        );
        for p in io.properties.borrow_mut().iter_mut() {
            p.atomic_only = atomic_only;
        }
        establish_native_sdr_baseline(&io).unwrap();
        assert!(io
            .properties
            .borrow()
            .iter()
            .all(|p| p.current == p.desired));
        assert_eq!(
            *io.commits.borrow(),
            [
                AtomicCommitFlags::TEST_ONLY | AtomicCommitFlags::ALLOW_MODESET,
                AtomicCommitFlags::ALLOW_MODESET,
            ]
        );
        assert_eq!(io.gamma_reads.get(), 0, "GAMMA_LUT owns the gamma state");
        io.copies_released();
        establish_native_sdr_baseline(&io).unwrap();
        assert_eq!(io.commits.borrow().len(), 2, "neutral state needs no write");
    }
}

#[test]
fn immutable_non_neutral_property_rejects_before_any_mutation_with_precise_evidence() {
    let io = PropertyDevice::new(&["GAMMA_LUT", "CTM"], None);
    io.properties.borrow_mut()[1].mutable = false;
    let error = establish_native_sdr_baseline(&io).unwrap_err().to_string();
    for detail in [
        "CTM",
        "object=1",
        "property=11",
        "mutable=false",
        "atomic_only=false",
        "current=21",
        "desired=0",
    ] {
        assert!(error.contains(detail), "missing {detail}: {error}");
    }
    assert!(io.commits.borrow().is_empty());
    assert!(io.copies.borrow().is_empty());
    // An immutable property already at neutral needs no forbidden write.
    io.properties.borrow_mut()[1].current = 0;
    establish_native_sdr_baseline(&io).unwrap();
}

#[test]
fn native_reset_failures_compensate_properties_and_legacy_gamma_and_release_snapshots() {
    for failure in [
        Failure::Test,
        Failure::Apply,
        Failure::Readback,
        Failure::Gamma,
        Failure::CopySecond,
    ] {
        let io = PropertyDevice::new(
            &["CTM", "HDR_OUTPUT_METADATA", "VRR_ENABLED"],
            Some(failure),
        );
        let gamma = uniform_gamma(&[13, 1024, 49000]);
        *io.gamma.borrow_mut() = Some(gamma.clone());
        let before = io.semantic_values();
        let error = format!("{:#}", establish_native_sdr_baseline(&io).unwrap_err());
        assert_eq!(io.semantic_values(), before, "{error}");
        assert_eq!(io.gamma.borrow().as_ref(), Some(&gamma), "{error}");
        io.copies_released();
        if failure == Failure::Test {
            assert_eq!(io.commits.borrow().len(), 1);
            assert_eq!(io.gamma_writes.get(), 0);
            for detail in [
                "CTM",
                "mutable=true",
                "atomic_only=false",
                "current=20",
                "desired=0",
            ] {
                assert!(error.contains(detail), "missing {detail}: {error}");
            }
        } else if failure == Failure::CopySecond {
            assert!(io.commits.borrow().is_empty());
        } else {
            assert_eq!(
                io.commits.borrow().len(),
                3,
                "TEST_ONLY, apply, compensation"
            );
            assert!(io.gamma_writes.get() >= 1);
        }
    }
}

#[test]
fn legacy_gamma_is_verified_and_neutralized_without_atomic_properties() {
    let io = PropertyDevice::new(&[], None);
    *io.gamma.borrow_mut() = Some(uniform_gamma(&[0, 100, 200]));
    establish_native_sdr_baseline(&io).unwrap();
    assert_eq!(*io.gamma.borrow(), Some(uniform_gamma(&[0, 32768, 65535])));
    assert_eq!(io.gamma_reads.get(), 2, "inspect and verify");
    assert!(io.commits.borrow().is_empty());
}

#[test]
fn failed_compensation_is_explicit_and_still_releases_all_snapshot_handles() {
    let io = PropertyDevice::new(
        &["CTM", "HDR_OUTPUT_METADATA"],
        Some(Failure::ApplyAndRestore),
    );
    let error = format!("{:#}", establish_native_sdr_baseline(&io).unwrap_err());
    assert!(error.contains("rollback also failed"), "{error}");
    assert!(error.contains("injected rollback failure"), "{error}");
    io.copies_released();
}

/// What a console, another compositor or a game leaves behind on each driver
/// family: an HDR signal, variable refresh and its own colour tables.
const DRIVER_PROFILES: [(&str, &[&str], bool); 3] = [
    (
        "nvidia-drm",
        &[
            "GAMMA_LUT",
            "DEGAMMA_LUT",
            "CTM",
            "VRR_ENABLED",
            "HDR_OUTPUT_METADATA",
        ],
        false,
    ),
    (
        "amdgpu",
        &["GAMMA_LUT", "VRR_ENABLED", "HDR_OUTPUT_METADATA"],
        false,
    ),
    ("a driver with legacy gamma only", &["VRR_ENABLED"], true),
];

fn neutral(io: &PropertyDevice) -> bool {
    io.properties
        .borrow()
        .iter()
        .all(|property| property.current == property.desired)
}

/// A driver that refuses the reset at one resume is left exactly as it was,
/// its neighbour is reset regardless, and the next resume resets both.
#[test]
fn a_display_that_refused_its_neutral_state_takes_it_at_the_next_resume() {
    for (driver, names, legacy_gamma) in DRIVER_PROFILES {
        for failure in [Failure::Test, Failure::Apply, Failure::Readback] {
            let failing = PropertyDevice::new(names, Some(failure));
            let neighbour = PropertyDevice::new(names, None);
            let inherited = uniform_gamma(&[0, 9_000, 40_000]);
            if legacy_gamma {
                for io in [&failing, &neighbour] {
                    *io.gamma.borrow_mut() = Some(inherited.clone());
                }
            }
            let before = failing.semantic_values();
            assert!(establish_native_sdr_baseline(&failing).is_err(), "{driver}");
            establish_native_sdr_baseline(&neighbour).unwrap();
            assert_eq!(failing.semantic_values(), before, "{driver}");
            assert!(!neutral(&failing) && neutral(&neighbour), "{driver}");

            failing.failure.set(None);
            establish_native_sdr_baseline(&failing)
                .unwrap_or_else(|error| panic!("{driver}: {error:#}"));
            assert!(neutral(&failing), "{driver}");
            failing.copies_released();
            for io in [&failing, &neighbour] {
                let gamma = io.gamma.borrow().clone();
                assert_eq!(
                    gamma,
                    legacy_gamma.then(|| uniform_gamma(&[0, 32_768, 65_535])),
                    "{driver}"
                );
            }
        }
    }
}
