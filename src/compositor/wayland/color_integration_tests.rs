use super::*;
use seeddesk_core::color::{SdrPrimaries, SdrTransfer};

fn output() -> Output {
    Output::new(
        "nominal-test".into(),
        smithay::output::PhysicalProperties {
            size: (0, 0).into(),
            subpixel: smithay::output::Subpixel::Unknown,
            make: "test".into(),
            model: "test".into(),
        },
    )
}

#[test]
fn prepared_nominal_records_survive_global_recreation_and_old_records_stay_immutable() {
    let display = Display::<WaylandState>::new().unwrap();
    let mut state = NativeColorDescriptions::new().unwrap();
    let output = output();
    let global = output.create_global::<WaylandState>(&display.handle());
    state.registered(global.clone(), output.clone());
    let srgb = state.protocol.preferred();
    assert!(Arc::ptr_eq(&state.globals[0].description, &srgb));
    let description =
        SdrImageDescription::named(SdrPrimaries::DisplayP3, SdrTransfer::CompoundPower24);
    let selected = [(output.clone(), description.clone())];
    state.prepare(&selected).unwrap();
    state.adopt(&selected).unwrap();
    let accepted = state.globals[0].description.clone();
    assert_eq!(accepted.description(), &description);
    state.prepare(&selected).unwrap();
    state.adopt(&selected).unwrap();
    assert!(Arc::ptr_eq(&state.globals[0].description, &accepted));

    let old_lifetime = state.globals[0].lifetime.clone();
    state.retired(&global);
    display.handle().remove_global::<WaylandState>(global);
    let global = output.create_global::<WaylandState>(&display.handle());
    state.registered(global, output.clone());
    assert!(!old_lifetime.is_live());
    assert!(Arc::ptr_eq(&state.globals[0].description, &accepted));
    assert!(state.globals[0].lifetime.is_live());

    let replacement = SdrImageDescription::named(SdrPrimaries::Srgb, SdrTransfer::Gamma22);
    let selected = [(output, replacement.clone())];
    state.prepare(&selected).unwrap();
    state.adopt(&selected).unwrap();
    assert_eq!(state.globals[0].description.description(), &replacement);
    assert_eq!(accepted.description(), &description);
    assert_eq!(srgb.description(), state.protocol.preferred().description());
}

#[test]
fn missing_nominal_preparation_refuses_the_whole_adoption() {
    let mut state = NativeColorDescriptions::new().unwrap();
    let output = output();
    let accepted = [(
        output.clone(),
        state.protocol.preferred().description().clone(),
    )];
    state.prepare(&accepted).unwrap();
    state.adopt(&accepted).unwrap();
    let previous = state.current[0].record.clone();
    let changed = [(
        output,
        SdrImageDescription::named(SdrPrimaries::DisplayP3, SdrTransfer::Gamma22),
    )];
    assert!(state.adopt(&changed).is_err());
    assert!(Arc::ptr_eq(&state.current[0].record, &previous));
}

#[test]
fn immutable_color_records_do_not_keep_removed_native_outputs_alive() {
    let display = Display::<WaylandState>::new().unwrap();
    let mut state = NativeColorDescriptions::new().unwrap();
    let output = output();
    let weak = output.downgrade();
    let global = output.create_global::<WaylandState>(&display.handle());
    state.registered(global.clone(), output.clone());
    let description =
        SdrImageDescription::named(SdrPrimaries::DisplayP3, SdrTransfer::CompoundPower24);
    state
        .prepare(&[(output.clone(), description.clone())])
        .unwrap();
    state
        .adopt(&[(output.clone(), description.clone())])
        .unwrap();
    let retained = state.globals[0].description.clone();
    // The native output may disappear independently of this information cache.
    // Keep the old description reusable without extending the monitor lifetime.
    display.handle().remove_global::<WaylandState>(global);
    drop(output);
    assert!(weak.upgrade().is_none());
    assert_eq!(retained.description(), &description);
    assert_eq!(state.current[0].record.description(), &description);
}
