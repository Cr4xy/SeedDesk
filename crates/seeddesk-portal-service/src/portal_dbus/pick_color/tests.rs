use super::*;
use std::io::Write;

use crate::portal_dbus::contract_test_support::{assert_introspection, assert_single_error};

#[test]
fn pick_color_result_pixel_readback_admission_and_introspection_contracts() {
    let (code, result) = response(ColorResult::Picked([0, 128, 255]));
    assert_eq!(code, RESPONSE_SUCCESS);
    assert_eq!(
        result,
        dictionary(vec![(
            "color",
            Value::Struct(vec![
                Value::Double(0.0),
                Value::Double(128.0 / 255.0),
                Value::Double(1.0)
            ])
        )])
    );
    assert_eq!(result.signature(), "a{sv}");
    for outcome in [
        ColorResult::Refused(Refusal::Cancelled),
        ColorResult::Refused(Refusal::Locked),
    ] {
        assert_eq!(response(outcome), (RESPONSE_CANCELLED, empty_dictionary()));
    }
    assert_eq!(
        response(ColorResult::Failed),
        (RESPONSE_OTHER, empty_dictionary())
    );

    // Pixel readback is bounded to one opaque 1x1 pixel and cleaned up on drop.
    let pixel = seeddesk_core::png::encode_rgba(1, 1, &[17, 34, 51, 255]).unwrap();
    let runtime = tempfile::tempdir().unwrap();
    let (fd, path) = portal::create_image_readback_destination_in(runtime.path()).unwrap();
    let pending = WrittenScreenshot {
        uri: String::new(),
        path: Some(path.clone()),
    };
    let mut file = File::from(fd);
    let metadata = file.metadata().unwrap();
    use std::os::unix::fs::PermissionsExt;
    assert!(
        metadata.is_file() && metadata.permissions().mode() & 0o777 == 0o600 && metadata.len() == 0
    );
    file.write_all(&pixel).unwrap();
    let fd: OwnedFd = file.into();
    assert_eq!(read_pixel(&fd).unwrap(), [17, 34, 51]);
    assert_eq!(File::from(fd).metadata().unwrap().len(), pixel.len() as u64);
    drop(pending);
    assert!(!path.exists());

    let mut larger = tempfile::tempfile().unwrap();
    larger
        .write_all(&seeddesk_core::png::encode_rgba(2, 1, &[0; 8]).unwrap())
        .unwrap();
    assert!(read_pixel(&larger.into()).is_err());
    let oversized = tempfile::tempfile().unwrap();
    oversized.set_len(4097).unwrap();
    assert!(read_pixel(&oversized.into()).is_err());

    // Admission authenticates sender before policy work and validates arguments/introspection.
    let mut call = crate::test_dbus::portal_call(
        ":1.42",
        1,
        SCREENSHOT_INTERFACE,
        "PickColor",
        vec![
            Value::Str(String::new()),
            dictionary(vec![("handle_token", Value::Str("color_42".into()))]),
        ],
    );
    assert!(requires_caller_pid(&call));
    let mut service = PortalService::new(PolicyEndpoint::at(std::path::PathBuf::from(
        "/not-a-live-seeddesk-color-service",
    )));
    assert_single_error(&service.handle_pick_color(&call, None), NOT_ALLOWED);
    assert!(service.requests.is_empty() && service.used_handles.is_empty());
    for body in [
        vec![],
        vec![Value::Str(String::new())],
        vec![Value::Str(String::new()), Value::Str("invalid".into())],
    ] {
        call.body = body;
        assert_single_error(
            &service.handle_pick_color(&call, Some(42)),
            INVALID_ARGUMENT,
        );
        assert!(service.requests.is_empty() && service.used_handles.is_empty());
        assert_eq!(service.active_workers.load(Ordering::Acquire), 0);
    }
    assert_eq!(portal::SCREENSHOT_VERSION, 2);
    let screenshot = crate::appearance::INTROSPECTION
        .split("org.freedesktop.portal.Screenshot")
        .nth(1)
        .unwrap()
        .split("</interface>")
        .next()
        .unwrap();
    assert_introspection(screenshot, &["PickColor"], &["AvailableTargets"], None);
}
