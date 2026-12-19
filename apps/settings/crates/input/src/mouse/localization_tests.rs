use super::{fixture, inspect, layout, model::Switch, paint};
use seeddesk_locale::Language;
use seeddesk_settings_ui::test_support::{rect_centre, with_language};

#[test]
fn german_mouse_readouts_keep_device_content_and_real_control_geometry() {
    let mut devices = fixture::two_devices();
    devices.devices[0].name = "Mouse {count} Grüße 日本語".into();
    devices.devices[0].association = "Serial: {device} /dev/input/by-id/vendor".into();
    let original = devices.devices[0].clone();
    let mut app = fixture::app(devices);
    let before = serde_json::to_vec(&app.inventory.devices).unwrap();
    with_language(Language::German, || {
        app.appearance_changed();
        app.resized(1000, 800);
        let placed = layout::compute(&app);
        assert_eq!(Switch::PrimaryButton.label(0), "Primäre Taste: Links");
        assert_eq!(
            Switch::ScrollDirection.label(1),
            "Scrollrichtung: Natürlich"
        );
        assert_eq!(paint::speed_reading(&app), "Zeigergeschwindigkeit: 50%");
        assert!(inspect::device_label(&original).ends_with(&original.name));
        let pixels = paint::painted(&app, 1);
        assert!(!pixels.is_empty());
        let (x, y) = rect_centre(placed.speed.faster);
        assert_eq!(placed.target(x, y), Some(super::app::Target::Step(1)));
        assert_eq!(serde_json::to_vec(&app.inventory.devices).unwrap(), before);
        assert_eq!(app.device().unwrap().association, original.association);
    });
}

#[test]
fn long_provider_device_names_remain_opaque_through_real_layout_and_saved_status() {
    let mut devices = fixture::two_devices();
    let opaque = "Settings {device} Grüße 日本語 ".repeat(250);
    devices.devices[0].name = opaque.clone();
    devices.devices[0].configured.speed = Some(0.2);
    let device = devices.devices[0].clone();
    let mut app = fixture::app(devices);
    assert!(inspect::device_label(&device).ends_with(&opaque));
    assert!(!app.command_table().commands.is_empty());
    app.reset();
    assert!(app.status().text.ends_with(&opaque));
    with_language(Language::German, || {
        app.appearance_changed();
        assert!(app
            .status()
            .text
            .starts_with("Die Geräteeinstellungen wurden zurückgesetzt:"));
        assert!(app.status().text.ends_with(&opaque));
        assert!(inspect::device_label(&device).ends_with(&opaque));
        assert!(!paint::painted(&app, 1).is_empty());
    });
}
