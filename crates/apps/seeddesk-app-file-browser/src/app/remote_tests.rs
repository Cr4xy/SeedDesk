use super::*;
use crate::gvfs_protocol as wire;
use crate::remote_places::{Intent, Listing};
use crate::test_helpers::{
    control, entry_of, german_preferences, gvfs_capabilities, gvfs_handle, new_dir_app, outcome,
    payload_at, plain, Directory,
};
use seeddesk_app_ui::inventory::{ContentState, Value};

fn handle(id: char) -> wire::Handle {
    gvfs_handle("33333333333333333333333333333333", id, 1)
}

fn model(root: &Path, transport: wire::Transport) -> crate::removable_devices_protocol::Snapshot {
    let device = handle('4');
    let capabilities = gvfs_capabilities();
    let native = wire::Snapshot {
        service: device.service.clone(),
        revision: 1,
        readiness: wire::Readiness::Ready,
        bridge: None,
        discovery: wire::Completeness::Complete,
        imports: Vec::new(),
        devices: vec![wire::Device {
            handle: device.clone(),
            title: "Test device".into(),
            transport,
            can_mount: true,
            usb: Some(wire::UsbAddress { bus: 1, device: 2 }),
            capabilities: capabilities.clone(),
            failure: None,
        }],
        mounts: vec![wire::Mount {
            handle: handle('5'),
            device: Some(device),
            title: "Test device".into(),
            transport,
            readiness: wire::Readiness::Ready,
            actual_root: Some(root.to_path_buf()),
            challenge: None,
            capabilities,
        }],
    };
    let mut model = crate::removable_devices_protocol::Snapshot {
        service: "11111111111111111111111111111111".into(),
        revision: 1,
        management: Some(crate::removable_devices_protocol::Management::Available),
        gvfs: Some(native),
        ..Default::default()
    };
    model.transfer_devices = crate::removable_devices_protocol::transfer_rows(
        model.gvfs.as_ref().unwrap(),
        &model.service,
        None,
    );
    model
}

#[track_caller]
fn window() -> (Directory, App) {
    new_dir_app("native-remote-product")
}

fn observe(app: &mut App, model: crate::removable_devices_protocol::Snapshot) {
    app.deliver_removable(model);
}

fn rebind_gvfs_service(native: &mut wire::Snapshot, service: &str) {
    native.service = service.to_owned();
    for device in &mut native.devices {
        device.handle.service = native.service.clone();
    }
    for mount in &mut native.mounts {
        mount.handle.service = native.service.clone();
        if let Some(device) = &mut mount.device {
            device.service = native.service.clone();
        }
    }
}

#[track_caller]
fn take_remote_discover(app: &mut App) -> (u64, String) {
    app.take_request_matching("Request::RemoteDiscover", |r| match r {
        Request::RemoteDiscover { identity, service } => Some((identity, service)),
        _ => None,
    })
}

#[test]
fn prepared_bulk_paste_rejects_changed_historical_policy_and_preserves_the_original_vector() {
    for cut in [false, true] {
        let (scratch, mut app) = window();
        let (handled, _) = app.window_command(102);
        assert!(handled);
        let cleanup = seeddesk_app_ui::clipboard::ContentRetirement::acquire().unwrap();
        let paths = (0..6000)
            .map(|index| scratch.join(format!("item-{index}")))
            .collect::<Vec<_>>();
        let allocation = paths.as_ptr();
        let mut prepared = app
            .paste_preparation()
            .unwrap()
            .prepare(Clip { paths, cut });
        let old_policy = app.remote.file_request_policy();
        let root = scratch.join("new-projection");
        observe(&mut app, model(&root, wire::Transport::Mtp));
        let changed_policy = app.remote.file_request_policy();
        assert!(!old_policy.same_source(&changed_policy));
        app.take_requests();
        app.remote.unavailable();
        assert!(changed_policy.same_source(&app.remote.file_request_policy()));
        assert!(!app.adopt_prepared_paste(&mut prepared));
        assert_eq!(prepared.paths().as_ptr(), allocation);
        assert_eq!(prepared.paths().len(), 6000);
        assert!(app.take_requests().is_empty());
        assert!(app.notice.text().contains("Paste or drop the files again"));
        cleanup.retire(prepared);

        // A fresh preparation still sees roots whose owner is unavailable.
        let (handled, _) = app.window_command(102);
        assert!(handled);
        let cleanup = seeddesk_app_ui::clipboard::ContentRetirement::acquire().unwrap();
        let mut paths = (0..6000)
            .map(|index| scratch.join(format!("item-{index}")))
            .collect::<Vec<_>>();
        paths.push(root.join("folder/../last"));
        let allocation = paths.as_ptr();
        let preparation = app.paste_preparation().unwrap();
        assert!(
            !preparation.inline(),
            "historical roots require background validation"
        );
        let mut prepared = preparation.prepare(Clip { paths, cut });
        assert!(!app.adopt_prepared_paste(&mut prepared));
        assert_eq!(prepared.paths().as_ptr(), allocation);
        assert!(app.take_requests().is_empty());
        assert!(app.notice.text().contains(if cut {
            "cannot be changed"
        } else {
            "one ordinary remote file at a time"
        }));
        cleanup.retire(prepared);
    }
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn prepared_paste_keeps_cached_selection_authority_and_moves_only_its_validated_request() {
    for replace_cache in [false, true] {
        let (scratch, mut app) = window();
        let cleanup = seeddesk_app_ui::clipboard::ContentRetirement::acquire().unwrap();
        let clip = Clip {
            paths: (0..6000)
                .map(|index| scratch.join(format!("item-{index}")))
                .collect(),
            cut: true,
        };
        app.clip = Some(Arc::new(clip.clone()));
        assert!(app.window_command(102).0);
        let allocation = clip.paths.as_ptr();
        let mut prepared = app.paste_preparation().unwrap().prepare(clip);
        if replace_cache {
            app.clip = Some(Arc::new(Clip {
                paths: vec![scratch.join("newer")],
                cut: true,
            }));
        }
        let current_cache = app.clip.clone().unwrap();
        app.take_requests();
        assert_eq!(app.adopt_prepared_paste(&mut prepared), !replace_cache);
        if replace_cache {
            assert!(app.take_requests().is_empty());
            assert_eq!(prepared.paths().as_ptr(), allocation);
            assert!(Arc::ptr_eq(app.clip.as_ref().unwrap(), &current_cache));
        } else {
            assert!(app.clip.is_none(), "only an admitted cut is spent");
            let actual = app.take_admitted_file_request();
            assert!(
                matches!(&actual, Request::MoveMany { from, into } if from.as_ptr() == allocation && from.len() == 6000 && into == &scratch.path)
            );
            assert!(prepared.paths().is_empty(), "ownership left the answer");
            cleanup.retire((prepared, actual, current_cache));
            continue;
        }
        cleanup.retire((prepared, current_cache));
    }
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn prepared_drop_refuses_a_replaced_policy_and_never_loses_its_final_entry() {
    let (scratch, mut app) = window();
    app.drop_target = Some(DropTarget {
        into: scratch.path.clone(),
        name: "local".into(),
        mark: None,
    });
    app.drag_action(DropAction::Move);
    assert!(app.drop_began());
    let cleanup = seeddesk_app_ui::clipboard::ContentRetirement::acquire().unwrap();
    let paths = (0..6000)
        .map(|index| scratch.join(format!("from/item-{index}")))
        .collect::<Vec<_>>();
    let allocation = paths.as_ptr();
    let prepared = app.drop_preparation().unwrap().prepare(paths).unwrap();
    observe(
        &mut app,
        model(&scratch.join("new-projection"), wire::Transport::Mtp),
    );
    app.take_requests();
    let returned = match app.adopt_prepared_drop(prepared) {
        Err(returned) => returned,
        Ok(_) => panic!("changed policy must refuse old preparation"),
    };
    assert_eq!(returned.paths().as_ptr(), allocation);
    assert_eq!(
        returned.paths().last(),
        Some(&scratch.join("from/item-5999"))
    );
    assert!(app.take_requests().is_empty());
    assert!(app.take_drop_receipt().is_none());
    cleanup.retire(returned);
    crate::owned_work::finish_retirements_for_test();
}

fn enter(app: &mut App, root: &Path, completeness: wire::Completeness) {
    app.go(root);
    complete_listing(app, root, completeness);
}

#[track_caller]
fn complete_listing(app: &mut App, root: &Path, completeness: wire::Completeness) {
    let (request, object) = app.take_request_matching("main RemoteListing", |r| match r {
        Request::RemoteListing {
            owner: ListOwner::Main,
            request,
            object,
            ..
        } => Some((request, object)),
        _ => None,
    });
    let entry = entry_of(root.join("photo.jpg"), files::Kind::File, 7);
    app.remote_listed(
        request,
        root.to_path_buf(),
        object,
        Ok(Listing {
            entries: vec![entry],
            completeness,
        }),
    );
    assert!(!app.reading_directory(), "the owned listing is complete");
    app.select(0);
}

#[test]
fn a_writable_share_is_an_ordinary_folder_listed_by_its_native_owner_every_time() {
    let (scratch, mut app) = window();
    let bridge = scratch.join("bridge");
    let root = bridge.join("share");
    let mut writable = model(&root, wire::Transport::Mtp);
    writable.gvfs.as_mut().unwrap().bridge = Some(wire::Bridge {
        identity: 1,
        actual_root: bridge,
        read_only: false,
        owner: None,
    });
    observe(&mut app, writable);
    assert!(!app.remote.projected(&root));
    assert!(app.natively_listed(&root.join("folder")));
    app.take_requests();
    enter(&mut app, &root, wire::Completeness::Complete);
    // Entering its address again reloads it, still through the native lane:
    // the bridge's folder reading never stands in for the share's own listing.
    app.go(&root);
    complete_listing(&mut app, &root, wire::Completeness::Complete);
    assert_eq!(app.location_state(), ContentState::Ready);
}

#[test]
fn transfer_observer_receipt_requires_an_accepted_watch_even_on_an_empty_bus() {
    let (_scratch, mut app) = window();
    assert!(matches!(
        app.remote.observer_value(),
        Value::Resource {
            complete: false,
            ..
        }
    ));
    let mut empty = model(Path::new("/mapped"), wire::Transport::Mtp);
    let native = empty.gvfs.as_mut().unwrap();
    native.devices.clear();
    native.mounts.clear();
    empty.transfer_devices.clear();
    assert!(!app.remote.observe(&empty, false));
    assert!(matches!(
        app.remote.observer_value(),
        Value::Resource {
            complete: false,
            ..
        }
    ));
    observe(&mut app, empty.clone());
    let Value::Resource {
        complete: true,
        namespace,
        identity,
        incarnation,
    } = app.remote.observer_value()
    else {
        panic!("watch did not register")
    };
    assert_eq!(namespace, "transfer.observer");
    let receipt: serde_json::Value = serde_json::from_str(&identity).unwrap();
    assert_eq!(receipt["registered"], true);
    assert_eq!(receipt["revision"], 1);
    assert_eq!(receipt["service"], incarnation);
    assert_eq!(receipt["discovery"]["state"], "complete");
    app.removable_read(Err("The watcher lost its receiver.".into()));
    assert!(matches!(
        app.remote.observer_value(),
        Value::Resource {
            complete: false,
            ..
        }
    ));
}

#[test]
fn two_explorers_share_native_identity_and_replug_invalidates_the_old_location() {
    let (scratch, mut first) = window();
    let (_, mut second) = window();
    let root = scratch.path.join("mapped");
    let mut current = model(&root, wire::Transport::Mtp);
    observe(&mut first, current.clone());
    observe(&mut second, current.clone());
    assert_eq!(first.remote.rows[0].native, second.remote.rows[0].native);
    enter(&mut first, &root, wire::Completeness::Complete);
    let old = first.remote.rows[0].native.handle.clone();
    let old_id = first.remote.row_id(0);
    let sidebar = layout::compute(&first).sidebar.area;
    first.pointer_moved(f64::from(sidebar.x + 5), f64::from(sidebar.y + 5));
    assert!(first.sidebar_pointed_at());
    current.revision += 1;
    let native = current.gvfs.as_mut().unwrap();
    native.revision += 1;
    native.devices[0].handle.epoch += 1;
    native.mounts[0].handle.epoch += 1;
    native.mounts[0].device = Some(native.devices[0].handle.clone());
    observe(&mut first, current.clone());
    observe(&mut second, current);
    first.finish_fixture_checks();
    assert_eq!(first.directory, first.home);
    assert_eq!(first.remote.rows[0].native.handle, old);
    assert!(
        first.remote.live(0).is_none(),
        "held old rows lose authority immediately"
    );
    first.remote_action(0, Intent::Open);
    assert!(!first.has_request(|r| matches!(r, Request::RemoteOperation(_))));
    first.pointer_left();
    assert_ne!(first.remote.rows[0].native.handle, old);
    assert_ne!(first.remote.row_id(0), old_id);
    assert_eq!(first.remote.rows[0].native, second.remote.rows[0].native);
}

#[test]
fn projected_paths_disable_mutation_menus_keys_and_clipboard_copy_requires_explicit_import() {
    let (scratch, mut app) = window();
    let root = scratch.path.join("mapped");
    observe(&mut app, model(&root, wire::Transport::Mtp));
    enter(&mut app, &root, wire::Completeness::Complete);
    app.context_menu = Some(ContextMenu {
        about: MenuAbout::Selection,
        at: (0, 0),
        selected: None,
    });
    assert_eq!(
        app.menu_rows(),
        [ContextMenuAction::Open, ContextMenuAction::Import]
    );
    for action in [
        ContextMenuAction::Rename,
        ContextMenuAction::NewFolder,
        ContextMenuAction::Trash,
        ContextMenuAction::PermanentDelete,
    ] {
        assert!(
            !app.context_commands()
                .commands
                .iter()
                .find(|c| c.action == action)
                .unwrap()
                .enabled
        );
        app.activate_context_menu(action);
    }
    app.context_menu = None;
    app.press_key(Key::F2);
    app.press_key(Key::Delete);
    app.activate(Target::NewFolder, false);
    app.activate(Target::NewFile, false);
    assert!(app.dialog.is_none());
    app.ask(Request::Rename {
        path: root.join("photo.jpg"),
        name: "changed".into(),
    });
    app.ask(Request::Move {
        from: root.join("photo.jpg"),
        into: scratch.path.clone(),
    });
    let from_device = Request::CrossVolumeMove {
        from: vec![root.join("photo.jpg")],
        into: scratch.path.clone(),
    };
    let into_device = Request::CrossVolumeMove {
        from: vec![scratch.path.join("local.jpg")],
        into: root.clone(),
    };
    let mut fence = crate::remote_places::CopyFence::default();
    fence.observe(app.remote.snapshot.as_ref().unwrap());
    assert!(fence.rejects(&from_device));
    assert!(fence.rejects(&into_device));
    app.ask(from_device);
    app.ask(into_device);
    assert!(!app.has_request(|r| matches!(r, Request::FileOperation(_))));
    app.ask(Request::Copy {
        from: root.join("photo.jpg"),
        into: scratch.path.clone(),
    });
    assert!(!app.has_request(|r| matches!(r, Request::FileOperation(_))));
    assert!(app.notice.text().contains("Use Import"));
    let (_, object, _) = admit_import(&mut app);
    assert_eq!(object.relative_path, "photo.jpg");
}

#[test]
fn partial_listings_remain_failed_content_and_camera_paths_never_become_open_or_save_answers() {
    use crate::chooser::{Chooser, Purpose};
    let (scratch, mut app) = window();
    let root = scratch.path.join("mapped");
    observe(&mut app, model(&root, wire::Transport::Gphoto));
    enter(
        &mut app,
        &root,
        wire::Completeness::Partial { failure: None },
    );
    assert_eq!(app.location_state(), ContentState::Failed);
    assert_eq!(app.entries.len(), 1);
    let chooser = Chooser::in_window(app, Purpose::Open);
    assert!(chooser.would_choose().is_none());
    let (_, mut save_app) = window();
    observe(&mut save_app, model(&root, wire::Transport::Mtp));
    enter(&mut save_app, &root, wire::Completeness::Complete);
    let mut save = Chooser::in_window(save_app, Purpose::Save);
    save.suggest("photo.jpg");
    assert!(save.would_choose().is_none());
    assert!(!save.confirm_enabled());
}

#[track_caller]
fn admit_import(app: &mut App) -> (u64, wire::ObjectRef, PathBuf) {
    app.import_selection();
    app.confirm_dialog();
    app.take_request_matching("owned native import", |request| match request {
        Request::FileOperation(operation) => match operation.into_parts() {
            (
                id,
                Request::Pull {
                    object,
                    destination,
                },
            ) => Some((id, object, destination)),
            _ => None,
        },
        _ => None,
    })
}

#[test]
fn smb_and_davs_import_controls_keep_binary_empty_and_unicode_object_identity() {
    use crate::worker::Event;
    for transport in [wire::Transport::Smb, wire::Transport::Davs] {
        for (name, count) in [("bytes.bin", 7), ("zero.bin", 0), ("café.txt", 13)] {
            let (scratch, mut app) = window();
            let root = scratch.path.join("mapped");
            observe(&mut app, model(&root, transport));
            enter(&mut app, &root, wire::Completeness::Complete);
            // Supply the completed native listing's exact specimen. Only the
            // backend is controlled: selection, Actions, editor, request and
            // terminal receipt are the real App path used by File Explorer.
            app.entries[0].path = root.join(name);
            app.entries[0].name = name.into();
            app.entries[0].size = count;
            app.context_menu = Some(ContextMenu {
                about: MenuAbout::Selection,
                at: (0, 0),
                selected: None,
            });
            app.activate_context_menu(ContextMenuAction::Import);
            assert_eq!(app.dialog.as_ref().unwrap().title, format!("Import {name}"));
            let destination = scratch.path.join("local destination");
            app.window_key(Key::Character, control(), Some("a"));
            let (_, asked) = app.window_key(Key::Character, control(), Some("v"));
            assert_eq!(asked, Some(WindowClipboard::Wanted));
            assert!(app.paste_from_window(destination.to_str().unwrap()));
            app.window_key(Key::Enter, plain(), None);
            let mut operations = app.take_requests_matching(|request| match request {
                Request::FileOperation(operation) => Some(operation.into_parts()),
                _ => None,
            });
            assert_eq!(operations.len(), 1, "confirmation dispatched one import");
            let (id, request) = operations.pop().unwrap();
            let Request::Pull {
                object,
                destination: output,
            } = request
            else {
                panic!("Import dispatched another operation: {request:?}");
            };
            assert_eq!(object.relative_path, name);
            assert_eq!(output, destination.join(name));
            let status = wire::Import {
                handle: handle('6'),
                source: object,
                destination: output.clone(),
                partial: destination.join("partial"),
                bytes: count,
                total: Some(count),
                state: wire::ImportState::Complete,
                published: true,
            };
            assert!(app.file_operation_event(id, Event::RemoteImport(status)));
            assert!(app.file_operation_event(
                id,
                Event::Done(Outcome {
                    message: "Imported locally".into(),
                    failed: false,
                    open: Some(output),
                    ..Default::default()
                })
            ));
            assert_eq!(
                app.foreground_work_state(),
                Some((id, WorkState::Succeeded))
            );
            assert_eq!(app.remote.last_import.as_ref().unwrap().bytes, count);
            assert!(
                !app.has_request(|r| matches!(r, Request::FileOperation(_))),
                "terminal receipt must not start another import"
            );
        }
    }
}

#[test]
fn import_completion_requires_its_native_terminal_receipt_and_cancel_preserves_partial_evidence() {
    use crate::worker::Event;
    let (scratch, mut app) = window();
    let root = scratch.path.join("mapped");
    observe(&mut app, model(&root, wire::Transport::Mtp));
    enter(&mut app, &root, wire::Completeness::Complete);
    let (id, source, destination) = admit_import(&mut app);
    let mut status = wire::Import {
        handle: handle('6'),
        source,
        destination: destination.clone(),
        partial: scratch.path.join("photo.jpg.partial"),
        bytes: 3,
        total: Some(7),
        state: wire::ImportState::Running,
        published: false,
    };
    assert!(!app.file_operation_event(id + 1, Event::RemoteImport(status.clone())));
    app.file_operation_event(id, Event::RemoteImport(status.clone()));
    assert_eq!(app.foreground_work_state(), Some((id, WorkState::Pending)));
    app.file_operation_event(
        id,
        Event::Done(Outcome::localized(
            ui::owned("File operation finished", &[]),
            false,
            Some(destination),
            None,
        )),
    );
    assert_eq!(app.foreground_work_state(), Some((id, WorkState::Failed)));
    assert_eq!(
        app.notice.descriptor().unwrap().key(),
        "The import did not confirm a completed local file. Check the destination folder for a partial file.",
    );
    app.dialog = None;
    complete_listing(&mut app, &root, wire::Completeness::Complete);
    let (next, source, destination) = admit_import(&mut app);
    status.source = source;
    status.destination = destination;
    app.file_operation_event(next, Event::RemoteImport(status.clone()));
    app.activate(Target::CancelTransfer, false);
    assert_eq!(
        app.foreground_work_state(),
        Some((next, WorkState::Pending))
    );
    status.state = wire::ImportState::Cancelled;
    app.file_operation_event(next, Event::RemoteImport(status.clone()));
    app.file_operation_event(next, Event::Done(outcome("Partial output remains.", true)));
    assert_eq!(app.foreground_work_state(), Some((next, WorkState::Failed)));
    assert_eq!(
        app.remote.last_import.as_ref().unwrap().partial,
        status.partial
    );
}

#[test]
fn transfer_inventory_binds_observer_actions_destination_and_import_source_to_product_controls() {
    let (scratch, mut app) = window();
    let root = scratch.path.join("mapped");
    observe(&mut app, model(&root, wire::Transport::Mtp));
    let inventory = crate::inspect::inventory(&app, 128);
    assert!(inventory.nodes.iter().any(|node| node.control_id.as_deref()
        == Some("transfer-device-observer")
        && matches!(node.value, Some(Value::Resource { complete: true, .. }))));
    let id = app.remote.row_id(0).unwrap();
    for operation in ["open", "import", "disconnect"] {
        let control = format!("transfer-row-{id}-{operation}");
        assert!(
            inventory
                .nodes
                .iter()
                .any(|node| node.control_id.as_deref() == Some(control.as_str())
                    && matches!(node.value, Some(Value::Resource { complete: true, .. }))),
            "missing {control}"
        );
    }
    enter(&mut app, &root, wire::Completeness::Complete);
    app.import_selection();
    let inventory = crate::inspect::inventory(&app, 128);
    assert!(inventory.nodes.iter().any(|node| node.control_id.as_deref()
        == Some("transfer-import-destination-field")
        && matches!(node.value, Some(Value::Text { complete: true, .. }))));
    assert!(inventory.nodes.iter().any(|node| node.control_id.as_deref() == Some("transfer-import-confirm") && matches!(node.value, Some(Value::Resource { ref namespace, complete: true, .. }) if namespace == "transfer.object")));
}

#[test]
fn finishing_import_disables_cancel_and_only_published_native_completion_succeeds() {
    use crate::worker::Event;
    let (scratch, mut app) = window();
    let root = scratch.path.join("mapped");
    observe(&mut app, model(&root, wire::Transport::Mtp));
    enter(&mut app, &root, wire::Completeness::Complete);
    let (id, source, destination) = admit_import(&mut app);
    let mut status = wire::Import {
        handle: handle('6'),
        source,
        destination,
        partial: scratch.path.join("photo.jpg.partial"),
        bytes: 7,
        total: Some(7),
        state: wire::ImportState::Finishing,
        published: false,
    };
    app.file_operation_event(id, Event::RemoteImport(status.clone()));
    assert!(!app.cancel_transfer_enabled());
    app.activate(Target::CancelTransfer, false);
    assert!(!app.transfer_cancel_requested);
    assert_eq!(app.foreground_work_state(), Some((id, WorkState::Pending)));
    status.state = wire::ImportState::Complete;
    status.published = true;
    app.file_operation_event(id, Event::RemoteImport(status));
    app.file_operation_event(
        id,
        Event::Done(Outcome {
            message: "Imported locally".into(),
            failed: false,
            open: Some(scratch.path.clone()),
            ..Outcome::default()
        }),
    );
    assert_eq!(
        app.foreground_work_state(),
        Some((id, WorkState::Succeeded))
    );
    app.finish_fixture_checks();
    assert_eq!(app.directory, scratch.path);
    assert!(app.remote.status_text().starts_with("Imported"));
}

#[test]
fn worker_retirement_and_failed_sends_invalidate_observer_and_pending_import_authority() {
    use crate::worker::WorkerSource;
    let (scratch, mut app) = window();
    let root = scratch.path.join("mapped");
    observe(&mut app, model(&root, wire::Transport::Mtp));
    enter(&mut app, &root, wire::Completeness::Complete);
    app.import_selection();
    app.confirm_dialog();
    let request = Request::FileOperation(app.take_file_op());
    assert!(app.remote.import_request.is_some());
    assert!(app.file_operation_send_failed(&request));
    assert!(app.remote.import_request.is_none());
    assert!(app.worker_stopped(WorkerSource::DeviceWatch));
    app.finish_fixture_checks();
    assert!(matches!(
        app.remote.observer_value(),
        Value::Resource {
            complete: false,
            ..
        }
    ));
    assert_eq!(app.directory, app.home);
}

#[test]
fn native_only_camera_files_never_request_path_open_preview_or_recursive_copy() {
    let (_scratch, mut app) = window();
    let mut model = model(Path::new("/unused"), wire::Transport::Gphoto);
    model.gvfs.as_mut().unwrap().mounts[0].actual_root = None;
    observe(&mut app, model);
    let root =
        crate::remote_places::Place::of(&app.remote.snapshot.as_ref().unwrap().mounts[0]).root;
    enter(&mut app, &root, wire::Completeness::Complete);
    let entry = app.single_selection().unwrap().clone();
    app.preview(&entry, None);
    app.open_selection();
    assert!(matches!(
        app.dialog.as_ref().map(|d| &d.kind),
        Some(DialogKind::ImportDestination { .. })
    ));
    assert!(!app.has_request(|r| matches!(r, Request::Open { .. } | Request::OpenWith { .. })));
    app.dialog = None;
    app.entries[0].kind = files::Kind::Directory;
    let (_, clip) = app.clip_selection(false);
    assert!(clip.is_none());
    app.ask(Request::CopyMany {
        from: vec![root.join("folder")],
        into: app.home.clone(),
    });
    assert!(!app.has_request(|r| matches!(r, Request::FileOperation(_))));
}

#[test]
fn an_exact_selected_lease_disambiguates_shared_roots_without_widening_access() {
    let (scratch, mut app) = window();
    let root = scratch.path.join("mapped");
    let mut shared = model(&root, wire::Transport::Smb);
    let mut alias = shared.gvfs.as_ref().unwrap().mounts[0].clone();
    alias.handle.id = "77777777777777777777777777777777".into();
    shared.gvfs.as_mut().unwrap().mounts.push(alias.clone());
    observe(&mut app, shared);
    assert!(app.remote.place(&root).is_none());
    assert!(app
        .remote
        .place_for(&scratch.path, Some(&alias.handle))
        .is_none());
    assert!(app.open_remote_mount(&alias.handle, &root));
    assert_eq!(app.remote_browse.as_ref(), Some(&alias.handle));
    let object = app.take_request_matching("RemoteListing", |r| match r {
        Request::RemoteListing { object, .. } => Some(object),
        _ => None,
    });
    assert_eq!(object.mount, alias.handle);
    assert_eq!(object.relative_path, "");
}

#[test]
fn refresh_retries_failed_service_with_owned_completion_and_watch_still_owns_registration() {
    let (scratch, mut app) = window();
    let root = scratch.path.join("mapped");
    let mut failed = model(&root, wire::Transport::Mtp);
    let failure = wire::Failure::new(
        wire::FailureKind::MissingPackage,
        "Install the required source packages, then refresh.",
    );
    failed.gvfs.as_mut().unwrap().readiness = wire::Readiness::Failed {
        failure: failure.clone(),
    };
    failed.gvfs.as_mut().unwrap().discovery = wire::Completeness::Failed { failure };
    observe(&mut app, failed.clone());
    app.activate(Target::Refresh, false);
    let (identity, service) = take_remote_discover(&mut app);
    assert_eq!(
        app.foreground_work_state(),
        Some((identity, WorkState::Pending))
    );
    assert!(!app.remote_discovered(
        identity + 1,
        &service,
        Ok(crate::remote_places::Discovery::Restarting)
    ));
    assert!(app.remote_discovered(
        identity,
        &service,
        Ok(crate::remote_places::Discovery::Restarting)
    ));
    app.removable_read(Err("Source endpoint restarting".into()));
    assert_eq!(
        app.foreground_work_state(),
        Some((identity, WorkState::Pending))
    );
    let mut ready = failed.gvfs.as_ref().unwrap().clone();
    ready.revision += 1;
    ready.readiness = wire::Readiness::Ready;
    ready.discovery = wire::Completeness::Complete;
    rebind_gvfs_service(&mut ready, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    // An operation reply cannot register the receiver or complete recovery.
    app.remote_discovered(
        identity,
        &service,
        Ok(crate::remote_places::Discovery::Replied(ready.clone())),
    );
    assert_eq!(
        app.foreground_work_state(),
        Some((identity, WorkState::Pending))
    );
    assert!(matches!(
        app.remote.observer_value(),
        Value::Resource {
            complete: false,
            ..
        }
    ));
    failed.gvfs = Some(ready);
    failed.revision += 1;
    observe(&mut app, failed);
    assert_eq!(
        app.foreground_work_state(),
        Some((identity, WorkState::Succeeded))
    );
    assert!(matches!(
        app.remote.observer_value(),
        Value::Resource { complete: true, .. }
    ));
    assert!(app.remote.rows[0].can_open());
}

#[test]
fn source_recovery_deadline_uses_the_manual_ui_clock_and_retires_its_owned_work() {
    let (_scratch, mut app) = window();
    let now = std::time::Instant::now();
    app.set_control_clock_for_test(now);
    let mut failed = model(Path::new("/mapped"), wire::Transport::Mtp);
    failed.gvfs.as_mut().unwrap().readiness = wire::Readiness::Failed {
        failure: wire::Failure::new(wire::FailureKind::MissingPackage, "Missing backend"),
    };
    observe(&mut app, failed);
    app.activate(Target::Refresh, false);
    let (id, service) = take_remote_discover(&mut app);
    app.remote_discovered(
        id,
        &service,
        Ok(crate::remote_places::Discovery::Restarting),
    );
    assert_eq!(app.foreground_work_state(), Some((id, WorkState::Pending)));
    assert!(!app.expire_remote_recovery(now + std::time::Duration::from_secs(89)));
    assert!(app.expire_remote_recovery(now + std::time::Duration::from_secs(90)));
    assert_eq!(app.foreground_work_state(), Some((id, WorkState::Failed)));
    assert!(app.notice.text().contains("did not confirm recovery"));
}

#[test]
fn a_restarted_source_owner_that_is_still_failed_cannot_complete_recovery_successfully() {
    let (_scratch, mut app) = window();
    let mut failed = model(Path::new("/mapped"), wire::Transport::Mtp);
    let reason = wire::Failure::new(
        wire::FailureKind::MissingPackage,
        "The required backend is still missing",
    );
    failed.gvfs.as_mut().unwrap().readiness = wire::Readiness::Failed {
        failure: reason.clone(),
    };
    observe(&mut app, failed.clone());
    app.activate(Target::Refresh, false);
    let (id, service) = take_remote_discover(&mut app);
    app.remote_discovered(
        id,
        &service,
        Ok(crate::remote_places::Discovery::Restarting),
    );
    failed.revision += 1;
    rebind_gvfs_service(
        failed.gvfs.as_mut().unwrap(),
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    );
    observe(&mut app, failed);
    assert_eq!(app.foreground_work_state(), Some((id, WorkState::Failed)));
    assert!(app.notice.text().contains("still missing"));
    assert!(matches!(
        app.remote.observer_value(),
        Value::Resource {
            complete: false,
            ..
        }
    ));
}

#[test]
fn the_phones_and_cameras_section_speaks_the_current_language() {
    let (scratch, mut app) = window();
    observe(
        &mut app,
        model(&scratch.path.join("mapped"), wire::Transport::Mtp),
    );
    crate::regional::with_preferences(&german_preferences(), || {
        app.appearance_changed();
        let layout = layout::compute(&app);
        let row = layout.sidebar.transfers[0];
        let labels = |area: Rect| {
            payload_at(&app, area)
                .nodes
                .into_iter()
                .map(|node| node.label)
                .collect::<Vec<_>>()
        };
        assert!(
            labels(layout.sidebar.transfers_heading).contains(&"Telefone und Kameras".to_owned())
        );
        assert!(labels(layout.sidebar.transfers_status).contains(
            &"Öffnen Sie ein Telefon, um seine Dateien anzusehen und zu ändern".to_owned()
        ));
        assert!(labels(row.detail)
            .contains(&"Verbunden · öffnen, um Dateien anzusehen und zu ändern".to_owned()));
        for (area, words) in [
            (row.action, "Öffnen"),
            (row.import, "Importieren"),
            (row.disconnect, "Trennen"),
        ] {
            assert!(!area.is_empty(), "{words}");
            let names = labels(area);
            assert!(
                names.contains(&format!("{words} Test device")),
                "{words}: {names:?}"
            );
            assert!(
                area.width >= app.chip_width(words).min(row.area.width) - 8,
                "{words}"
            );
        }
    });
}
