//! Real pointer/shared-field input, controller receipts, and retained app frames.
use super::*;
#[allow(unused_imports)]
use crate::pages::network::enterprise::MethodPresentation as _;
#[allow(unused_imports)]
use crate::pages::network::model::{
    DevicePresentation as _, KindPresentation as _, NetworkPresentation as _,
    ReachPresentation as _, SecurityPresentation as _, StatePresentation as _,
};
use crate::pages::network::{
    configuration_app::{CloseState, Form},
    layout,
    profile_client::{Command, SaveReceipt},
};
use seeddesk_app_services::file_question::stand_in;
use seeddesk_settings_ui::test_support::{
    with_language, AppearanceGuard, Frame, CTRL, PLAIN, SHIFT,
};
use seeddesk_ui::appearance::{self, Snapshot, TextSize};

use super::test_support::*;
use super::test_support::{inventory, profile_key, published_control_id, UUID};
#[test]
fn manual_dual_stack_edits_failures_and_exact_save_receipts_use_the_real_gui() {
    let mut h = Editor::loaded();
    for (family, address, dns, route, gateway) in [
        (
            c::Family::V4,
            "192.0.2.4/24",
            "192.0.2.53",
            "198.51.100.0/24",
            "192.0.2.1",
        ),
        (
            c::Family::V6,
            "2001:db8::4/64",
            "2001:db8::53",
            "2001:db8:1::/64",
            "2001:db8::1",
        ),
    ] {
        let f = family.section();
        h.click(&profile(&format!("field.{f}.method=manual")));
        h.click(&profile(&format!("{f}.add-address")));
        h.replace(&profile(&format!("field.{f}.address.0")), address);
        h.replace(&profile(&format!("field.{f}.dns")), dns);
        h.click(&profile(&format!("{f}.add-route")));
        h.replace(&profile(&format!("field.{f}.route.0.destination")), route);
        h.replace(&profile(&format!("field.{f}.route.0.next-hop")), gateway);
        h.replace(&profile(&format!("field.{f}.route.0.metric")), "42");
    }
    h.replace(&profile("field.ipv4.address.0"), "malformed retained");
    h.click(&profile("save"));
    assert!(h.commands().is_empty());
    assert_eq!(
        h.app.configuration_ui.as_ref().unwrap().fields[&profile("field.ipv4.address.0")].text(),
        "malformed retained"
    );
    let laid = sheet(&h.app);
    let save = laid.find(&profile("save")).unwrap();
    assert!(!save.enabled());
    assert!(save.reason().is_some());
    assert_eq!(laid.footer_text, save.reason().unwrap());
    h.replace(&profile("field.ipv4.address.0"), "192.0.2.4/24");
    h.click(&profile("save"));
    let commands = h.commands();
    assert_eq!(commands.len(), 1);
    let command = &commands[0];
    let Command::Save {
        snapshot: saved,
        draft,
        ..
    } = command
    else {
        panic!("save dispatched {command:?}")
    };
    assert_eq!(saved.identity, identity());
    let mut changed = snapshot();
    changed.settings = draft.patched(saved).unwrap();
    changed.version += 1;
    assert!(draft.ipv4.dns.contains("192.0.2.53"));
    assert!(draft.ipv6.dns.contains("2001:db8::53"));
    assert_eq!(h.app.configuration.close_state(), CloseState::Pending);
    h.app.configuration_event(c::Event::Saved {
        token: command.token() + 1,
        result: Ok(SaveReceipt {
            identity: identity(),
            snapshot: Some(changed.clone()),
        }),
    });
    assert_eq!(h.app.configuration.close_state(), CloseState::Pending);
    h.app
        .configuration_event(command.failed(c::Failure::Permission));
    assert_eq!(h.app.configuration.close_state(), CloseState::Unsaved);
    assert!(sheet(&h.app).footer_text.contains("not allowed"));
    assert!(
        inventory_for(&h.app)
            .nodes
            .iter()
            .any(|node| node.label.contains("not allowed")),
        "real failure stays visible beside Save without scrolling"
    );
    assert_eq!(
        h.app.configuration_ui.as_ref().unwrap().fields[&profile("field.ipv4.address.0")].text(),
        "192.0.2.4/24"
    );
    h.click(&profile("save"));
    let retry = h.commands().remove(0);
    h.app.configuration_event(c::Event::Saved {
        token: retry.token(),
        result: Ok(SaveReceipt {
            identity: identity(),
            snapshot: Some(changed),
        }),
    });
    assert_eq!(h.app.configuration.close_state(), CloseState::Clean);
    assert!(h.commands().is_empty(), "saving never reconnects");
    h.click(&profile("reconnect"));
    assert!(
        matches!(h.commands().as_slice(), [Command::Activate { profile, .. }] if profile == &identity())
    );
    h.paint(1);
}

#[test]
fn held_indexed_address_route_and_peer_controls_keep_their_original_revision() {
    for route in [false, true] {
        let mut h = Editor::loaded();
        for _ in 0..3 {
            h.edit(if route {
                c::Edit::AddRoute(c::Family::V4)
            } else {
                c::Edit::AddAddress(c::Family::V4)
            });
        }
        let id = profile(if route {
            "ipv4.remove-route.1"
        } else {
            "ipv4.remove-address.1"
        });
        let at = point(h.reveal(&id));
        h.app.pressed(at.0, at.1);
        h.edit(if route {
            c::Edit::RemoveRoute(c::Family::V4, 0)
        } else {
            c::Edit::RemoveAddress(c::Family::V4, 0)
        });
        let at = point(h.reveal(&id));
        h.app.released(at.0, at.1);
        let d = &h.app.configuration.profiles.editor().unwrap().draft.ipv4;
        assert_eq!(
            if route {
                d.routes.len()
            } else {
                d.addresses.len()
            },
            2,
            "held release must not remove the shifted row"
        );
        assert!(
            h.app.configuration.error.is_some(),
            "stale target rejected by controller"
        );
    }
    let mut h = Editor::new();
    h.app
        .configuration
        .opened(NewKind::WireGuard, UUID.into(), None)
        .unwrap();
    h.app.configuration_sync();
    for _ in 0..2 {
        h.click(&draft("add-peer"));
    }
    let id = draft("remove-peer.1");
    let at = point(h.reveal(&id));
    h.app.pressed(at.0, at.1);
    let revision = h.app.configuration.forms[UUID].revision;
    h.app.configuration_action(Action::WireGuard(
        UUID.into(),
        revision,
        WireGuardEdit::RemovePeer(0),
    ));
    let at = point(h.reveal(&id));
    h.app.released(at.0, at.1);
    let Form::WireGuard(form) = &h.app.configuration.forms[UUID].form else {
        panic!()
    };
    assert_eq!(form.draft().peers.len(), 2);
}

#[test]
fn focused_fields_reconcile_authority_and_keep_selection_for_accepted_typing_and_language() {
    let mut h = Editor::loaded();
    let id = profile("field.name");
    h.replace(&id, "Alpha beta");
    h.key(0xff50, Key::Home, PLAIN, None);
    h.key(0, Key::Character, PLAIN, Some("X"));
    assert_eq!(
        h.app.configuration_ui.as_ref().unwrap().fields[&id].caret(),
        1
    );
    h.app.configuration_sync();
    h.key(0, Key::Character, PLAIN, Some("Y"));
    assert_eq!(
        h.app.configuration_ui.as_ref().unwrap().fields[&id].text(),
        "XYAlpha beta"
    );
    h.key(0xff53, Key::Right, SHIFT, None);
    let selection = h.app.configuration_ui.as_ref().unwrap().fields[&id].display_selection();
    with_language(seeddesk_locale::Language::German, || {
        h.app.appearance_changed();
        assert_eq!(
            sheet(&h.app).find("configuration:title").unwrap().label,
            "Profile und Einstellungen"
        );
        assert_eq!(
            h.app.configuration_ui.as_ref().unwrap().fields[&id].display_selection(),
            selection
        );
    });
    h.app.configuration_action(Action::DiscardAll);
    assert!(
        !h.app
            .configuration_ui
            .as_ref()
            .unwrap()
            .fields
            .contains_key(&id),
        "discarded editor removes its field cache immediately"
    );
    let mut h = Editor::loaded();
    h.click(&id);
    h.app.configuration.profiles.service_lost();
    h.app.configuration_sync();
    assert!(h.app.configuration_text_field_mut().is_none());
    let laid = sheet(&h.app);
    assert!(!laid.find(&id).unwrap().enabled());
    let before = h.app.configuration_ui.as_ref().unwrap().fields[&id]
        .text()
        .to_owned();
    h.key(0, Key::Character, Default::default(), Some("refused"));
    assert_eq!(
        h.app.configuration_ui.as_ref().unwrap().fields[&id].text(),
        before
    );
}

#[test]
fn chooser_owns_escape_and_its_delayed_file_keeps_the_original_draft_revision() {
    let _chooser = stand_in::answering(|_| None);
    let mut h = Editor::new();
    h.app
        .configuration
        .opened(NewKind::WireGuard, UUID.into(), None)
        .unwrap();
    h.app.configuration_sync();
    h.click(&draft("file"));
    assert!(h.app.configuration_asking());
    h.key(0xff1b, Key::Escape, Default::default(), None);
    assert!(h.app.configuration_open());
    assert!(h.app.configuration_text_field_mut().is_none());
    // An import or another authoritative edit replaced the target while the
    // external chooser was open. A stale answer must fail before file I/O.
    let revision = h.app.configuration.forms[UUID].revision;
    h.app.configuration_action(Action::WireGuard(
        UUID.into(),
        revision,
        WireGuardEdit::Name("Replaced".into()),
    ));
    assert!(stand_in::answer_waiting(Answer::Files {
        files: vec!["/never-read/stale.conf".into()],
        replace: vec![],
        filter: 0
    }));
    h.app.configuration_tick();
    assert!(!h.app.configuration_asking());
    assert!(h.app.configuration.error.is_some());
    let Form::WireGuard(form) = &h.app.configuration.forms[UUID].form else {
        panic!()
    };
    assert_eq!(form.draft().name, "Replaced");
    // Normal Tab and Shift+Tab return to the same control; Escape closes only
    // this sheet once no external question owns the keys.
    let old = h.app.configuration_ui.as_ref().unwrap().focused.clone();
    h.tab(false);
    h.tab(true);
    assert_eq!(h.app.configuration_ui.as_ref().unwrap().focused, old);
    h.key(0xff1b, Key::Escape, Default::default(), None);
    assert!(!h.app.configuration_open());
}

#[test]
fn secrets_are_masked_in_frames_and_absent_from_inventory_inspection_and_clipboard() {
    for cancel in [false, true] {
        let mut h = Editor::new();
        h.app
            .configuration
            .opened(NewKind::Wifi, UUID.into(), None)
            .unwrap();
        h.app.configuration_sync();
        h.replace(&draft("name"), "Private wifi");
        h.replace(&draft("ssid"), "private ssid");
        h.replace(&draft("secret"), "private passphrase");
        let id = draft("secret");
        let field = &h.app.configuration_ui.as_ref().unwrap().fields[&id];
        assert!(!field.display().contains("private"));
        assert!(field.inventory_value().is_none());
        let all = serde_json::to_string(&inventory_for(&h.app)).unwrap();
        assert!(!all.contains("private passphrase"));
        let at = point(h.reveal(&id));
        assert!(
            !serde_json::to_string(&crate::pages::network::inspect::payload(&h.app, at.0, at.1))
                .unwrap()
                .contains("private passphrase")
        );
        h.key(0x61, Key::Character, CTRL, None);
        h.input.clipboard.serial(1);
        h.input.clipboard.copy("sentinel".into());
        h.key(0x63, Key::Character, CTRL, None);
        assert_eq!(
            h.input.clipboard.held("text/plain").unwrap().as_ref(),
            b"sentinel"
        );
        h.paint(1);
        if cancel {
            h.app.configuration_action(Action::Cancel(UUID.into()));
        } else {
            h.app.configuration_action(Action::Submit(UUID.into()));
            let command = h.commands().remove(0);
            h.app.configuration_event(c::Event::Created {
                token: command.token(),
                result: Ok(identity()),
            });
        }
        assert!(
            h.app
                .configuration_ui
                .as_ref()
                .unwrap()
                .fields
                .get(&id)
                .is_none_or(|f| f.text().is_empty()),
            "terminal action clears focused UI secret immediately"
        );
        if !cancel {
            let review = format!(
                "draft:{UUID}:receipt:profile-row:{}",
                profile_key(&identity())
            );
            h.click(&review);
            assert!(
                matches!(h.commands().as_slice(), [Command::Load { profile, .. }] if profile == &identity()),
                "saved receipt reviews the exact profile without activating it"
            );
        }
    }
}

#[test]
fn publication_encoding_is_lossless_for_nm_namespaces_and_literal_tokens() {
    let raw = profile("field.ipv4.route.0.destination.caption");
    assert_eq!(
        compact_control_id(&raw).unwrap(),
        format!("profile::1.119|~s1|{UUID}:field.ipv4.route.0.destination.caption")
    );
    let mut unique = BTreeSet::new();
    let ids: Vec<_> = [
        "/org/freedesktop/NetworkManager/Settings/1",
        "/org/freedesktop/NetworkManager/Settings/01",
        "/org/freedesktop/NetworkManager/ActiveConnection/1",
        "/org/freedesktop/NetworkManager/Devices/1",
        "~s1",
        "~a1",
        "~d1",
        "~~s1",
        "/other/org/freedesktop/NetworkManager/Settings/1",
        "/other~s1",
    ]
    .map(|path| compact_control_id(&format!("profile-row::1.119|{path}|{UUID}")).unwrap())
    .into();
    for id in &ids {
        seeddesk_ui::inventory_identity::validate(id, &mut unique).unwrap();
    }
    assert!(ids[0].contains("|~s1|"));
    assert!(ids[4].contains("|~~s1|"));
}

#[test]
fn long_nm_routes_hotspot_devices_and_all_receipt_contexts_publish_valid_ids() {
    use crate::pages::network::{profile_state::Creation, profile_state::Progress};
    let profile = c::ProfileIdentity {
        owner: ":4294967295.4294967295".into(),
        path: "/org/freedesktop/NetworkManager/Settings/4294967295".into(),
        ..identity()
    };
    let device = "/org/freedesktop/NetworkManager/Devices/4294967295";
    let mut h = Editor::new();
    let mut current = profile_inventory(std::slice::from_ref(&profile));
    current.active.push(c::ActiveConnection {
        identity: c::ActiveIdentity {
            owner: profile.owner.clone(),
            path: "/org/freedesktop/NetworkManager/ActiveConnection/4294967295".into(),
            uuid: UUID.into(),
            profile_path: profile.path.clone(),
        },
        name: "Lab".into(),
        kind: "802-3-ethernet".into(),
        state: 2,
        devices: vec![device.into()],
    });
    h.app.configuration_event(c::Event::Inventory(Ok(current)));
    load_profile(&mut h, &profile);
    for family in [c::Family::V4, c::Family::V6] {
        h.app.configuration_action(Action::Edit(
            profile.clone(),
            h.app.configuration.profile_revision,
            c::Edit::AddRoute(family),
        ));
    }
    // A saved AP exposes controls that combine both profile and device paths.
    let editor = h
        .app
        .configuration
        .profiles
        .editors
        .get_mut(&profile)
        .unwrap();
    crate::pages::network::enterprise::replace(
        &mut editor.snapshot.settings,
        "802-11-wireless",
        seeddesk_app_services::dbus::Value::options([(
            "mode".into(),
            seeddesk_app_services::dbus::Value::Str("ap".into()),
        )]),
        false,
    );
    h.app.configuration.devices = vec![(device.into(), "wlan0".into())];
    h.app.configuration.start_confirmation = Some((profile.clone(), device.into()));
    h.app
        .configuration
        .opened(NewKind::Ethernet, UUID.into(), None)
        .unwrap();
    h.app.configuration.profiles.creations.insert(
        UUID.into(),
        Creation {
            uuid: UUID.into(),
            owner: profile.owner.clone(),
            progress: Progress::Succeeded,
            receipt: Some(profile.clone()),
            retry_requires_refresh: false,
        },
    );
    h.app.configuration_sync();
    let laid = sheet(&h.app);
    for raw in [
        format!(
            "confirmation:profile:{}:start-hotspot:{device}:confirmed",
            profile_key(&profile)
        ),
        format!(
            "profile:{}:field.ipv6.route.0.destination.caption",
            profile_key(&profile)
        ),
        format!("draft:{UUID}:receipt:profile-row:{}", profile_key(&profile)),
    ] {
        assert!(laid.find(&raw).is_some(), "missing generated control {raw}");
        assert!(published_control_id(h.app.configuration_ui.as_ref(), &raw).is_some());
    }
    assert!(
        compact_control_id(&format!(
            "draft:{UUID}:receipt:profile-row:{}",
            profile_key(&profile)
        ))
        .is_none(),
        "long compound receipt exercises overflow too"
    );
    validate_sheet_inventory(&mut h);
    h.paint(1);
}

#[test]
fn overflow_ids_preserve_exact_profile_actions_focus_and_selection_after_reorder() {
    let profile = c::ProfileIdentity {
        path: format!("/profiles/{}", "long_path_".repeat(24)),
        ..identity()
    };
    let mut other = profile.clone();
    other.path.push_str("other");
    let mut h = Editor::new();
    let profiles = [profile.clone(), other.clone()];
    h.app
        .configuration_event(c::Event::Inventory(Ok(profile_inventory(&profiles))));
    load_profile(&mut h, &profile);
    let id = format!("profile:{}:field.name", profile_key(&profile));
    let public = published_control_id(h.app.configuration_ui.as_ref(), &id).unwrap();
    assert!(public.starts_with("network-overflow:"));
    h.replace(&id, "Draft stays exact");
    h.key(0xff50, Key::Home, PLAIN, None);
    h.key(0xff53, Key::Right, SHIFT, None);
    let selected = h.app.configuration_ui.as_ref().unwrap().fields[&id].display_selection();
    let mut reordered = profile_inventory(&profiles);
    reordered.profiles.reverse();
    h.app
        .configuration_event(c::Event::Inventory(Ok(reordered)));
    h.app.configuration_sync();
    assert_eq!(
        published_control_id(h.app.configuration_ui.as_ref(), &id),
        Some(public.clone())
    );
    let panel = h.app.configuration_ui.as_ref().unwrap();
    assert_eq!(panel.focused.as_deref(), Some(id.as_str()));
    assert_eq!(panel.fields[&id].display_selection(), selected);
    assert_eq!(panel.fields[&id].text(), "Draft stays exact");
    let mut foreign = profile.clone();
    foreign.owner.push('0');
    let mut foreign_uuid = profile.clone();
    foreign_uuid.uuid = "75b699ae-0c8f-40bd-beb3-ab87d5784519".into();
    let variants = [profile.clone(), other.clone(), foreign, foreign_uuid];
    h.app
        .configuration_event(c::Event::Inventory(Ok(profile_inventory(&variants))));
    let ids: BTreeSet<_> = variants
        .iter()
        .map(|p| {
            published_control_id(
                h.app.configuration_ui.as_ref(),
                &action_id(&Action::Select(p.clone())),
            )
            .unwrap()
        })
        .collect();
    assert_eq!(ids.len(), variants.len());
    validate_sheet_inventory(&mut h);
    // A held Select keeps the full original path when rows change places.
    let row = action_id(&Action::Select(other.clone()));
    let at = point(h.reveal(&row));
    h.app.pressed(at.0, at.1);
    let mut reordered = profile_inventory(&variants);
    reordered.profiles.reverse();
    h.app
        .configuration_event(c::Event::Inventory(Ok(reordered)));
    let at = point(h.reveal(&row));
    h.app.released(at.0, at.1);
    assert!(
        matches!(h.commands().as_slice(), [Command::Load { profile: target, .. }] if target == &other)
    );
}

#[test]
fn missing_overflow_lookup_omits_value_without_allocating_during_observation() {
    let profile = c::ProfileIdentity {
        path: format!("/profiles/{}", "long_".repeat(40)),
        ..identity()
    };
    let mut h = Editor::new();
    h.app
        .configuration_event(c::Event::Inventory(Ok(profile_inventory(
            std::slice::from_ref(&profile),
        ))));
    load_profile(&mut h, &profile);
    let id = format!("profile:{}:field.name", profile_key(&profile));
    h.replace(&id, "Visible draft");
    let previous = published_control_id(h.app.configuration_ui.as_ref(), &id).unwrap();
    // Model a refused admission with the same unavailable immutable lookup.
    h.app.configuration_ui.as_mut().unwrap().overflow = Default::default();
    let payload = inventory_for(&h.app);
    let field = payload
        .nodes
        .iter()
        .find(|node| node.role == "text-field" && node.interaction.focused == Some(true))
        .unwrap();
    assert!(field.control_id.is_none() && field.value.is_none());
    assert!(payload
        .nodes
        .iter()
        .any(|node| node.control_id.as_deref() == Some("configuration:close")));
    let _ = Frame::render(1000, 680, 1, |canvas| h.app.draw(canvas));
    assert!(h
        .app
        .configuration_ui
        .as_ref()
        .unwrap()
        .overflow
        .get(&id)
        .is_none());
    h.app.configuration_sync();
    let next = published_control_id(h.app.configuration_ui.as_ref(), &id).unwrap();
    assert_ne!(
        next, previous,
        "a replacement registry never recycles an old opaque ID"
    );
    assert_eq!(
        h.app.configuration_ui.as_ref().unwrap().fields[&id].text(),
        "Visible draft"
    );
    validate_sheet_inventory(&mut h);
}

#[test]
fn minimum_window_large_text_and_both_scales_keep_controls_reachable_and_frames() {
    for size in [TextSize::STANDARD, TextSize::LARGEST] {
        for scale in [1, 2] {
            let mut h = Editor::loaded();
            let _appearance = AppearanceGuard::adopt(Snapshot {
                preferences: appearance::Preferences {
                    text_size: size,
                    ..Default::default()
                },
                ..Default::default()
            });
            h.app
                .resize(crate::page::PAGE_MINIMUM.0, crate::page::PAGE_MINIMUM.1);
            h.app.appearance_changed();
            h.app.close_configuration();
            let toolbar = layout::compute(&h.app).toolbar;
            assert!(toolbar.networking.area.right() <= toolbar.wireless.as_ref().unwrap().area.x);
            assert!(
                toolbar.wireless.as_ref().unwrap().area.right() <= toolbar.configure.x,
                "toolbar controls overlap at {size:?}"
            );
            h.paint(scale);
            let at = point(toolbar.configure);
            h.press(at);
            h.release(at);
            h.paint(scale);
            for id in [
                profile("field.ipv4.method=manual"),
                profile("save"),
                "proxy:reload".into(),
            ] {
                let area = h.reveal(&id);
                assert!(area.width > 0 && area.height > 0);
                let inventory = inventory_for(&h.app);
                assert!(
                    inventory.nodes.iter().any(|node| node.control_id
                        == published_control_id(h.app.configuration_ui.as_ref(), &id)),
                    "visible control {id} has no semantic inventory"
                );
                h.paint(scale);
            }
        }
    }
}

#[test]
fn what_scrolls_under_the_header_or_the_footer_is_not_text_to_copy() {
    use seeddesk_app_drawing::shown_text;
    let mut h = Editor::loaded();
    h.app
        .resize(crate::page::PAGE_MINIMUM.0, crate::page::PAGE_MINIMUM.1);
    let furthest = sheet(&h.app).extent.furthest();
    assert!(furthest > 0);
    // Wherever a scroll may stop, part of a row over an edge included.
    for offset in (0..furthest).step_by(7) {
        let extent = sheet(&h.app).extent;
        let panel = h.app.configuration_ui.as_mut().unwrap();
        panel.scroll.set(offset, extent);
        let laid = sheet(&h.app);
        let (width, height) = h.app.size();
        let (_, shown) = shown_text::recording(Vec::new(), (1, (width, height)), || {
            Frame::render(width, height, 1, |canvas| h.app.draw(canvas))
        });
        assert!(!shown.is_empty());
        for line in shown.lines() {
            let seen = line.bounds();
            let seen = Rect::new(seen.x, seen.y, seen.width, seen.height);
            let within = |area: Rect| seen.intersect(area) == seen;
            // Words in the header and the footer are its own, never a row's.
            let fixed = laid
                .items
                .iter()
                .any(|item| !item.scrolled && !item.area.intersect(seen).is_empty());
            assert!(
                within(laid.body) || within(laid.footer) || (fixed && within(laid.header)),
                "{} at {seen:?}, scrolled {offset}",
                line.text
            );
        }
    }
}

#[test]
fn failed_save_stays_in_the_footer_after_an_earlier_successful_reconnect() {
    let mut h = Editor::loaded();
    h.click(&profile("reconnect"));
    let activation = h.commands().remove(0);
    let active = c::ActiveIdentity {
        owner: identity().owner,
        path: "/org/freedesktop/NetworkManager/ActiveConnection/1".into(),
        uuid: UUID.into(),
        profile_path: identity().path,
    };
    h.app.configuration_event(c::Event::ActivationRequested {
        token: activation.token(),
        result: Ok(active.clone()),
    });
    let mut current = inventory();
    current.active.push(c::ActiveConnection {
        identity: active,
        name: "Lab".into(),
        kind: "802-3-ethernet".into(),
        state: 2,
        devices: vec!["/org/freedesktop/NetworkManager/Devices/1".into()],
    });
    h.app.configuration_event(c::Event::Inventory(Ok(current)));
    assert!(sheet(&h.app).footer_text.contains("Connected"));
    h.replace(&profile("field.name"), "Retained on refusal");
    h.click(&profile("save"));
    let save = h.commands().remove(0);
    h.app
        .configuration_event(save.failed(c::Failure::Permission));
    let text = sheet(&h.app).footer_text;
    assert!(
        text.contains("not allowed"),
        "older activation must not conceal new Save refusal: {text}"
    );
    let inventory = inventory_for(&h.app);
    let footer = inventory
        .nodes
        .iter()
        .find(|node| node.control_id.as_deref() == Some("configuration:status"))
        .expect("long status retains its control identity");
    assert!(footer.label.contains("not allowed"));
    assert!(
        matches!(&footer.value, Some(WidgetValue::Text { text: value, complete: true, .. }) if value == &text),
        "full painted failure survives the bounded inspection label"
    );
    assert_eq!(
        h.app.configuration.profiles.editor().unwrap().draft.name,
        "Retained on refusal"
    );
    h.paint(1);
}

#[test]
fn a_search_result_opens_the_part_of_the_sheet_it_names() {
    let mut h = Editor::new();
    for (setting, part) in [
        ("Proxy", "proxy:heading"),
        ("WireGuard", "new:wireguard"),
        ("Saved profiles", "profiles:heading"),
        ("Hotspot", "new:hotspot:"),
        ("VPN", "profiles:heading"),
        ("Static IP", "profiles:heading"),
        ("Profiles and settings", "profiles:heading"),
    ] {
        h.app.close_configuration();
        assert!(h.app.reveal_setting(setting), "{setting}");
        assert!(h.app.configuration_open(), "{setting}");
        let laid = sheet(&h.app);
        let item = laid
            .items
            .iter()
            .find(|item| item.id.starts_with(part))
            .or_else(|| laid.find("new:heading").filter(|_| setting == "Hotspot"))
            .unwrap_or_else(|| panic!("{part} is on the sheet"));
        assert_eq!(laid.visible(item), item.area, "{setting} is in view");
        let focused = h.app.configuration_ui.as_ref().unwrap().focused.as_deref();
        let focused = laid.find(focused.expect(setting)).unwrap();
        assert!(focused.enabled(), "{setting}");
        assert!(!laid.visible(focused).is_empty(), "{setting}");
    }
    // A setting on the page under the sheet takes the sheet away.
    assert!(h.app.reveal_setting("Wi-Fi"));
    assert!(!h.app.configuration_open());
    assert!(!h.app.reveal_setting("Wi-Fi"), "it already shows");
    assert!(h.app.reveal_setting("Airplane mode"));
    assert!(h.app.sheets.open.is_some());
    assert!(
        !h.app.reveal_setting("Proxy"),
        "a sheet already open over the page stays"
    );
}

#[test]
fn a_part_looked_for_before_the_profiles_were_read_stays_in_view_as_they_push_it_down() {
    let proxy_in_view = |app: &App| {
        let laid = sheet(app);
        let heading = laid.find("proxy:heading").unwrap();
        laid.visible(heading) == heading.area
    };
    let profiles: Vec<_> = (0..40)
        .map(|index| make_identity(":1.7", &format!("profile-{index}")))
        .collect();
    for taken_over in [false, true] {
        appearance::adopt(Snapshot::default());
        let mut app = App::for_test();
        app.resize(1000, 680);
        assert!(app.reveal_setting("Proxy"));
        assert!(proxy_in_view(&app));
        if taken_over {
            app.configuration_key(seeddesk_app_widgets::keys::Key::Tab, PLAIN, None);
        }
        app.configuration_event(c::Event::Inventory(Ok(profile_inventory(&profiles))));
        app.configuration_tick();
        assert_eq!(proxy_in_view(&app), !taken_over);
        // Only the first reading: the sheet is the person's from then on.
        app.configuration_key(seeddesk_app_widgets::keys::Key::Tab, PLAIN, None);
        assert!(app.configuration_ui.as_ref().unwrap().looked_for.is_none());
    }
}

/// What the sheet offers, by identity and whether it can be pressed.
fn offered(app: &App, id: &str) -> Option<bool> {
    sheet(app).find(id).map(Item::enabled)
}

#[test]
fn the_sheet_offers_no_control_that_can_do_nothing() {
    let mut h = Editor::loaded();
    for gone in ["drafts:keep-editing", "proxy:load"] {
        assert_eq!(offered(&h.app, gone), None, "{gone}");
    }
    let labels: Vec<_> = sheet(&h.app).items.into_iter().map(|i| i.label).collect();
    assert!(!labels
        .iter()
        .any(|label| label == "Keep editing" || label == "Load proxy preferences"));
    for drafts in ["drafts:save-all", "drafts:discard-all"] {
        let laid = sheet(&h.app);
        let item = laid.find(drafts).unwrap();
        assert!(!item.enabled());
        assert_eq!(item.reason(), Some("No unsaved changes."));
    }
    assert_eq!(offered(&h.app, "proxy:discard"), Some(false));
    h.replace(&profile("field.name"), "Renamed");
    for drafts in ["drafts:save-all", "drafts:discard-all"] {
        assert_eq!(offered(&h.app, drafts), Some(true), "{drafts}");
    }
    h.click("drafts:discard-all");
    assert_eq!(offered(&h.app, "drafts:discard-all"), Some(false));
}

#[test]
fn proxy_controls_follow_what_was_read_and_what_is_typed() {
    use crate::pages::network::proxy_preferences::{ProxyMode, ProxyWorker, Store};
    use seeddesk_app_storage::owned_work::RunWorkers;
    let directory = seeddesk_app_storage::test_support::Directory::new("network-proxy-sheet");
    let workers = RunWorkers::default();
    let mut h = Editor::new();
    h.app.configuration.proxy = ProxyWorker::with_store_and_workers(
        Store::at(directory.join("proxy.json")),
        workers.clone(),
    );
    // Before a first reading has worked, Reload is that reading.
    h.click("proxy:reload");
    assert_eq!(offered(&h.app, "proxy:reload"), Some(false), "it is busy");
    workers.clone().finish();
    assert!(h.app.configuration.poll());
    h.app.configuration_sync();
    assert!(h.app.configuration.proxy.model().is_some());
    assert!(h.app.configuration.proxy_error.is_none());
    assert_eq!(offered(&h.app, "proxy:reload"), Some(true));
    assert_eq!(offered(&h.app, "proxy:discard"), Some(false));
    h.app
        .configuration_action(Action::ProxyMode(ProxyMode::Direct));
    assert_eq!(offered(&h.app, "proxy:discard"), Some(true));
    assert_eq!(offered(&h.app, "drafts:save-all"), Some(true));
    h.click("proxy:discard");
    assert_eq!(offered(&h.app, "proxy:discard"), Some(false));
    assert_eq!(h.app.configuration.close_state(), CloseState::Clean);
    workers.finish();
}

#[test]
fn opening_a_new_profile_to_look_at_it_leaves_nothing_unsaved_and_cancel_takes_its_card_away() {
    use crate::pages::network::nm::hotspot::Capabilities;
    let capabilities = Capabilities {
        device: "/org/freedesktop/NetworkManager/Devices/1".into(),
        interface: "wlan0".into(),
        managed: true,
        available: true,
        radio_enabled: true,
        hardware_enabled: true,
        ap: Some(true),
        wpa2: Some(true),
        ..Default::default()
    };
    for kind in [
        NewKind::Ethernet,
        NewKind::Wifi,
        NewKind::WireGuard,
        NewKind::Hotspot {
            device: capabilities.device.clone(),
        },
    ] {
        let mut h = Editor::new();
        let hotspot = matches!(kind, NewKind::Hotspot { .. });
        h.app
            .configuration
            .opened(
                kind.clone(),
                UUID.into(),
                hotspot.then(|| (identity().owner, capabilities.clone())),
            )
            .unwrap();
        h.app.configuration_sync();
        assert_eq!(
            h.app.configuration.close_state(),
            CloseState::Clean,
            "{kind:?} was only opened"
        );
        assert_eq!(offered(&h.app, "drafts:save-all"), Some(false));
        h.replace(&draft("name"), "Typed");
        assert_eq!(h.app.configuration.close_state(), CloseState::Unsaved);
        h.click(&draft("cancel"));
        assert!(h.app.configuration.forms.is_empty(), "{kind:?}");
        assert!(!sheet(&h.app)
            .items
            .iter()
            .any(|item| item.id.starts_with("draft:")));
        assert_eq!(h.app.configuration.close_state(), CloseState::Clean);
    }
}

#[test]
fn a_card_whose_save_was_under_way_stays_for_the_answer_and_can_then_be_dismissed() {
    for saved in [true, false] {
        let mut h = Editor::new();
        h.app
            .configuration
            .opened(NewKind::Wifi, UUID.into(), None)
            .unwrap();
        h.app.configuration_sync();
        h.replace(&draft("name"), "Private wifi");
        h.replace(&draft("ssid"), "private ssid");
        h.replace(&draft("secret"), "private passphrase");
        h.click(&draft("save"));
        let command = h.commands().remove(0);
        h.click(&draft("cancel"));
        // Its answer decides what became of it, so the card waits with nothing to press.
        assert_eq!(offered(&h.app, &draft("cancel")), Some(false));
        assert_eq!(offered(&h.app, &draft("secret")), None);
        if !saved {
            h.app
                .configuration_event(command.failed(c::Failure::Permission));
            assert!(h.app.configuration.forms.is_empty());
            continue;
        }
        h.app.configuration_event(c::Event::Created {
            token: command.token(),
            result: Ok(identity()),
        });
        let words = &sheet(&h.app);
        assert!(words
            .find(&draft("message"))
            .unwrap()
            .label
            .contains("saved before cancellation"));
        assert_eq!(words.find(&draft("cancel")).unwrap().label, "Dismiss");
        h.click(&draft("cancel"));
        assert!(h.app.configuration.forms.is_empty());
    }
}

#[test]
fn secrets_can_be_looked_at_and_stay_out_of_everything_that_records_or_copies_them() {
    use seeddesk_app_drawing::shown_text;
    let mut h = Editor::new();
    h.app
        .configuration
        .opened(NewKind::WireGuard, UUID.into(), None)
        .unwrap();
    h.app.configuration_sync();
    for (id, secret) in [
        (draft("private-key"), "private-key-typed"),
        (draft("peer.0.preshared-key"), "preshared-key-typed"),
    ] {
        let show = format!("{id}.show");
        h.replace(&id, secret);
        let field = |h: &Editor| h.app.configuration_ui.as_ref().unwrap().fields[&id].display();
        assert!(!field(&h).contains("typed"));
        let closed = sheet(&h.app).find(&show).unwrap().area;
        h.click(&show);
        assert_eq!(field(&h), secret);
        let laid = sheet(&h.app);
        let button = laid.find(&show).unwrap();
        assert!(button.label.starts_with("Hide · "), "{}", button.label);
        assert_eq!(button.area, closed, "the button keeps its place");

        let (width, height) = h.app.size();
        let (_, shown) = shown_text::recording(Vec::new(), (1, (width, height)), || {
            Frame::render(width, height, 1, |canvas| h.app.draw(canvas))
        });
        assert!(!shown.is_empty());
        assert!(!shown.lines().iter().any(|line| line.text.contains("typed")));
        assert!(!serde_json::to_string(&inventory_for(&h.app))
            .unwrap()
            .contains("typed"));
        h.click(&id);
        h.key(0x61, Key::Character, CTRL, None);
        h.input.clipboard.serial(1);
        h.input.clipboard.copy("sentinel".into());
        h.key(0x63, Key::Character, CTRL, None);
        assert_eq!(
            h.input.clipboard.held("text/plain").unwrap().as_ref(),
            b"sentinel"
        );
        h.paint(1);
        // Leaving the page covers it again; what was typed stays.
        h.app.page_hidden();
        assert!(!field(&h).contains("typed"));
        assert_eq!(
            h.app.configuration_ui.as_ref().unwrap().fields[&id].text(),
            secret
        );
        h.click(&show);
        h.click(&show);
        assert!(!field(&h).contains("typed"), "pressed twice it is hidden");
    }
    // Another key read into the form is not the one the person chose to see.
    let key = draft("private-key");
    h.click(&format!("{key}.show"));
    let revision = h.app.configuration.forms[UUID].revision;
    h.app.configuration_action(Action::WireGuard(
        UUID.into(),
        revision,
        WireGuardEdit::PrivateKey(Secret("imported".into())),
    ));
    assert!(h.app.configuration_ui.as_ref().unwrap().fields[&key].is_secret());
}

#[test]
fn pointing_at_a_control_that_explains_itself_moves_nothing() {
    for width in [1000, crate::page::PAGE_MINIMUM.0] {
        let mut h = Editor::loaded();
        h.app.resize(width, 680);
        h.replace(&profile("field.ipv4.route-metric"), "not a number");
        h.app.configuration_pointer_left();
        let still = sheet(&h.app);
        let places: Vec<_> = still.items.iter().map(|item| item.area).collect();
        let mut explained = 0;
        for item in still.items.iter().filter(|item| item.reason().is_some()) {
            h.app.configuration_ui.as_mut().unwrap().hovered = Some(item.id.clone());
            let laid = sheet(&h.app);
            assert_eq!(laid.footer_text, item.reason().unwrap());
            assert_eq!(laid.body, still.body, "{}", item.id);
            assert!(laid.items.iter().map(|item| item.area).eq(places.clone()));
            explained += 1;
        }
        assert!(explained > 1);
    }
}

#[test]
fn deleting_a_saved_profile_asks_beside_its_button_and_starts_on_the_answer_that_keeps_it() {
    let delete = profile("delete");
    let confirm = format!("confirmation:{delete}");
    let cancel = "confirmation:drafts:keep-editing";
    let focused = |h: &Editor| h.app.configuration_ui.as_ref().unwrap().focused.clone();
    let mut h = Editor::loaded();
    h.click(&delete);
    assert!(h.commands().is_empty(), "nothing is deleted unasked");
    assert_eq!(focused(&h).as_deref(), Some(cancel));
    let laid = sheet(&h.app);
    let question = laid.find(CONFIRMATION).unwrap();
    assert!(question
        .label
        .starts_with("Delete “Lab” from this computer?"));
    for id in [CONFIRMATION, cancel, confirm.as_str()] {
        let item = laid.find(id).unwrap();
        assert_eq!(laid.visible(item), item.area, "{id} is in view");
    }
    assert_eq!(offered(&h.app, &delete), Some(false), "one such button");
    h.paint(1);

    // Enter keeps the profile, and so do Escape, another action and leaving the page.
    h.key(0xff0d, Key::Enter, PLAIN, None);
    assert_eq!(offered(&h.app, CONFIRMATION), None);
    assert_eq!(focused(&h), Some(delete.clone()));
    h.click(&delete);
    h.key(0xff1b, Key::Escape, PLAIN, None);
    assert!(h.app.configuration_open());
    assert_eq!(offered(&h.app, CONFIRMATION), None);
    h.click(&delete);
    h.replace(&profile("field.name"), "Renamed");
    assert_eq!(offered(&h.app, CONFIRMATION), None);
    h.click("drafts:discard-all");
    assert!(h.commands().is_empty());

    let mut h = Editor::loaded();
    h.click(&delete);
    h.app.page_hidden();
    assert_eq!(offered(&h.app, CONFIRMATION), None);
    // An answer to a question that is no longer asked deletes nothing.
    h.app.configuration_action(Action::Delete {
        profile: identity(),
        discard: false,
        confirmed: true,
    });
    assert!(h.commands().is_empty());
    assert!(h.app.configuration.error.is_some());

    h.click(&delete);
    h.click(&confirm);
    assert!(matches!(
        h.commands().as_slice(),
        [Command::Delete { snapshot, .. }] if snapshot.identity == identity()
    ));
    with_language(seeddesk_locale::Language::German, || {
        let mut h = Editor::loaded();
        h.app.appearance_changed();
        h.click(&profile("delete"));
        let laid = sheet(&h.app);
        assert!(laid
            .find(CONFIRMATION)
            .unwrap()
            .label
            .starts_with("„Lab“ von diesem Computer löschen?"));
        assert_eq!(
            h.app.configuration.close_name(),
            "den Netzwerkeinstellungen"
        );
    });
}
