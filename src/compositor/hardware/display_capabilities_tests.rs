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
