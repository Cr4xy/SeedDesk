use super::*;

#[test]
fn hardware_facts_preserve_absence_query_failure_and_raw_driver_limits() {
    let absent = Properties {
        complete: true,
        ..Properties::default()
    };
    let failed = Properties::default();
    assert_eq!(absent.blob("CTM"), Fact::Absent);
    assert_eq!(failed.blob("CTM"), Fact::QueryFailed);
    assert_eq!(absent.size("GAMMA_LUT_SIZE"), Fact::Absent);
    assert_eq!(failed.range("max bpc"), Fact::QueryFailed);
    let known = Properties {
        complete: false,
        entries: BTreeMap::from([
            ("CTM".into(), (property::ValueType::Blob, 0)),
            ("HDR_OUTPUT_METADATA".into(), (property::ValueType::Blob, 0)),
            (
                "max bpc".into(),
                (property::ValueType::UnsignedRange(8, 12), 10),
            ),
            (
                "GAMMA_LUT_SIZE".into(),
                (
                    property::ValueType::UnsignedRange(0, u64::from(u32::MAX)),
                    256,
                ),
            ),
            ("vrr_capable".into(), (property::ValueType::Boolean, 0)),
        ]),
    };
    assert_eq!(known.blob("CTM"), Fact::Known { value: true });
    assert_eq!(
        known.blob("HDR_OUTPUT_METADATA"),
        Fact::Known { value: true }
    );
    assert_eq!(
        known.range("max bpc"),
        Fact::Known {
            value: DisplayPropertyRange {
                minimum: 8,
                maximum: 12,
                current: 10
            }
        }
    );
    assert_eq!(known.size("GAMMA_LUT_SIZE"), Fact::Known { value: 256 });
    assert_eq!(known.boolean("vrr_capable"), Fact::Known { value: false });
    assert_eq!(known.enumeration("Colorspace"), Fact::QueryFailed);
}

#[test]
fn malformed_driver_property_values_are_unknown_instead_of_usable() {
    let properties = Properties {
        complete: true,
        entries: BTreeMap::from([
            ("CTM".into(), (property::ValueType::Unknown, 1)),
            (
                "max bpc".into(),
                (property::ValueType::UnsignedRange(8, 12), 16),
            ),
            (
                "GAMMA_LUT_SIZE".into(),
                (property::ValueType::UnsignedRange(0, u64::MAX), u64::MAX),
            ),
            ("vrr_capable".into(), (property::ValueType::Boolean, 3)),
        ]),
    };
    assert_eq!(properties.blob("CTM"), Fact::QueryFailed);
    assert_eq!(properties.range("max bpc"), Fact::QueryFailed);
    assert_eq!(properties.size("GAMMA_LUT_SIZE"), Fact::QueryFailed);
    assert_eq!(properties.boolean("vrr_capable"), Fact::QueryFailed);
}

/// A card whose only readable state is its property blobs.
struct BlobCard {
    file: std::fs::File,
    blobs: BTreeMap<u64, Vec<u8>>,
}

impl BlobCard {
    fn new<const N: usize>(blobs: [(u64, Vec<u8>); N]) -> Self {
        Self {
            file: tempfile::tempfile().unwrap(),
            blobs: blobs.into(),
        }
    }
}
impl AsFd for BlobCard {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.file.as_fd()
    }
}
impl smithay::reexports::drm::Device for BlobCard {}
impl Device for BlobCard {
    fn get_property_blob(&self, blob: u64) -> std::io::Result<Vec<u8>> {
        self.blobs
            .get(&blob)
            .cloned()
            .ok_or_else(|| std::io::Error::from_raw_os_error(libc::ENOENT))
    }
    fn get_properties<T: ResourceHandle>(
        &self,
        _: T,
    ) -> std::io::Result<smithay::reexports::drm::control::PropertyValueSet> {
        Err(std::io::Error::from_raw_os_error(libc::EIO))
    }
}

/// An EDID 1.4 base block with `extensions` blocks after it, as HDR and high
/// refresh monitors have.
fn edid(manufacturer: [u8; 3], product: u16, serial: u32, extensions: u8) -> Vec<u8> {
    let mut edid = vec![0; 128 * (usize::from(extensions) + 1)];
    edid[..8].copy_from_slice(&[0, 255, 255, 255, 255, 255, 255, 0]);
    let letters = manufacturer.iter().fold(0_u16, |code, letter| {
        (code << 5) | u16::from(letter - b'A' + 1)
    });
    edid[8..10].copy_from_slice(&letters.to_be_bytes());
    edid[10..12].copy_from_slice(&product.to_le_bytes());
    edid[12..16].copy_from_slice(&serial.to_le_bytes());
    (edid[18], edid[19], edid[126]) = (1, 4, extensions);
    for (index, block) in edid.as_chunks_mut::<128>().0.iter_mut().enumerate() {
        if index > 0 {
            block[..2].copy_from_slice(&[2, 3]);
        }
        let sum = block.iter().fold(0_u8, |sum, byte| sum.wrapping_add(*byte));
        block[127] = sum.wrapping_neg();
    }
    edid
}

fn with_edid(blob: u64, complete: bool) -> Properties {
    Properties {
        complete,
        entries: BTreeMap::from([("EDID".into(), (property::ValueType::Blob, blob))]),
    }
}

#[test]
fn a_monitor_is_known_by_its_edid_whatever_blob_or_connector_it_returns_under() {
    let gaming = edid(*b"AUS", 0x27b1, 4711, 1);
    let twin = edid(*b"AUS", 0x27b1, 4712, 1);
    let television = edid(*b"SAM", 0x7346, 0, 2);
    let mut revised = gaming.clone();
    (revised[130], revised[255]) = (1, revised[255].wrapping_sub(1));
    let card = BlobCard::new([
        (40, gaming.clone()),
        (71, gaming),
        (72, twin),
        (73, television),
        (74, revised),
    ]);
    let seen = |blob| with_edid(blob, true).monitor(&card);
    let DisplayMonitorIdentity::Edid {
        manufacturer,
        product_code,
        serial_number,
        ..
    } = seen(40)
    else {
        panic!("a whole EDID names its monitor");
    };
    assert_eq!(
        (manufacturer.as_str(), product_code, serial_number),
        ("AUS", 0x27b1, Some(4711))
    );
    assert_eq!(seen(40), seen(71), "a reconnect made another monitor of it");
    // Calibration follows the fingerprint, so it alone tells two monitors of
    // one model apart, and one model's revisions by their extension block.
    for other in [72, 73, 74] {
        assert_ne!(seen(40).fingerprint(), seen(other).fingerprint(), "{other}");
    }
    assert!(matches!(
        seen(73),
        DisplayMonitorIdentity::Edid {
            serial_number: None,
            ..
        }
    ));
}

/// Docks answer early with no EDID, a failed read or only its first block:
/// none of them may pass for a monitor, or for one that has no EDID.
#[test]
fn an_edid_a_dock_has_not_delivered_whole_names_no_monitor() {
    use DisplayMonitorUnknownReason as Reason;
    let whole = edid(*b"DEL", 0x41d9, 12, 1);
    let mut corrupt = whole.clone();
    corrupt[200] ^= 1;
    let card = BlobCard::new([(1, whole.clone()), (2, whole[..128].to_vec()), (3, corrupt)]);
    let absent = |complete| Properties {
        complete,
        ..Properties::default()
    };
    for (properties, reason) in [
        (with_edid(2, true), Reason::InvalidLength),
        (with_edid(3, true), Reason::InvalidChecksum { block: 1 }),
        (with_edid(9, true), Reason::QueryFailed),
        (with_edid(0, true), Reason::Missing),
        (absent(true), Reason::Missing),
        (absent(false), Reason::QueryFailed),
    ] {
        let monitor = properties.monitor(&card);
        assert_eq!(monitor.fingerprint(), None, "{reason:?}");
        assert_eq!(monitor, DisplayMonitorIdentity::Unknown { reason });
    }
    assert!(with_edid(1, false).monitor(&card).fingerprint().is_some());
}

/// What each driver family says of an HDR, variable refresh monitor, and what
/// is left of it when any one property cannot be read.
#[test]
fn one_unreadable_property_hides_itself_and_never_reads_as_absent() {
    use property::ValueType::{Blob, Boolean, UnsignedRange};
    let connection = |extra: &[(&str, property::ValueType, u64)]| {
        [
            ("EDID", Blob, 40),
            ("HDR_OUTPUT_METADATA", Blob, 0),
            ("vrr_capable", UnsignedRange(0, 1), 1),
        ]
        .iter()
        .chain(extra)
        .map(|(name, kind, raw)| ((*name).to_owned(), (kind.clone(), *raw)))
        .collect::<BTreeMap<_, _>>()
    };
    let drivers = [
        ("nvidia-drm", connection(&[("vrr_capable", Boolean, 1)])),
        (
            "amdgpu",
            connection(&[("max bpc", UnsignedRange(8, 16), 10)]),
        ),
        ("i915", connection(&[("max bpc", UnsignedRange(6, 12), 12)])),
    ];
    let facts = |properties: &Properties| {
        [
            (
                "HDR_OUTPUT_METADATA",
                properties.blob("HDR_OUTPUT_METADATA"),
            ),
            ("vrr_capable", properties.boolean("vrr_capable")),
            (
                "max bpc",
                match properties.range("max bpc") {
                    Fact::Known { value } => Fact::Known {
                        value: value.current >= 10,
                    },
                    Fact::Absent => Fact::Absent,
                    Fact::QueryFailed => Fact::QueryFailed,
                },
            ),
        ]
    };
    for (driver, entries) in drivers {
        let whole = Properties {
            entries,
            complete: true,
        };
        let known = facts(&whole);
        let reports_depth = whole.entries.contains_key("max bpc");
        assert_eq!(known[0].1, Fact::Known { value: true }, "{driver}");
        assert_eq!(known[1].1, Fact::Known { value: true }, "{driver}");
        assert_eq!(known[2].1 == Fact::Absent, !reports_depth, "{driver}");
        for lost in whole.entries.keys() {
            let mut entries = whole.entries.clone();
            entries.remove(lost);
            let partial = Properties {
                entries,
                complete: false,
            };
            for ((name, before), (_, after)) in known.iter().zip(facts(&partial)) {
                if name == lost || *before == Fact::Absent {
                    assert_eq!(after, Fact::QueryFailed, "{driver}: {name} without {lost}");
                } else {
                    assert_eq!(&after, before, "{driver}: {name} without {lost}");
                }
            }
        }
    }
}

#[test]
fn a_connector_that_answers_nothing_claims_no_capability_and_no_absence() {
    let card = BlobCard::new([]);
    let connector = smithay::reexports::drm::control::from_u32(95).unwrap();
    let (monitor, capabilities) = query_disabled_display_hardware(&card, connector);
    assert_eq!(
        monitor,
        DisplayMonitorIdentity::Unknown {
            reason: DisplayMonitorUnknownReason::QueryFailed
        }
    );
    assert_eq!(
        capabilities,
        DisplayHardwareCapabilities {
            gamma_lut_size: Fact::QueryFailed,
            degamma_lut_size: Fact::QueryFailed,
            ctm: Fact::QueryFailed,
            hdr_output_metadata: Fact::QueryFailed,
            colorspace: Fact::QueryFailed,
            max_bpc: Fact::QueryFailed,
            vrr_capable: Fact::QueryFailed,
            vrr: Fact::QueryFailed,
        }
    );
}
