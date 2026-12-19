use super::*;

#[test]
fn declaration_never_creates_or_changes_active_discovery() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("runtime");
    let (publication, exports) =
        declare_at(&root, 4294967294, Path::new("/fixed/launcher")).unwrap();
    assert_eq!(publication, root.join(CATALOG));
    assert!(!root.exists());
    let files: BTreeMap<_, _> = exports
        .iter()
        .filter_map(|export| match &export.contents {
            ExportContents::File { bytes } => Some((
                export.path.as_str(),
                String::from_utf8(bytes.clone()).unwrap(),
            )),
            _ => None,
        })
        .collect();
    assert!(files["bus.conf"].contains(&root.join(CATALOG).join("services").display().to_string()));
    assert!(files["bus.conf"].contains(&root.join("bus").display().to_string()));
    let portal = &files["services/org.freedesktop.portal.Desktop.service"];
    assert!(portal.contains("/fixed/launcher --seeddesk-runtime-export-exec"));
    assert!(!portal.contains("/proc/"));
    // A refusal names no helper of the desktop's, so it is published as it is.
    for monitor in ["MTPVolumeMonitor", "GPhoto2VolumeMonitor"] {
        let refusal = &files[format!("services/org.gtk.vfs.{monitor}.service").as_str()];
        assert!(refusal.contains("Exec=/bin/false\n"), "{refusal}");
    }
    assert!(exports.iter().any(|entry| matches!(&entry.contents, ExportContents::Launch(launch) if launch.arguments == [crate::appearance::PORTAL_ARGUMENT])));
    let forwarding: Vec<_> = exports
        .iter()
        .filter_map(|entry| match &entry.contents {
            ExportContents::Launch(launch) if launch.forward_arguments => {
                Some((entry.path.as_str(), launch))
            }
            _ => None,
        })
        .collect();
    assert_eq!(forwarding.len(), 1);
    assert_eq!(
        forwarding[0].0,
        crate::dynamic_launcher::invocation::EXPORT_RECIPE
    );
    assert_eq!(forwarding[0].1.executable, "worker");
    assert_eq!(
        forwarding[0].1.arguments,
        [crate::dynamic_launcher::invocation::ARGUMENT]
    );
}

#[test]
fn every_bus_configuration_a_holder_is_given_is_published() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("runtime");
    let (publication, exports) =
        declare_at(&root, 4294967294, Path::new("/fixed/launcher")).unwrap();
    let files: BTreeMap<_, _> = exports
        .iter()
        .filter_map(|export| match &export.contents {
            ExportContents::File { bytes } => Some((
                export.path.clone(),
                String::from_utf8(bytes.clone()).unwrap(),
            )),
            _ => None,
        })
        .collect();
    // The same arguments every launch's holder receives, for this catalog.
    let arguments = desktop_grid::session_bus_literal_arguments_for(
        Some(&publication.join(SESSION_BUS_CONFIGURATION)),
        None,
        None,
    );
    let mut configurations = 0;
    for argument in &arguments {
        let Some(path) = argument
            .strip_prefix("--config-file=")
            .or_else(|| argument.strip_prefix("--sandbox-config-file="))
        else {
            continue;
        };
        configurations += 1;
        let name = Path::new(path)
            .strip_prefix(&publication)
            .unwrap_or_else(|_| panic!("{argument} names a file outside the catalog"))
            .to_str()
            .unwrap();
        let contents = files.get(name).unwrap_or_else(|| {
            panic!("{argument} names {name}, which the catalog never publishes")
        });
        // Its services are the published ones, never the declaration's
        // private candidate folder, which is gone once declaration returns.
        assert!(
            contents.contains(&format!(
                "<servicedir>{}</servicedir>",
                publication.join("services").display()
            )),
            "{name} does not start the published services: {contents}"
        );
    }
    assert_eq!(configurations, 2, "{arguments:?}");
}

#[test]
fn a_refused_candidate_leaves_an_accepted_catalog_complete() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("runtime");
    fs::create_dir(&root).unwrap();
    let (publication, exports) =
        declare_at(&root, 4294967294, Path::new("/fixed/accepted")).unwrap();
    let active = seeddesk_core::activation_exports::PreparedExports::prepare(
        seeddesk_core::activation_exports::ExportExecutable::for_process(std::process::id())
            .unwrap(),
        directory.path(),
        &publication,
        0,
        1,
        &exports,
    )
    .unwrap()
    .commit(0)
    .unwrap();
    let before = fs::read_link(&publication).unwrap();
    let original =
        fs::read(publication.join("services/org.freedesktop.Notifications.service")).unwrap();
    let (_, candidate) = declare_at(&root, 4294967294, Path::new("/fixed/refused")).unwrap();
    let prepared = seeddesk_core::activation_exports::PreparedExports::prepare(
        seeddesk_core::activation_exports::ExportExecutable::for_process(std::process::id())
            .unwrap(),
        directory.path(),
        &publication,
        1,
        2,
        &candidate,
    )
    .unwrap();
    drop(prepared);
    assert_eq!(fs::read_link(&publication).unwrap(), before);
    assert_eq!(
        fs::read(publication.join("services/org.freedesktop.Notifications.service")).unwrap(),
        original
    );
    drop(active);
}

#[test]
fn availability_refresh_is_coalesced_and_waits_for_action_capacity() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dirty = AtomicBool::new(true);
    let full = DesktopAction::Batch {
        actions: vec![DesktopAction::None; MAX_DESKTOP_ACTIONS],
    };
    assert_eq!(refresh(full.clone(), &dirty), full);
    assert!(dirty.load(Ordering::Acquire));
    assert_eq!(
        refresh(DesktopAction::None, &dirty),
        DesktopAction::Batch {
            actions: vec![DesktopAction::RefreshRuntimeExports]
        }
    );
    assert!(
        dirty.load(Ordering::Acquire),
        "discarding this proposal must leave refresh pending"
    );
    dirty.store(false, Ordering::Release); // The broker requested a declaration.
    assert_eq!(refresh(DesktopAction::None, &dirty), DesktopAction::None);
}
