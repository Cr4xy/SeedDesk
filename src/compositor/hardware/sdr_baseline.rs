//! Owned neutral native SDR state at quiesced discovery/VT recovery boundaries.
use super::*;
use smithay::reexports::drm::control::{
    atomic::AtomicModeReq, property, AtomicCommitFlags, RawResourceHandle,
};

/// A neutral native SDR baseline is independent of the shader's calibration.
/// Smithay resets modes/planes but does not reset inherited native color.
/// No property presence is treated as evidence of an application path.
fn neutral_sdr_property(name: &str, kind: &property::ValueType) -> Result<Option<u64>> {
    Ok(match name {
        "GAMMA_LUT" | "DEGAMMA_LUT" | "CTM" | "HDR_OUTPUT_METADATA" => {
            ensure!(
                matches!(kind, property::ValueType::Blob),
                "native SDR baseline property has the wrong type"
            );
            Some(0)
        }
        "VRR_ENABLED" => {
            ensure!(
                matches!(
                    kind,
                    property::ValueType::Boolean | property::ValueType::UnsignedRange(0, 1)
                ),
                "native VRR state has the wrong type"
            );
            Some(0)
        }
        "Colorspace" => {
            let property::ValueType::Enum(values) = kind else {
                bail!("native colorspace has the wrong type")
            };
            Some(
                values
                    .values()
                    .1
                    .iter()
                    .find(|v| v.name().to_bytes() == b"Default")
                    .context("native colorspace has no default SDR setting")?
                    .value(),
            )
        }
        _ => None,
    })
}

// DRM's generic blob creation API takes sized values; native property snapshots
// are byte arrays. Keep that ownership in this broker through the typed UAPI.
fn copy_native_blob(device: &impl AsFd, bytes: &[u8]) -> Result<u64> {
    ensure!(
        !bytes.is_empty() && bytes.len() <= 512 * 1024,
        "native color snapshot exceeds its bounded blob size"
    );
    #[repr(C)]
    struct CreateBlob {
        data: u64,
        length: u32,
        blob_id: u32,
    }
    const CREATE: rustix::ioctl::Opcode =
        rustix::ioctl::opcode::read_write::<CreateBlob>(b'd', 0xbd);
    let mut request = CreateBlob {
        data: bytes.as_ptr() as u64,
        length: bytes.len() as u32,
        blob_id: 0,
    };
    // SAFETY: Linux DRM_MODE_CREATEPROPBLOB expects this exact repr(C) UAPI.
    // The bounded slice and request stay alive through its synchronous copy.
    unsafe {
        rustix::ioctl::ioctl(
            device,
            rustix::ioctl::Updater::<CREATE, _>::new(&mut request),
        )
    }?;
    Ok(u64::from(request.blob_id))
}

#[repr(C)]
#[derive(Default)]
struct GetBlob {
    blob_id: u32,
    length: u32,
    data: u64,
}

fn bounded_native_blob(
    id: u64,
    mut query: impl FnMut(&mut GetBlob) -> Result<()>,
) -> Result<Vec<u8>> {
    let mut request = GetBlob {
        blob_id: u32::try_from(id).context("native blob identity exceeds its UAPI type")?,
        ..Default::default()
    };
    query(&mut request)?;
    ensure!(
        (1..=512 * 1024).contains(&request.length),
        "native color blob exceeds its bounded size"
    );
    let length = request.length;
    let mut bytes = vec![0; length as usize];
    request.data = bytes.as_mut_ptr() as u64;
    query(&mut request)?;
    ensure!(
        request.length == length,
        "native color blob length changed during its bounded read"
    );
    Ok(bytes)
}

fn read_native_blob(device: &impl AsFd, id: u64) -> Result<Vec<u8>> {
    const GET: rustix::ioctl::Opcode = rustix::ioctl::opcode::read_write::<GetBlob>(b'd', 0xac);
    bounded_native_blob(id, |request| {
        // SAFETY: DRM_MODE_GETPROPBLOB uses this exact repr(C) UAPI. Its first
        // query carries no destination; the second carries only the bounded
        // live allocation whose exact length is verified before use.
        unsafe { rustix::ioctl::ioctl(device, rustix::ioctl::Updater::<GET, _>::new(request)) }?;
        Ok(())
    })
}

fn transactional_native_update(
    test: impl FnOnce() -> Result<()>,
    apply: impl FnOnce() -> Result<()>,
    restore: impl FnOnce() -> Result<()>,
) -> Result<()> {
    test()?;
    match apply() {
        Ok(()) => Ok(()),
        Err(error) => match restore() {
            Ok(()) => Err(error),
            Err(recovery) => Err(error.context(format!(
                "native SDR baseline rollback also failed: {recovery:#}"
            ))),
        },
    }
}

/// Only the fixed baseline property names reach diagnostics; never blob data.
#[derive(Clone)]
struct NativeSdrProperty {
    object: RawResourceHandle,
    handle: property::Handle,
    name: &'static str,
    kind: property::ValueType,
    mutable: bool,
    atomic_only: bool,
    current: u64,
    desired: u64,
}

impl std::fmt::Display for NativeSdrProperty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} object={} property={} mutable={} atomic_only={} current={} desired={}",
            self.name,
            self.object,
            u32::from(self.handle),
            self.mutable,
            self.atomic_only,
            self.current,
            self.desired
        )
    }
}

impl NativeSdrProperty {
    fn needs_reset(&self) -> Result<bool> {
        if self.current == self.desired {
            return Ok(false);
        }
        // Linux LUT/CTM properties lack DRM_MODE_PROP_ATOMIC; check mutability and let TEST_ONLY
        // decide.
        ensure!(self.mutable, "native SDR property is immutable: {self}");
        Ok(true)
    }
}

type NativeSdrValues = Vec<(NativeSdrProperty, u64)>;
type NativeGamma = [Vec<u16>; 3];

/// The same transaction runs over real DRM and deterministic property devices.
/// The adapter owns native queries/ioctls; planning, validation, snapshots,
/// readback, compensation and snapshot release stay in the shared transaction.
trait NativeSdrIo {
    fn properties(&self) -> Result<Vec<NativeSdrProperty>>;
    fn value(&self, property: &NativeSdrProperty) -> Result<u64>;
    fn legacy_gamma(&self) -> Result<Option<NativeGamma>>;
    fn set_gamma(&self, channels: &NativeGamma) -> Result<()>;
    fn read_blob(&self, id: u64) -> Result<Vec<u8>>;
    fn copy_blob(&self, bytes: &[u8]) -> Result<u64>;
    fn destroy_blob(&self, id: u64) -> Result<()>;
    fn commit(&self, flags: AtomicCommitFlags, values: &NativeSdrValues) -> Result<()>;
}

struct DrmSdrIo<'a, D> {
    device: &'a D,
    connector: connector::Handle,
    crtc: crtc::Handle,
}

impl<D: smithay::reexports::drm::control::Device> NativeSdrIo for DrmSdrIo<'_, D> {
    fn properties(&self) -> Result<Vec<NativeSdrProperty>> {
        let mut result = Vec::new();
        for (object, properties, names) in [
            (
                self.crtc.into(),
                self.device.get_properties(self.crtc)?,
                &["GAMMA_LUT", "DEGAMMA_LUT", "CTM", "VRR_ENABLED"][..],
            ),
            (
                self.connector.into(),
                self.device.get_properties(self.connector)?,
                &["HDR_OUTPUT_METADATA", "Colorspace"][..],
            ),
        ] {
            for (handle, current) in properties {
                let info = self
                    .device
                    .get_property(handle)
                    .context("read native SDR property identity")?;
                let Some(&name) = names
                    .iter()
                    .find(|name| info.name().to_bytes() == name.as_bytes())
                else {
                    continue;
                };
                let kind = info.value_type();
                let desired = neutral_sdr_property(name, &kind).with_context(|| format!(
                    "native SDR property {name} object={object} property={} mutable={} atomic_only={} current={current} desired=neutral",
                    u32::from(handle), info.mutable(), info.atomic()
                ))?.expect("known baseline property");
                result.push(NativeSdrProperty {
                    object,
                    handle,
                    name,
                    kind,
                    mutable: info.mutable(),
                    atomic_only: info.atomic(),
                    current,
                    desired,
                });
            }
        }
        Ok(result)
    }
    fn value(&self, property: &NativeSdrProperty) -> Result<u64> {
        let properties = if property.object == self.crtc.into() {
            self.device.get_properties(self.crtc)?
        } else {
            self.device.get_properties(self.connector)?
        };
        properties
            .into_iter()
            .find_map(|(p, value)| (p == property.handle).then_some(value))
            .context("native SDR property disappeared")
    }
    fn legacy_gamma(&self) -> Result<Option<NativeGamma>> {
        let length = self.device.get_crtc(self.crtc)?.gamma_length() as usize;
        if length == 0 {
            return Ok(None);
        }
        ensure!(
            (2..=65536).contains(&length),
            "legacy native gamma size is outside its bounded SDR baseline"
        );
        let mut channels = std::array::from_fn(|_| vec![0; length]);
        let [red, green, blue] = &mut channels;
        self.device
            .get_gamma(self.crtc, red, green, blue)
            .context("inspect native legacy gamma")?;
        Ok(Some(channels))
    }
    fn set_gamma(&self, channels: &NativeGamma) -> Result<()> {
        self.device
            .set_gamma(self.crtc, &channels[0], &channels[1], &channels[2])?;
        Ok(())
    }
    fn read_blob(&self, id: u64) -> Result<Vec<u8>> {
        read_native_blob(self.device, id)
    }
    fn copy_blob(&self, bytes: &[u8]) -> Result<u64> {
        copy_native_blob(self.device, bytes)
    }
    fn destroy_blob(&self, id: u64) -> Result<()> {
        self.device.destroy_property_blob(id)?;
        Ok(())
    }
    fn commit(&self, flags: AtomicCommitFlags, values: &NativeSdrValues) -> Result<()> {
        let mut request = AtomicModeReq::new();
        for (property, value) in values {
            request.add_raw_property(property.object, property.handle, *value);
        }
        self.device.atomic_commit(flags, request)?;
        Ok(())
    }
}

pub(super) fn establish_sdr_baseline(
    device: &impl smithay::reexports::drm::control::Device,
    connector: connector::Handle,
    crtc: crtc::Handle,
) -> Result<()> {
    establish_native_sdr_baseline(&DrmSdrIo {
        device,
        connector,
        crtc,
    })
}

fn establish_native_sdr_baseline(io: &impl NativeSdrIo) -> Result<()> {
    // Complete inspection before any native write, including snapshot blobs.
    let properties = io
        .properties()
        .context("inspect inherited native SDR state")?;
    let atomic_gamma = properties.iter().any(|p| p.name == "GAMMA_LUT");
    let mut plan = Vec::new();
    for property in properties {
        if property.needs_reset()? {
            plan.push(property);
        }
    }
    let legacy = if atomic_gamma {
        None
    } else if let Some(channels) = io.legacy_gamma()? {
        let length = channels[0].len();
        ensure!(
            (2..=65536).contains(&length) && channels.iter().all(|c| c.len() == length),
            "legacy native gamma size is outside its bounded SDR baseline"
        );
        let identity: Vec<_> = (0..length)
            .map(|i| ((i as u64 * 65535 + (length as u64 - 1) / 2) / (length as u64 - 1)) as u16)
            .collect();
        channels
            .iter()
            .any(|c| c != &identity)
            .then_some((std::array::from_fn(|_| identity.clone()), channels))
    } else {
        None
    };
    // At most the six fixed baseline properties, with no blob contents or
    // arbitrary driver enum lists. Preserve evidence on TEST_ONLY/apply errors.
    let evidence = plan
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ");
    let mut snapshots = Vec::new();
    let result = (|| {
        let mut reset = Vec::new();
        let mut rollback = Vec::new();
        for property in &plan {
            let prior =
                if matches!(property.kind, property::ValueType::Blob) && property.current != 0 {
                    let bytes = io.read_blob(property.current).with_context(|| {
                        format!("retain inherited native color blob: {property}")
                    })?;
                    let copy = io
                        .copy_blob(&bytes)
                        .with_context(|| format!("retain native SDR snapshot: {property}"))?;
                    snapshots.push(copy);
                    copy
                } else {
                    property.current
                };
            reset.push((property.clone(), property.desired));
            rollback.push((property.clone(), prior));
        }
        transactional_native_update(
            || {
                if !reset.is_empty() {
                    io.commit(
                        AtomicCommitFlags::TEST_ONLY | AtomicCommitFlags::ALLOW_MODESET,
                        &reset,
                    )
                    .with_context(|| format!("test the neutral native SDR baseline: {evidence}"))?;
                }
                Ok(())
            },
            || {
                if !reset.is_empty() {
                    io.commit(AtomicCommitFlags::ALLOW_MODESET, &reset)
                        .with_context(|| {
                            format!("establish the neutral native SDR baseline: {evidence}")
                        })?;
                }
                if let Some((identity, _)) = &legacy {
                    io.set_gamma(identity)
                        .context("establish the identity legacy gamma baseline")?;
                    ensure!(
                        io.legacy_gamma()?.as_ref() == Some(identity),
                        "legacy gamma reset did not read back as identity"
                    );
                }
                for (property, desired) in &reset {
                    let observed = io
                        .value(property)
                        .with_context(|| format!("verify native SDR reset: {property}"))?;
                    ensure!(observed == *desired,
                        "native SDR reset did not read back as applied: {property} observed={observed}");
                }
                Ok(())
            },
            || {
                // Attempt both restorations even if one driver operation fails.
                let atomic_result = (|| -> Result<()> {
                    if !rollback.is_empty() {
                        io.commit(AtomicCommitFlags::ALLOW_MODESET, &rollback)
                            .with_context(|| {
                                format!("restore prior native color properties: {evidence}")
                            })?;
                        for (property, prior) in &rollback {
                            let observed = io.value(property).with_context(|| {
                                format!("verify native SDR rollback: {property}")
                            })?;
                            ensure!(observed == *prior,
                                "native SDR rollback did not read back as restored: {property} restored={prior} observed={observed}");
                        }
                    }
                    Ok(())
                })();
                let gamma_result = (|| -> Result<()> {
                    if let Some((_, channels)) = &legacy {
                        io.set_gamma(channels)
                            .context("restore prior legacy gamma")?;
                        ensure!(
                            io.legacy_gamma()?.as_ref() == Some(channels),
                            "legacy gamma rollback did not read back as restored"
                        );
                    }
                    Ok(())
                })();
                atomic_result?;
                gamma_result?;
                Ok(())
            },
        )
    })();
    // Kernel holds its own blob reference after rollback, so always destroy temporary snapshots.
    for blob in snapshots {
        if let Err(error) = io.destroy_blob(blob) {
            warn!(event = "native_color_snapshot_release_failed", %error);
        }
    }
    result?;
    if !plan.is_empty() || legacy.is_some() {
        info!(event = "native_sdr_baseline_reset");
    }
    Ok(())
}

#[cfg(test)]
#[path = "sdr_baseline_tests.rs"]
mod property_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_blob_query_bounds_length_before_any_destination_and_rejects_changes() {
        let mut calls = 0;
        assert!(bounded_native_blob(1, |request| {
            calls += 1;
            assert_eq!(request.data, 0);
            request.length = 512 * 1024 + 1;
            Ok(())
        })
        .is_err());
        assert_eq!(calls, 1);
        for changed in [0, 7, 9, 512 * 1024 + 1] {
            let mut calls = 0;
            assert!(bounded_native_blob(1, |request| {
                calls += 1;
                if calls == 1 {
                    assert_eq!(request.data, 0);
                    request.length = 8;
                } else {
                    assert_ne!(request.data, 0);
                    assert_eq!(request.length, 8);
                    request.length = changed;
                }
                Ok(())
            })
            .is_err());
            assert_eq!(calls, 2);
        }
        for failed_query in [1, 2] {
            let mut calls = 0;
            assert!(bounded_native_blob(1, |request| {
                calls += 1;
                ensure!(calls != failed_query, "injected native query failure");
                request.length = 8;
                Ok(())
            })
            .is_err());
            assert_eq!(calls, failed_query);
        }
    }
    #[test]
    fn native_sdr_properties_require_their_exact_generic_types() {
        for name in ["GAMMA_LUT", "DEGAMMA_LUT", "CTM", "HDR_OUTPUT_METADATA"] {
            assert_eq!(
                neutral_sdr_property(name, &property::ValueType::Blob).unwrap(),
                Some(0)
            );
            assert!(neutral_sdr_property(name, &property::ValueType::Boolean).is_err());
        }
        assert_eq!(
            neutral_sdr_property("VRR_ENABLED", &property::ValueType::Boolean).unwrap(),
            Some(0)
        );
        assert!(
            neutral_sdr_property("VRR_ENABLED", &property::ValueType::UnsignedRange(0, 10))
                .is_err()
        );
        assert!(neutral_sdr_property("Colorspace", &property::ValueType::Blob).is_err());
        assert_eq!(
            neutral_sdr_property("unrelated", &property::ValueType::Blob).unwrap(),
            None
        );
    }

    #[test]
    fn native_sdr_partial_reset_and_failed_readback_restore_the_prior_state() {
        use std::cell::RefCell;
        for failure in ["atomic", "legacy", "readback"] {
            let native = RefCell::new([17_u64, 31, 47]);
            let restored = RefCell::new(false);
            let result = transactional_native_update(
                || Ok(()),
                || {
                    native.borrow_mut()[0] = 0;
                    ensure!(failure != "atomic", "injected atomic failure");
                    native.borrow_mut()[1] = 0;
                    ensure!(failure != "legacy", "injected legacy failure");
                    native.borrow_mut()[2] = 0;
                    bail!("injected readback failure");
                },
                || {
                    *native.borrow_mut() = [17, 31, 47];
                    *restored.borrow_mut() = true;
                    Ok(())
                },
            );
            assert!(result.is_err());
            assert!(*restored.borrow());
            assert_eq!(*native.borrow(), [17, 31, 47]);
        }
        let error = transactional_native_update(
            || Ok(()),
            || bail!("reset failed"),
            || bail!("restore failed"),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("rollback also failed"));
        let changed = RefCell::new(false);
        let result = transactional_native_update(
            || bail!("injected TEST_ONLY refusal"),
            || {
                *changed.borrow_mut() = true;
                Ok(())
            },
            || {
                *changed.borrow_mut() = true;
                Ok(())
            },
        );
        assert!(result.is_err());
        assert!(
            !*changed.borrow(),
            "TEST_ONLY refusal must perform no real reset or rollback"
        );
    }
}
