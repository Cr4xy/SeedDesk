//! Shared synthetic test fixtures for desktop-side portal suites.
//! These helpers construct deterministic inputs to generation policy only;
//! kernel, private-bus and broker attestation live in their own suites.
use super::*;
use crate::notification_portal::Action;
use seeddesk_core::{
    dbus::{owned_value::OwnedValue, Value},
    desktop_protocol::{
        ApplicationDisplayServer, ApplicationSource, ApplicationValue, ApplicationWorkingDirectory,
        DesktopServiceOrigin, DesktopServiceProcess, ExecutableLeaseRef, ExecutableRequestId,
        ExecutableSourceIdentity, PreparedExecutable, PreparedExecutableState,
    },
    launch_image::{ApplicationRecipeRevision, AuthenticatedImage, ImageRevision},
    process_facts::ProcessReference,
};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub(super) fn proc_ref(pid: u32, start_ticks: u64) -> ProcessReference {
    ProcessReference { pid, start_ticks }
}
pub(super) fn service_origin(
    peer: (u32, u64),
    delegated: Option<(u32, u64)>,
    bus_application_id: Option<&str>,
    service_context: BTreeMap<String, String>,
) -> DesktopServiceOrigin {
    let mk = |(pid, start_ticks), program: &str| DesktopServiceProcess {
        pid,
        start_ticks,
        program: program.into(),
    };
    DesktopServiceOrigin {
        installed_program: Default::default(),
        confined_application: None,
        peer: mk(peer, "fixture holder"),
        delegated: delegated.map(|d| mk(d, "fixture caller")),
        bus_application_id: bus_application_id.map(str::to_owned),
        service_context,
    }
}
pub(super) fn exec_request(ch: char) -> ExecutableRequestId {
    serde_json::from_value(serde_json::json!(ch.to_string().repeat(32))).unwrap()
}
pub(super) fn exec_lease(ch: char, serial: u64) -> ExecutableLeaseRef {
    ExecutableLeaseRef {
        session: ch.to_string().repeat(32),
        serial,
    }
}
pub(super) fn copy_native(root: &Path, name: &str) -> PathBuf {
    let path = root.join(name);
    fs::copy("/usr/bin/true", &path).unwrap();
    path
}
pub(super) fn prepared_receipt(
    path: &Path,
    request: ExecutableRequestId,
    reference: ExecutableLeaseRef,
    application_id: &str,
    expires_monotonic_micros: u64,
) -> PreparedExecutable {
    let metadata = fs::metadata(path).unwrap();
    PreparedExecutable {
        request,
        reference,
        application_id: application_id.into(),
        source: ExecutableSourceIdentity {
            build_id: "fixture-build".into(),
            device: metadata.dev(),
            inode: metadata.ino(),
        },
        expires_monotonic_micros,
        result: PreparedExecutableState::Prepared {
            path: path.to_str().unwrap().into(),
        },
    }
}
pub(super) fn bundled_spec(id: &str, arguments: Vec<ApplicationValue>) -> ApplicationSpec {
    ApplicationSpec {
        id: id.into(),
        source: ApplicationSource::Bundled {
            artifact: id.into(),
        },
        launcher: None,
        arguments,
        environment: BTreeMap::new(),
        working_directory: ApplicationWorkingDirectory::SessionHome,
        display_server: ApplicationDisplayServer::Wayland,
        background: None,
    }
}
pub(super) fn manifest_spec(id: &str) -> ApplicationSpec {
    manifest::generation_manifest_with_controller(desktop_policy(), String::new())
        .applications
        .into_iter()
        .find(|spec| spec.id == id)
        .unwrap()
}
pub(super) fn auth_image(
    source_key: String,
    revision: ImageRevision,
    launch_recipe: Option<ApplicationRecipeRevision>,
    device: u64,
    inode: u64,
    subject: (u32, u64),
) -> AuthenticatedImage {
    AuthenticatedImage {
        source_key,
        revision,
        launch_recipe,
        device,
        inode,
        subject: proc_ref(subject.0, subject.1),
    }
}
pub(super) fn write_desktop_entry(dir: &Path, id: &str, name: &str, exec: &str, extra: &str) {
    let raw = format!("[Desktop Entry]\nType=Application\nName={name}\nExec={exec}\n{extra}");
    seeddesk_atomic_file::write(dir.join(format!("{id}.desktop")), raw).unwrap();
}
pub(super) fn publish_catalog(catalog: &program::TestCatalog, dir: &Path) {
    catalog.publish(dir);
    assert!(!program::poll_catalog_prefetch());
}
pub(super) fn publish_catalog_with(
    catalog: &program::TestCatalog,
    dirs: &[PathBuf],
    search: &[PathBuf],
) {
    catalog.publish_with_context(dirs, search);
    assert!(!program::poll_catalog_prefetch());
}
pub(super) fn sample_png(rgba: [u8; 4]) -> Vec<u8> {
    seeddesk_core::png::encode_rgba(2, 2, &rgba.repeat(4)).unwrap()
}
pub(super) fn flat_actions(action: DesktopAction) -> Vec<DesktopAction> {
    match action {
        DesktopAction::Batch { actions } => actions.into_iter().flat_map(flat_actions).collect(),
        DesktopAction::None => Vec::new(),
        other => vec![other],
    }
}
pub(super) fn rect_center(r: Rect) -> Point {
    Point {
        x: f64::from(r.x + r.width / 2),
        y: f64::from(r.y + r.height / 2),
    }
}
pub(super) fn active_desk_state() -> DesktopState {
    let mut state = tests::desk_state();
    (
        state.power.session_active,
        state.power.preparing,
        state.power.lock_required,
    ) = (true, false, false);
    state
}
pub(super) fn key_press_full(code: u32, physical: bool, remote: bool) -> KeyPress {
    KeyPress {
        press_serial: usize::from(!remote) as u64,
        evdev_code: code,
        keysym: 0,
        text: None,
        state: ShortcutKeyState::Pressed,
        modifiers: ShortcutModifiers::default(),
        physical_modifiers: physical.then(ShortcutModifiers::default),
        other_modifiers: false,
        broker_owned: false,
        remote,
    }
}
pub(super) fn begin_wallpaper(state: &mut DesktopState, broker_request: u64) {
    let wp = portal_wallpaper::PortalWallpaper {
        broker_request,
        request_handle: format!(
            "/org/freedesktop/portal/desktop/request/1_7/wallpaper{broker_request}"
        ),
        application_id: "fixture-editor".into(),
        application_instance: DesktopApplicationInstance::Launch { serial: 7 },
        origin: service_origin((41, 9), None, None, BTreeMap::new()),
        parent: None,
        target: portal::WallpaperTarget::Background,
        prepared_path: b"/proc/41/root/tmp/fixture/image.rgba".to_vec(),
        applying: false,
    };
    let mut gen = owned_generation_state(state);
    gen.portal_policy_version = portal::POLICY_WIRE_VERSION;
    assert_eq!(
        portal_wallpaper::begin(state, &mut gen, wp),
        DesktopAction::None
    );
    write_generation_state(state, gen);
}
pub(super) fn fingerprinted_image(
    path: &Path,
    spec: &ApplicationSpec,
    key: String,
    subject: (u32, u64),
) -> AuthenticatedImage {
    let img = seeddesk_core::launch_image::fingerprint_trusted_file(&fs::File::open(path).unwrap())
        .unwrap();
    let recipe = Some(seeddesk_core::launch_image::application_recipe_revision(spec).unwrap());
    auth_image(key, img.revision, recipe, img.device, img.inode, subject)
}
pub(super) fn launcher_request_facts(
    spec: &ApplicationSpec,
    key: String,
    path: &Path,
    ctx: BTreeMap<String, String>,
    reg: bool,
) -> dynamic_launcher_source::RequestFacts {
    let principal =
        reg.then(
            || seeddesk_core::service_principal::DesktopServicePrincipal::Registered {
                application_id: spec.id.clone(),
            },
        );
    dynamic_launcher_source::RequestFacts {
        source: DesktopServiceRequestSource::Application,
        application: spec.id.clone(),
        instance: DesktopApplicationInstance::Launch { serial: 1 },
        origin: service_origin((10, 11), Some((20, 21)), Some(&spec.id), ctx),
        principal,
        relay: true,
        image: Some(fingerprinted_image(path, spec, key, (20, 21))),
    }
}
pub(super) fn grant_launcher_approval(
    auth: &mut crate::dynamic_launcher::authority::Authority,
    now_ms: u64,
    caller: &crate::dynamic_launcher::authority::AuthenticatedCaller,
    name: &str,
    icon: crate::dynamic_launcher::authority::IconRef,
    editable_icon: bool,
    ttl_ms: u64,
) -> crate::dynamic_launcher::authority::InstallGrant {
    use crate::dynamic_launcher::authority::*;
    let pres = Presentation {
        name: name.into(),
        icon,
    };
    let req = PrepareRequest {
        presentation: pres.clone(),
        launcher_type: LauncherType::Application,
        target: None,
        editable_name: true,
        editable_icon,
    };
    let tkt = OpaqueTicket::new("fixture_ticket_0001".into()).unwrap();
    let prompt = auth.prepare(now_ms, caller, tkt, req, ttl_ms).unwrap();
    let ent = OpaqueToken::new("fixture_entropy_0001".into()).unwrap();
    auth.approve(now_ms, caller, &prompt.id, pres, ent, ttl_ms)
        .unwrap()
}
pub(super) fn registered_launcher_facts(
    app: &RepositoryApplication,
    path: &Path,
) -> (ApplicationSpec, dynamic_launcher_source::RequestFacts) {
    let spec = repository_program_spec(app);
    let slot = crate::dynamic_launcher::admission::registered_installation_key(
        &spec,
        app.repository.as_deref(),
    )
    .unwrap();
    let ctx = BTreeMap::from([(
        crate::dynamic_launcher::admission::SOURCE_CONTEXT.into(),
        slot,
    )]);
    (
        spec.clone(),
        launcher_request_facts(&spec, format!("catalog:{}", app.id), path, ctx, true),
    )
}
pub(super) fn installed_launcher_facts(
    id: &str,
) -> (
    dynamic_launcher_source::SourceSnapshot,
    dynamic_launcher_source::RequestFacts,
) {
    let sel = program::cached_entry_source(id).unwrap();
    let key = sel
        .declaration_for_launch()
        .map(|d| d.source_key.clone())
        .unwrap_or_else(|| "unbound".into());
    let launcher = manifest_spec(DESKTOP_ENTRY_APPLICATION_ID);
    let ctx = BTreeMap::from([("desktop_application".into(), id.into())]);
    let facts = launcher_request_facts(&launcher, key, Path::new("/usr/bin/true"), ctx, false);
    let snap = dynamic_launcher_source::SourceSnapshot::Installed {
        selected: Box::new(sel),
        launcher: Box::new(launcher),
    };
    (snap, facts)
}
pub(super) fn portal_action(name: &str, target: Option<Value>) -> Action {
    let target = target.map(|v| OwnedValue::from_value(&v).unwrap());
    serde_json::from_value(serde_json::json!({ "name": name, "target": target })).unwrap()
}
pub(super) fn portal_binding_and_route(
    id: &str,
    pid: u32,
    birth: u64,
) -> (
    crate::notification_portal::lifetime::ActivationBinding,
    crate::notification_portal::lifetime::LiveRoute,
) {
    let b = crate::notification_portal::lifetime::ActivationBinding::Installed {
        desktop_id: id.into(),
        recipe_fingerprint: "a".repeat(64),
        image_revision: "b".repeat(64).parse().unwrap(),
    };
    let r = crate::notification_portal::lifetime::LiveRoute {
        bus_instance: "1".repeat(32),
        service_instance: "2".repeat(32),
        sender: ":1.2".into(),
        caller: proc_ref(pid, birth),
        helper_instance: "3".repeat(32),
        helper: proc_ref(pid - 1, birth - 1),
    };
    (b, r)
}
pub(super) fn portal_note(
    id: &str,
    title: &str,
    priority: &str,
    default_action: Option<&str>,
) -> crate::notification_portal::Notification {
    let def = default_action.map(|n| serde_json::json!({"name": n, "target": null}));
    serde_json::from_value(serde_json::json!({
        "id": id,
        "presentation": {"title": title, "body": "Body", "priority": priority, "icon": null},
        "actions": {"default_action": def, "buttons": []}
    }))
    .unwrap()
}
pub(super) fn published_notification(
    instance: &str,
    id: u32,
    summary: &str,
    urgency: u8,
    actions: Vec<notifications::NotificationAction>,
) -> notifications::PublishedNotification {
    notifications::PublishedNotification {
        key: notifications::NotificationKey {
            instance: instance.into(),
            id,
        },
        app_name: "Untrusted label".into(),
        desktop_entry: Some("untrusted-entry".into()),
        summary: summary.into(),
        body: "Private notification body".into(),
        urgency,
        icon: None,
        actions,
    }
}
