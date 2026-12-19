//! Initial image descriptions do not change ordinary launch intent or authority.
use super::super::{
    notification_policy::{notification_source_kind, NotificationSourceKind},
    portal_test_support::{publish_catalog, write_desktop_entry},
    tests::{catalog_app, hold_catalog},
};
use super::*;
use seeddesk_core::launch_image::{ExpectedImage, LaunchImageDeclaration};

const RECT: Rect = Rect {
    x: 13,
    y: 23,
    width: 640,
    height: 480,
};

fn expected_reg(id: &str) -> LaunchImageDeclaration {
    LaunchImageDeclaration {
        source_key: format!("catalog:{id}"),
        expected: ExpectedImage::Registered {
            application_id: id.into(),
            revision: None,
        },
    }
}
fn unwrap_launch(
    action: DesktopAction,
) -> (
    Option<LaunchImageDeclaration>,
    BTreeMap<String, String>,
    LaunchActivationTarget,
    LaunchActivationSource,
) {
    let DesktopAction::LaunchApplication {
        image_declaration,
        service_context,
        activation_target,
        activation_source,
        ..
    } = action
    else {
        panic!()
    };
    (
        image_declaration,
        service_context,
        activation_target,
        activation_source,
    )
}

#[test]
fn registered_launch_metadata_requires_catalog_membership_and_preserves_intent() {
    let mut repo = catalog_app("repository-reader", 640, 480);
    (
        repo.repository,
        repo.open_path,
        repo.background,
        repo.xwayland,
    ) = (Some("fixture-repository".into()), true, true, true);
    let _catalog = hold_catalog(vec![catalog_app("builtin-reader", 640, 480), repo]);
    let target = LaunchActivationTarget::ApplicationId {
        app_id: "Org.Reader".into(),
    };
    let params = BTreeMap::from([("opaque".into(), vec![0, 0xff, b'x'])]);
    for id in ["builtin-reader", "repository-reader"] {
        let apps = catalog_applications();
        let sel = apps.iter().find(|a| a.id == id).unwrap();
        let slot = crate::dynamic_launcher::admission::registered_installation_key(
            &repository_program_spec(sel),
            sel.repository.as_deref(),
        )
        .unwrap();
        let exp_ctx = BTreeMap::from([(
            crate::dynamic_launcher::admission::SOURCE_CONTEXT.into(),
            slot,
        )]);
        let src = LaunchActivationSource::DesktopServiceRequestWithToken {
            request: 19,
            token: "tok".into(),
        };
        let act = launch_application_with_activation_source(
            id,
            RECT,
            LaunchSize::Program,
            params.clone(),
            target.clone(),
            src.clone(),
        );
        assert!(matches!(&act, DesktopAction::LaunchApplication {
            parameters, launch_context: 0, required_executable: None, clipboard_without_focus: false, desktop_tools: false, ..
        } if parameters.get("opaque") == Some(&vec![0, 0xff, b'x'])));
        let (decl, ctx, tgt, act_src) = unwrap_launch(act);
        assert!(
            (decl, ctx.clone(), tgt, act_src)
                == (Some(expected_reg(id)), exp_ctx, target.clone(), src)
                && seeddesk_core::desktop_protocol::valid_application_service_context(&ctx)
        );
        let (decl, _, tgt, s2) = unwrap_launch(launch_application_from_service(
            id,
            RECT,
            LaunchSize::Desktop,
            BTreeMap::new(),
            29,
        ));
        assert_eq!(
            (decl, tgt, s2),
            (
                Some(expected_reg(id)),
                LaunchActivationTarget::RegisteredApplication,
                LaunchActivationSource::DesktopServiceRequest { request: 29 }
            )
        );
    }

    let manifest = generation_manifest_with_controller(desktop_policy(), String::new());
    let internal = manifest
        .applications
        .iter()
        .find(|s| notification_source_kind(&s.id) == NotificationSourceKind::Registered)
        .unwrap();
    for id in ["missing", "Unknown application", internal.id.as_str()] {
        assert!(unwrap_launch(launch_application(
            id,
            RECT,
            LaunchSize::Desktop,
            BTreeMap::new()
        ))
        .0
        .is_none());
    }
    let _empty = hold_catalog(Vec::new());
    assert!(unwrap_launch(launch_application(
        "builtin-reader",
        RECT,
        LaunchSize::Desktop,
        BTreeMap::new()
    ))
    .0
    .is_none());
}

#[test]
fn generic_launchers_use_cached_installed_image_without_guessing_registered() {
    let installed = program::hold_test_catalog();
    let generic = [
        DESKTOP_ENTRY_APPLICATION_ID,
        DESKTOP_ENTRY_DBUS_APPLICATION_ID,
        DESKTOP_ENTRY_DBUS_PAYLOAD_APPLICATION_ID,
        AUTOSTART_APPLICATION_ID,
        FILE_OPENER_APPLICATION_ID,
        SEEDTERM_APPLICATION_ID,
    ];
    let _catalog = hold_catalog(generic.iter().map(|id| catalog_app(id, 640, 480)).collect());
    assert_eq!(
        notification_source_kind("Unknown application"),
        NotificationSourceKind::Unknown
    );
    for id in generic {
        let act = launch_application_with_activation(
            id,
            RECT,
            LaunchSize::Desktop,
            BTreeMap::new(),
            LaunchActivationTarget::RegisteredApplication,
        );
        assert!(
            notification_source_kind(id) == NotificationSourceKind::DesktopContext
                && unwrap_launch(act).0.is_none()
        );
    }

    let root = tempfile::tempdir().unwrap();
    write_desktop_entry(root.path(), "Org.Reader", "Reader", "/usr/bin/true", "");
    publish_catalog(&installed, root.path());
    let selected = program::cached_entry_source("Org.Reader").unwrap();
    let expected = selected.declaration_for_launch().cloned().unwrap();
    assert!(matches!(
        expected.expected,
        ExpectedImage::System { revision: None, .. }
    ));
    std::fs::remove_dir_all(root.path()).unwrap();
    let target = LaunchActivationTarget::ApplicationId {
        app_id: "Org.Reader".into(),
    };
    let exp_ctx = BTreeMap::from([("desktop_application".into(), "Org.Reader".into())]);
    for id in &generic[..3] {
        let act = launch_application_with_activation(
            id,
            RECT,
            LaunchSize::Desktop,
            BTreeMap::new(),
            target.clone(),
        );
        let (decl, ctx, tgt, _) = unwrap_launch(act);
        assert_eq!(
            (decl, ctx, tgt),
            (Some(expected.clone()), exp_ctx.clone(), target.clone())
        );
    }
    assert!(selected.prepare_native().is_err());
}
