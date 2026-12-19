use super::engine::{
    reference, Action, Bridge, Range, Reply, Target, Text, WindowSnapshot, ACCESSIBLE, CACHE, ROOT,
    STATE_CHECKABLE, STATE_CHECKED, STATE_DEFUNCT, STATE_EDITABLE, STATE_ENABLED, STATE_FOCUSABLE,
    STATE_FOCUSED, STATE_SENSITIVE, STATE_SHOWING, STATE_VISIBLE,
};
use super::serving::{enabled_in, serve_on, Bus, Following, Request, Session, Wake};
use super::wire::{Message, Value, MESSAGE_TYPE_METHOD_RETURN};
use super::{
    CharacterSelection, TextAnswer, TextChange, TextError, TextQuery, TextQueryKind, TextState,
    TextUpdate,
};
use serde_json::{json, Value as Json};
use std::collections::VecDeque;
use std::io;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc::{self, Receiver, SyncSender},
    Arc, Mutex,
};

const IFACE_ACTION: &str = "org.a11y.atspi.Action";
const IFACE_CACHE: &str = "org.a11y.atspi.Cache";
const IFACE_COMPONENT: &str = "org.a11y.atspi.Component";
const IFACE_EDITABLE: &str = "org.a11y.atspi.EditableText";
const IFACE_INTROSPECTABLE: &str = "org.freedesktop.DBus.Introspectable";
const IFACE_PROPS: &str = "org.freedesktop.DBus.Properties";
const IFACE_TEXT: &str = "org.a11y.atspi.Text";
const IFACE_VALUE: &str = "org.a11y.atspi.Value";

const CENTRE: (f64, f64) = (60.0, 35.0);

fn positioned(label: &str, role: &str, focused: bool, y_px: i32) -> Json {
    json!({"parent":null,"label":label,"role":role,
        "interaction":{"interactive":true,"enabled":true,"supports_press":true,"focused":focused,"checked":null,"selected":null,"expanded":null},
        "sources":[{"build_id":"fixture","file":"src/view.rs","line":1,"column":1,"purpose":"draw"}],
        "region":{"spans":[{"rectangle":{"x":10240,"y":y_px * 1024,"width":102400,"height":30720},"coverage":255}]}})
}

fn control(label: &str, role: &str, focused: bool) -> Json {
    positioned(label, role, focused, 20)
}

fn with_id(mut node: Json, id: &str) -> Json {
    node["control_id"] = json!(id);
    node
}

fn disabled(mut node: Json) -> Json {
    node["interaction"]["enabled"] = json!(false);
    node
}

fn window(nodes: Vec<Json>, focused: bool) -> WindowSnapshot {
    WindowSnapshot::new(
        0,
        "Example",
        focused,
        (640, 480),
        Some(&json!({"nodes_complete":true,"nodes":nodes})),
    )
}

fn semantic_window(title: &str, nodes: Vec<Json>) -> WindowSnapshot {
    WindowSnapshot::semantic(
        0,
        title,
        true,
        (640, 480),
        Some(&json!({"nodes_complete":true,"nodes":nodes})),
    )
}

fn popup_window(id: u32, label: &str, control_id: &str, sequence: u64) -> WindowSnapshot {
    let node = with_id(control(label, "button", false), control_id);
    let mut snapshot = WindowSnapshot::new(
        id,
        "Popup",
        false,
        (640, 480),
        Some(&json!({"nodes_complete":true,"nodes":[node]})),
    );
    snapshot.arrival(control_id, sequence);
    snapshot
}

fn text(text: &str, selection: Option<(usize, usize)>) -> Option<Text> {
    Some(Text {
        text: text.into(),
        complete: true,
        selection: selection
            .map(|(anchor, cursor)| super::engine::TextSelection { anchor, cursor }),
    })
}

fn text_state(
    revision: u64,
    characters: i32,
    caret: Option<i32>,
    selection: Option<CharacterSelection>,
    editable: bool,
) -> TextState {
    TextState {
        revision,
        characters,
        caret,
        selection,
        editable,
    }
}

fn insert_update(
    control_id: &str,
    before_revision: u64,
    revision: u64,
    offset: i32,
    text: &str,
) -> TextUpdate {
    TextUpdate {
        control_id: control_id.into(),
        before_revision,
        revision,
        changes: vec![TextChange::Insert {
            offset,
            text: text.into(),
        }],
    }
}

fn string_at_offset(revision: u64, offset: i32, granularity: u32, legacy: bool) -> TextQuery {
    TextQuery {
        revision,
        kind: TextQueryKind::StringAtOffset {
            offset,
            granularity,
            legacy,
        },
    }
}

fn call(path: &str, interface: &str, member: &str, body: Vec<Value>) -> Message {
    let mut call = Message::call(":1.7", path, interface, member, body);
    call.serial = 12;
    call.sender = Some(":1.8".into());
    call
}

fn call_with(original: &Message, body: Vec<Value>) -> Message {
    let mut call = original.clone();
    call.body = body;
    call
}

fn do_action(path: &str, index: i32) -> Message {
    call(path, IFACE_ACTION, "DoAction", vec![Value::I32(index)])
}

fn prop_set(path: &str, interface: &str, prop: &str, value: Value) -> Message {
    call(
        path,
        IFACE_PROPS,
        "Set",
        vec![
            Value::Str(interface.into()),
            Value::Str(prop.into()),
            Value::Variant(Box::new(value)),
        ],
    )
}

#[track_caller]
fn answer(bridge: &mut Bridge, call: Message) -> Message {
    let Reply::Message(reply) = bridge.handle(&call) else {
        panic!("unexpected operation");
    };
    reply
}

#[track_caller]
fn invoke(
    bridge: &mut Bridge,
    path: &str,
    interface: &str,
    member: &str,
    body: Vec<Value>,
) -> Message {
    answer(bridge, call(path, interface, member, body))
}

#[track_caller]
fn prop_get(bridge: &mut Bridge, path: &str, interface: &str, prop: &str) -> Message {
    invoke(
        bridge,
        path,
        IFACE_PROPS,
        "Get",
        vec![Value::Str(interface.into()), Value::Str(prop.into())],
    )
}

#[track_caller]
fn expect_action(bridge: &mut Bridge, message: &Message) -> (Target, Action) {
    let Reply::Action(target, action) = bridge.handle(message) else {
        panic!("expected action reply");
    };
    (target, action)
}

#[track_caller]
fn children(bridge: &mut Bridge, path: &str) -> Vec<String> {
    let reply = invoke(bridge, path, ACCESSIBLE, "GetChildren", vec![]);
    reply.body[0]
        .as_items()
        .unwrap()
        .iter()
        .map(|v| v.as_items().unwrap()[1].as_str().unwrap().to_owned())
        .collect()
}

#[track_caller]
fn frame_children(bridge: &mut Bridge) -> (String, Vec<String>) {
    let frame = children(bridge, ROOT).remove(0);
    let nodes = children(bridge, &frame);
    (frame, nodes)
}

#[track_caller]
fn leaf(bridge: &mut Bridge) -> String {
    frame_children(bridge).1.remove(0)
}

#[track_caller]
fn bridge_with(snapshots: &[WindowSnapshot]) -> (Bridge, String) {
    let mut bridge = Bridge::new(":1.7", "fixture");
    bridge.update(snapshots);
    let path = leaf(&mut bridge);
    (bridge, path)
}

#[track_caller]
fn interfaces(bridge: &mut Bridge, path: &str) -> Vec<String> {
    invoke(bridge, path, ACCESSIBLE, "GetInterfaces", vec![]).body[0]
        .as_items()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

#[track_caller]
fn state_words(bridge: &mut Bridge, path: &str) -> [u32; 2] {
    let reply = invoke(bridge, path, ACCESSIBLE, "GetState", vec![]);
    let items = reply.body[0].as_items().unwrap();
    [
        items[0].as_u64().unwrap() as u32,
        items[1].as_u64().unwrap() as u32,
    ]
}

fn has_state(words: [u32; 2], state: u32) -> bool {
    words[state as usize / 32] & (1 << (state % 32)) != 0
}

#[track_caller]
fn assert_edit_states(
    bridge: &mut Bridge,
    path: &str,
    enabled: Option<bool>,
    editable: bool,
    context: &str,
) {
    let bits = state_words(bridge, path);
    if let Some(expected) = enabled {
        assert_eq!(has_state(bits, STATE_ENABLED), expected, "{context}");
    }
    assert_eq!(has_state(bits, STATE_EDITABLE), editable, "{context}");
    assert!(!has_state(bits, STATE_DEFUNCT), "{context}");
}

#[track_caller]
fn assert_no_tree_churn(events: &[Message]) {
    assert!(events.iter().all(|event| !matches!(
        event.member.as_deref(),
        Some("AddAccessible" | "RemoveAccessible")
    )));
}

fn is_state_changed(event: &Message, state: &str) -> bool {
    event.member.as_deref() == Some("StateChanged")
        && event.body.first().and_then(Value::as_str) == Some(state)
}

fn is_showing(event: &Message) -> bool {
    event.member.as_deref() == Some("StateChanged")
        && event.body.first() == Some(&Value::Str("showing".into()))
}

#[track_caller]
fn has_add_before(events: &[Message], index: usize, path: &str) -> bool {
    events[..index].iter().any(|e| {
        e.member.as_deref() == Some("AddAccessible")
            && e.body[0].as_items().unwrap()[0].as_items().unwrap()[1].as_str() == Some(path)
    })
}

#[track_caller]
fn owner_window(count: i32) -> WindowSnapshot {
    let mut window = semantic_window(
        "Document",
        vec![with_id(
            control("Document", "text-field", true),
            "document-7",
        )],
    );
    assert!(window.owner_text("document-7", text_state(1, count, Some(0), None, true)));
    window
}

#[test]
fn registry_tree_roles_states_cache_and_values_use_standard_wire_types() {
    let mut node = control("Remember", "checkbox", true);
    node["interaction"]["checked"] = json!(true);
    let (mut bridge, path) = bridge_with(&[window(vec![node], true)]);
    let role = invoke(&mut bridge, &path, ACCESSIBLE, "GetRole", vec![]);
    assert_eq!(role.body, [Value::U32(7)]);
    let state = invoke(&mut bridge, &path, ACCESSIBLE, "GetState", vec![]);
    assert_eq!(state.body[0].signature(), "au");
    let words = state.body[0].as_items().unwrap();
    let bits = [
        words[0].as_u64().unwrap() as u32,
        words[1].as_u64().unwrap() as u32,
    ];
    for bit in [
        STATE_CHECKED,
        STATE_ENABLED,
        STATE_FOCUSABLE,
        STATE_FOCUSED,
        STATE_SENSITIVE,
        STATE_SHOWING,
        STATE_VISIBLE,
        STATE_CHECKABLE,
    ] {
        assert!(has_state(bits, bit), "missing state bit {bit}");
    }
    for absent in [STATE_DEFUNCT, STATE_EDITABLE] {
        assert!(!has_state(bits, absent), "unexpected state bit {absent}");
    }
    let cache = invoke(&mut bridge, CACHE, IFACE_CACHE, "GetItems", vec![]);
    assert_eq!(cache.body[0].signature(), "a((so)(so)(so)iiassusau)");
    assert_eq!(cache.body[0].as_items().unwrap().len(), 3);
    assert_eq!(cache.reply_serial, Some(12));
    assert_eq!(cache.destination.as_deref(), Some(":1.8"));
}

#[test]
fn a_control_with_no_painted_coverage_is_neither_showing_nor_visible() {
    let mut node = control("Offscreen", "button", false);
    node["region"]["spans"][0]["coverage"] = json!(0);
    let (mut bridge, path) = bridge_with(&[window(vec![node], true)]);
    let bits = state_words(&mut bridge, &path);
    assert!(!has_state(bits, STATE_SHOWING) && !has_state(bits, STATE_VISIBLE));
    let (target, _) = expect_action(&mut bridge, &do_action(&path, 0));
    assert_eq!(target.point(), None);
}

#[test]
fn unicode_text_uses_character_offsets_and_selections_are_operations() {
    let mut snapshot = window(vec![control("Search", "text-field", true)], true);
    // "é文" is five bytes: the selection's cursor stands after the second
    // character.
    snapshot.attach_text_field(CENTRE, text("é文 hello", Some((0, 5))), false);
    let (mut bridge, path) = bridge_with(&[snapshot]);
    let caret = prop_get(&mut bridge, &path, IFACE_TEXT, "CaretOffset");
    assert_eq!(caret.body, [Value::Variant(Box::new(Value::I32(2)))]);
    let reply = invoke(
        &mut bridge,
        &path,
        IFACE_TEXT,
        "GetText",
        vec![Value::I32(0), Value::I32(2)],
    );
    assert_eq!(reply.body, [Value::Str("é文".into())]);
    let (target, action) = expect_action(
        &mut bridge,
        &call(
            &path,
            IFACE_TEXT,
            "SetSelection",
            vec![Value::I32(0), Value::I32(1), Value::I32(2)],
        ),
    );
    assert_eq!(action, Action::Selection(1, 2));
    assert_eq!(target.window, 0);
    let invalid = invoke(
        &mut bridge,
        &path,
        IFACE_TEXT,
        "GetText",
        vec![Value::I32(-2), Value::I32(50)],
    );
    assert!(invalid.error_name.is_some());
}

#[test]
fn passwords_and_incomplete_text_never_advertise_or_export_text() {
    for role in ["password-field", "text-field"] {
        let mut node = control("Password", role, true);
        node["value"] = json!({"kind":"text","text":"never export me","complete":role == "password-field","selection":null});
        let (mut bridge, path) = bridge_with(&[window(vec![node], true)]);
        assert!(!interfaces(&mut bridge, &path)
            .iter()
            .any(|i| i == IFACE_TEXT));
        let reply = invoke(
            &mut bridge,
            &path,
            IFACE_TEXT,
            "GetText",
            vec![Value::I32(0), Value::I32(-1)],
        );
        assert!(reply.error_name.is_some());
        assert!(!format!("{reply:?}").contains("never export me"));
        let cache = invoke(&mut bridge, CACHE, IFACE_CACHE, "GetItems", vec![]);
        assert!(!format!("{cache:?}").contains("never export me"));
    }
}

#[test]
fn every_other_kind_of_provider_value_is_read_past_rather_than_refused() {
    let mut scope = control("Panel", "panel", false);
    scope["value"] = json!({"kind":"scope","complete":true,"modal":null,"work":null});
    let mut location = control("Folder", "text-field", false);
    location["value"] =
        json!({"kind":"location","address":"/home","complete":true,"state":"ready"});
    let mut bridge = Bridge::new(":1.7", "fixture");
    bridge.update(&[window(vec![scope, location], true)]);
    let (_, nodes) = frame_children(&mut bridge);
    assert_eq!(nodes.len(), 2);
    for path in nodes {
        assert!(!interfaces(&mut bridge, &path)
            .iter()
            .any(|i| i == IFACE_TEXT));
    }
}

#[test]
fn focus_and_checkbox_changes_emit_typed_events_without_replacing_objects() {
    let mut node = control("Remember", "checkbox", false);
    node["interaction"]["checked"] = json!(false);
    let (mut bridge, path) = bridge_with(&[window(vec![node.clone()], false)]);
    node["interaction"]["checked"] = json!(true);
    node["interaction"]["focused"] = json!(true);
    let events = bridge.update(&[window(vec![node.clone()], true)]);
    assert_eq!(leaf(&mut bridge), path);
    for state in ["checked", "focused"] {
        let event = events
            .iter()
            .find(|e| e.path.as_deref() == Some(&path) && is_state_changed(e, state))
            .unwrap();
        assert_eq!(
            event.body.iter().map(Value::signature).collect::<String>(),
            "siiva{sv}"
        );
        assert_eq!(event.body[1], Value::I32(1));
    }
    let unfocused = bridge.update(&[window(vec![node], false)]);
    assert!(unfocused.iter().any(|e| {
        e.path.as_deref() == Some(&path)
            && is_state_changed(e, "focused")
            && e.body[1] == Value::I32(0)
    }));
}

#[test]
fn stale_objects_are_defunct_and_paths_are_never_reused() {
    let first = window(vec![control("Delete old item", "button", false)], true);
    let (mut bridge, old) = bridge_with(std::slice::from_ref(&first));
    let request = do_action(&old, 0);
    let (target, action) = expect_action(&mut bridge, &request);
    assert!(first.confirms(&target, &action));
    let second = window(vec![control("Delete new item", "button", false)], true);
    let events = bridge.update(std::slice::from_ref(&second));
    assert!(!second.confirms(&target, &action));
    assert!(events
        .iter()
        .any(|event| event.member.as_deref() == Some("RemoveAccessible")));
    assert!(answer(&mut bridge, request).error_name.is_some());
    bridge.update(&[first]);
    assert_ne!(leaf(&mut bridge), old);
}

#[test]
fn disabled_and_covered_controls_refuse_operations() {
    for property in ["enabled", "supports_press"] {
        let mut node = control("Delete", "button", false);
        node["interaction"][property] = json!(false);
        let (mut bridge, path) = bridge_with(&[window(vec![node], true)]);
        assert_eq!(
            answer(&mut bridge, do_action(&path, 0)).body,
            [Value::Bool(false)]
        );
    }
}

#[test]
fn unavailable_invalid_and_truncated_inventories_stay_explicit() {
    let missing = WindowSnapshot::new(0, "Example", false, (10, 10), None::<&Json>);
    let mut bad = control("Bad parent", "button", false);
    bad["parent"] = json!(0);
    let invalid = window(vec![bad], true);
    let too_many = window(
        (0..=super::engine::MAX_NODES)
            .map(|index| control(&format!("Row {index}"), "button", false))
            .collect(),
        true,
    );
    for snapshot in [missing, invalid, too_many] {
        let mut bridge = Bridge::new(":1.7", "fixture");
        bridge.update(&[snapshot]);
        let (frame, nodes) = frame_children(&mut bridge);
        assert!(nodes.is_empty());
        let attrs = invoke(&mut bridge, &frame, ACCESSIBLE, "GetAttributes", vec![]);
        assert_eq!(
            attrs.body[0].as_pairs(),
            [("seeddesk:complete".into(), "false".into())]
        );
    }
}

/// A heading that names its level is a heading to a screen reader, which is
/// told the level to announce and move by; a plain heading names none, and
/// a role only looking like a level is no heading.
#[test]
fn a_heading_reports_the_level_its_role_names() {
    for (input, expected_id, level) in [
        ("heading-1", 83, Some("1")),
        ("heading-2", 83, Some("2")),
        ("heading-3", 83, Some("3")),
        ("heading-6", 83, Some("6")),
        ("heading", 83, None),
        ("heading-0", 67, None),
        ("heading-7", 67, None),
        ("heading-x", 67, None),
    ] {
        let (mut bridge, path) =
            bridge_with(&[window(vec![control("Pointer", input, false)], true)]);
        let role_id = invoke(&mut bridge, &path, ACCESSIBLE, "GetRole", vec![]);
        assert_eq!(role_id.body, [Value::U32(expected_id)], "role {input}");
        let attrs = invoke(&mut bridge, &path, ACCESSIBLE, "GetAttributes", vec![]);
        let reported = attrs.body[0]
            .as_pairs()
            .into_iter()
            .find(|(key, _)| key == "level")
            .map(|(_, value)| value);
        assert_eq!(reported.as_deref(), level, "role {input}");
    }
}

#[test]
fn surface_geometry_never_invents_global_wayland_coordinates() {
    let (mut bridge, path) = bridge_with(&[window(vec![control("Button", "button", false)], true)]);
    let reply = invoke(
        &mut bridge,
        &path,
        IFACE_COMPONENT,
        "GetExtents",
        vec![Value::U32(1)],
    );
    assert_eq!(
        reply.body,
        [Value::Struct(vec![
            Value::I32(10),
            Value::I32(20),
            Value::I32(100),
            Value::I32(30)
        ])]
    );
    let global = invoke(
        &mut bridge,
        &path,
        IFACE_COMPONENT,
        "GetExtents",
        vec![Value::U32(0)],
    );
    assert!(global.error_name.is_some());
}

#[test]
fn numeric_values_are_typed_bounded_and_never_parsed_from_labels() {
    let mut snapshot = window(vec![control("Playhead", "slider", false)], true);
    snapshot.attach_range(
        CENTRE,
        Range {
            current: 0.25,
            minimum: 0.0,
            maximum: 1.0,
            increment: 0.01,
            writable: true,
        },
    );
    let (mut bridge, path) = bridge_with(std::slice::from_ref(&snapshot));
    let property = prop_get(&mut bridge, &path, IFACE_VALUE, "CurrentValue");
    assert_eq!(
        property.body,
        [Value::Variant(Box::new(Value::Double(0.25)))]
    );
    let (target, action) = expect_action(
        &mut bridge,
        &prop_set(&path, IFACE_VALUE, "CurrentValue", Value::Double(0.8)),
    );
    assert_eq!(action, Action::Value(0.8));
    assert!(snapshot.confirms(&target, &action));
    for value in [f64::NAN, f64::INFINITY, -0.1, 1.1] {
        let bad = prop_set(&path, IFACE_VALUE, "CurrentValue", Value::Double(value));
        assert!(answer(&mut bridge, bad).error_name.is_some());
    }
}

#[test]
fn caret_changes_emit_no_text_replacement_and_secrets_keep_provider_identity() {
    let node = control("Search", "field", true);
    let mut first = window(vec![node.clone()], true);
    first.attach_text_field(CENTRE, text("é文", Some((5, 5))), false);
    let (mut bridge, path) = bridge_with(&[first]);
    let mut next = window(vec![node.clone()], true);
    next.attach_text_field(CENTRE, text("é文", Some((0, 0))), false);
    let events = bridge.update(&[next]);
    assert!(!events
        .iter()
        .any(|e| e.member.as_deref() == Some("TextChanged")));
    assert!(events
        .iter()
        .any(|e| e.member.as_deref() == Some("TextCaretMoved")));
    let mut next = window(vec![node], true);
    next.attach_text_field(CENTRE, None, true);
    bridge.update(&[next]);
    assert_eq!(leaf(&mut bridge), path);
    assert_eq!(
        invoke(&mut bridge, &path, ACCESSIBLE, "GetRole", vec![]).body,
        [Value::U32(40)]
    );
    assert!(invoke(
        &mut bridge,
        &path,
        IFACE_TEXT,
        "GetText",
        vec![Value::I32(0), Value::I32(-1)],
    )
    .error_name
    .is_some());
}

#[test]
fn editable_interface_is_backed_by_an_actual_public_text_field() {
    let mut snapshot = window(vec![control("Search", "text-field", true)], true);
    snapshot.attach_text_field(CENTRE, text("é文", Some((5, 5))), false);
    let (mut bridge, path) = bridge_with(&[snapshot]);
    let introspection = invoke(
        &mut bridge,
        &path,
        IFACE_INTROSPECTABLE,
        "Introspect",
        vec![],
    );
    let xml = introspection.body[0].as_str().unwrap();
    assert!(xml.contains(IFACE_EDITABLE));
    assert!(!xml.contains(IFACE_VALUE));
    let insert = call(
        &path,
        IFACE_EDITABLE,
        "InsertText",
        vec![Value::I32(1), Value::Str("文x".into()), Value::I32(3)],
    );
    assert!(
        matches!(bridge.handle(&insert), Reply::Action(_, Action::Insert(1, text)) if text == "文")
    );
    let split = call(
        &path,
        IFACE_EDITABLE,
        "InsertText",
        vec![Value::I32(1), Value::Str("文".into()), Value::I32(1)],
    );
    assert!(answer(&mut bridge, split).error_name.is_some());
}

#[test]
fn geometry_and_names_update_a_stable_identified_control_but_refuse_old_actions() {
    let mut node = with_id(control("Remember", "checkbox", false), "remember");
    let (mut bridge, path) = bridge_with(&[window(vec![node.clone()], true)]);
    let (target, action) = expect_action(&mut bridge, &do_action(&path, 0));
    node["label"] = json!("Remember me");
    node["region"]["spans"][0]["rectangle"]["y"] = json!(40960);
    let next = window(vec![node], true);
    assert!(!next.confirms(&target, &action));
    let events = bridge.update(&[next]);
    assert_eq!(leaf(&mut bridge), path);
    assert!(events
        .iter()
        .any(|e| e.member.as_deref() == Some("PropertyChange")));
}

/// A deterministic accessibility bus: a registry callback is delivered
/// before the Embed return. No threads, sleeps, wall clock or host service
/// participate in this fixture.
#[test]
fn registration_answers_registry_callbacks_and_dispatches_then_confirms_actions() {
    struct Registry<'a> {
        stop: &'a AtomicBool,
        incoming: VecDeque<Message>,
        actions: Receiver<Request>,
        replies: SyncSender<Message>,
        snapshot: WindowSnapshot,
        serial: u32,
        embed: Option<u32>,
        callback_answered: bool,
        action_answered: bool,
    }
    impl Bus for Registry<'_> {
        fn unique_name(&self) -> &str {
            ":1.7"
        }
        fn send(&mut self, message: Message) -> io::Result<u32> {
            self.serial += 1;
            if self.embed.is_none() {
                assert_eq!(message.addressed(), ("org.a11y.atspi.Socket", "Embed"));
                self.embed = Some(self.serial);
                self.incoming
                    .push_back(call(CACHE, IFACE_CACHE, "GetItems", vec![]));
                let mut returned = Message::reply_to(&message);
                returned.reply_serial = Some(self.serial);
                returned.body = vec![reference(":1.0", ROOT)];
                self.incoming.push_back(returned);
                self.incoming
                    .push_back(do_action("/org/a11y/atspi/accessible/node_1", 0));
            } else if message.kind == MESSAGE_TYPE_METHOD_RETURN {
                if message
                    .body
                    .first()
                    .is_some_and(|value| value.signature() == "a((so)(so)(so)iiassusau)")
                {
                    self.callback_answered = true;
                }
                if message.body == [Value::Bool(true)] {
                    self.action_answered = true;
                }
            }
            Ok(self.serial)
        }
        fn wait_for_message(&mut self, _wait: std::time::Duration) -> io::Result<Option<Message>> {
            if let Some(message) = self.incoming.pop_front() {
                return Ok(Some(message));
            }
            if let Ok(request) = self.actions.try_recv() {
                assert!(self.snapshot.confirms(&request.target, &request.action));
                let mut reply = Message::reply_to(&request.call);
                reply.body = vec![Value::Bool(true)];
                self.replies.try_send(reply).unwrap();
                return Ok(None);
            }
            assert!(self.callback_answered && self.action_answered);
            self.stop.store(true, Ordering::Relaxed);
            Ok(None)
        }
    }
    let snapshot = window(vec![control("Press me", "button", false)], true);
    let published = Mutex::new((1, vec![snapshot.clone()]));
    let stop = AtomicBool::new(false);
    let (send_actions, actions) = mpsc::sync_channel(32);
    let (replies, receive_replies) = mpsc::sync_channel(32);
    let woken = Arc::new(AtomicUsize::new(0));
    let wake: Wake = {
        let woken = woken.clone();
        Arc::new(move || {
            woken.fetch_add(1, Ordering::Relaxed);
        })
    };
    let mut registry = Registry {
        stop: &stop,
        incoming: VecDeque::new(),
        actions,
        replies,
        snapshot,
        serial: 0,
        embed: None,
        callback_answered: false,
        action_answered: false,
    };
    serve_on(
        "fixture",
        &published,
        &send_actions,
        &receive_replies,
        &stop,
        &mut registry,
        Some(&wake),
        None,
    )
    .unwrap();
    assert!(registry.callback_answered && registry.action_answered);
    assert_eq!(
        woken.load(Ordering::Relaxed),
        1,
        "the waiting operation woke the UI loop once"
    );
}

/// Describing a window queries every control (cost File Explorer a third of a second before each
/// frame). Skip description while screen-reader access is not requested, then describe every window
/// afresh on the first refresh.
#[test]
fn windows_are_described_only_while_the_session_wants_screen_reader_access() {
    let session = Session::detached();
    let shown = [(0, "Example", true, (640, 480))];
    assert!(
        !session.needs_update(&shown, true),
        "nobody asked for access, so nothing is described"
    );
    session.set_wanted(true);
    assert!(session.wanted());
    assert!(
        session.needs_update(&shown, false),
        "a refresh passed over while nobody asked is made up once somebody does"
    );
    session.update(vec![window(
        vec![control("Press me", "button", false)],
        true,
    )]);
    assert!(
        !session.needs_update(&shown, false),
        "a described window with nothing due is not described again"
    );
    assert!(session.needs_update(&shown, true));
    session.set_wanted(false);
    assert!(
        !session.needs_update(&shown, true),
        "access no longer wanted describes nothing more"
    );
}

/// `org.a11y.Status` answers each property as a variant holding a boolean.
#[test]
fn only_a_true_status_property_asks_for_access() {
    assert!(enabled_in(&[Value::Variant(Box::new(Value::Bool(true)))]));
    assert!(!enabled_in(&[Value::Variant(Box::new(Value::Bool(false)))]));
    assert!(!enabled_in(&[Value::Variant(Box::new(Value::Str(
        "true".into()
    )))]));
    assert!(!enabled_in(&[]));
}

/// Both changes wake the UI, including an idle window which must retire its
/// owner journals when access ends.
#[test]
fn access_wanted_again_wakes_the_window_once() {
    let wanted = AtomicBool::new(false);
    let mut following = Following {
        wanted: &wanted,
        next: crate::clock::behaviour(),
    };
    assert!(!following.heard(false, None));
    assert!(following.heard(true, None), "wanted: wake the window");
    assert!(wanted.load(Ordering::Relaxed));
    assert!(!following.heard(true, None), "still wanted: nothing new");
    assert!(
        following.heard(false, None),
        "disabled: retire idle journals"
    );
    assert!(!wanted.load(Ordering::Relaxed), "no longer wanted");
    assert!(following.heard(true, None), "wanted again: wake it again");
}

#[test]
fn a_bus_address_names_its_local_socket() {
    assert_eq!(
        super::socket_of("unix:path=/run/user/1000/bus,guid=abc").as_deref(),
        Some(std::path::Path::new("/run/user/1000/bus"))
    );
    assert_eq!(
        super::socket_of("tcp:host=localhost;unix:path=/tmp/a11y").as_deref(),
        Some(std::path::Path::new("/tmp/a11y"))
    );
    assert_eq!(super::socket_of("unix:abstract=/tmp/x"), None);
}

#[test]
fn legacy_boundary_enums_and_modern_granularities_share_the_correct_start_rules() {
    for (content, offset, sentence, line, start) in [
        (
            "First. Second.\nThird.",
            2,
            "First. ",
            "First. Second.\n",
            0,
        ),
        (
            "é文 First. Second.\nThird.",
            4,
            "é文 First. ",
            "é文 First. Second.\n",
            0,
        ),
        ("", 0, "", "", 0),
        ("First. Second.\nThird.", 21, "", "", 21),
        ("é文 First. Second.\nThird.", 24, "", "", 24),
    ] {
        let mut snapshot = window(vec![control("Text", "text-field", true)], true);
        snapshot.attach_text_field(CENTRE, text(content, Some((0, 0))), false);
        let (mut bridge, path) = bridge_with(&[snapshot]);
        for (member, granularity, expected) in [
            ("GetTextAtOffset", 3, sentence),
            ("GetTextAtOffset", 4, sentence.trim_end()),
            ("GetStringAtOffset", 2, sentence),
            ("GetTextAtOffset", 5, line),
            ("GetTextAtOffset", 6, line.trim_end_matches(['\r', '\n'])),
            ("GetStringAtOffset", 3, line),
        ] {
            let reply = invoke(
                &mut bridge,
                &path,
                IFACE_TEXT,
                member,
                vec![Value::I32(offset), Value::U32(granularity)],
            );
            assert_eq!(
                reply.body,
                [
                    Value::Str(expected.into()),
                    Value::I32(start),
                    Value::I32(start + expected.chars().count() as i32),
                ],
                "{content:?} at {offset}, {member} {granularity}"
            );
        }
    }
}

#[test]
fn current_owner_queries_reach_whole_unicode_content_without_a_snapshot_copy() {
    let content = format!("{}é文🙂", "x".repeat(300_000));
    let (mut bridge, path) = bridge_with(&[owner_window(300_003)]);
    let request = call(
        &path,
        IFACE_TEXT,
        "GetText",
        vec![Value::I32(300_000), Value::I32(-1)],
    );
    let Reply::Query(target, query) = bridge.handle(&request) else {
        panic!("owner query was not queued");
    };
    assert_eq!(target.control_id.as_deref(), Some("document-7"));
    assert_eq!(
        query.kind,
        TextQueryKind::Range {
            start: 300_000,
            end: 300_003
        }
    );
    assert_eq!(
        query.answer(1, &content),
        Ok(TextAnswer::Text("é文🙂".into()))
    );
    assert_eq!(query.answer(2, &content), Err(TextError::Stale));
    let full = TextQuery {
        revision: 1,
        kind: TextQueryKind::Range { start: 0, end: -1 },
    };
    assert_eq!(full.answer(1, &content), Ok(TextAnswer::Text(content)));
    let invalid = answer(
        &mut bridge,
        call_with(&request, vec![Value::I32(-1), Value::I32(1)]),
    );
    assert_eq!(
        invalid.error_name.as_deref(),
        Some("org.freedesktop.DBus.Error.InvalidArgs")
    );
}

#[test]
fn owner_deltas_emit_only_changed_text_and_keep_identity_during_caret_updates() {
    let initial = owner_window(300_000);
    let (mut bridge, path) = bridge_with(std::slice::from_ref(&initial));
    let mut next = initial.clone();
    assert!(next.owner_text(
        "document-7",
        text_state(
            2,
            300_001,
            Some(300_001),
            Some(CharacterSelection {
                anchor: 300_000,
                cursor: 300_001,
            }),
            true,
        )
    ));
    next.text_update(insert_update("document-7", 1, 2, 300_000, "文"));
    let events = bridge.update(&[next.clone()]);
    let edits: Vec<_> = events
        .iter()
        .filter(|event| event.member.as_deref() == Some("TextChanged"))
        .collect();
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].path.as_deref(), Some(path.as_str()));
    assert_eq!(edits[0].body[0], Value::Str("insert".into()));
    assert_eq!(edits[0].body[1], Value::I32(300_000));
    assert_eq!(
        edits[0].body[3],
        Value::Variant(Box::new(Value::Str("文".into())))
    );
    assert_eq!(leaf(&mut bridge), path);
    next.clear_owner_text();
    assert!(next.owner_text("document-7", text_state(2, 300_001, Some(0), None, true)));
    let events = bridge.update(&[next]);
    assert_no_tree_churn(&events);
    assert!(!events
        .iter()
        .any(|event| event.member.as_deref() == Some("TextChanged")));
    assert!(events
        .iter()
        .any(|event| event.member.as_deref() == Some("TextCaretMoved")));
}

#[test]
fn owner_delta_batch_preserves_every_intermediate_revision_and_edit_order() {
    let initial = owner_window(2);
    let (mut bridge, path) = bridge_with(std::slice::from_ref(&initial));
    let mut next = initial;
    next.owner_text("document-7", text_state(3, 4, Some(4), None, true));
    for (before_revision, text) in [(1, "文"), (2, "🙂")] {
        next.text_update(insert_update(
            "document-7",
            before_revision,
            before_revision + 1,
            before_revision as i32 + 1,
            text,
        ));
    }
    let events = bridge.update(&[next]);
    let edits: Vec<_> = events
        .iter()
        .filter(|event| event.member.as_deref() == Some("TextChanged"))
        .collect();
    assert_eq!(edits.len(), 2);
    assert_eq!(edits[0].body[1], Value::I32(2));
    assert_eq!(edits[1].body[1], Value::I32(3));
    assert_eq!(
        edits[0].body[3],
        Value::Variant(Box::new(Value::Str("文".into())))
    );
    assert_eq!(
        edits[1].body[3],
        Value::Variant(Box::new(Value::Str("🙂".into())))
    );
    assert_eq!(
        leaf(&mut bridge),
        path,
        "a continuous batch must not recreate the object"
    );
}

#[test]
fn semantic_graph_keeps_every_control_and_current_target_beyond_diagnostic_caps() {
    let nodes: Vec<_> = (0..600)
        .map(|i| {
            with_id(
                control(&format!("File {i}"), "button", i == 599),
                &format!("file-{i}"),
            )
        })
        .collect();
    let data = json!({"nodes_complete":true,"nodes":nodes});
    let mut bridge = Bridge::new(":1.7", "fixture");
    bridge.update(&[WindowSnapshot::semantic(
        0,
        "Files",
        true,
        (640, 480),
        Some(&data),
    )]);
    let (frame, all) = frame_children(&mut bridge);
    assert_eq!(all.len(), 600);
    let last = &all[599];
    let (target, action) = expect_action(&mut bridge, &do_action(last, 0));
    assert_eq!(action, Action::Press);
    assert_eq!(target.control_id.as_deref(), Some("file-599"));
    assert_eq!(target.label, "File 599");
    assert!(has_state(state_words(&mut bridge, last), STATE_FOCUSED));
    // The same large diagnostic answer is deliberately not advertised as complete.
    bridge.update(&[WindowSnapshot::new(
        0,
        "Files",
        true,
        (640, 480),
        Some(&data),
    )]);
    assert!(children(&mut bridge, &frame).is_empty());
}

#[test]
fn owner_text_never_attaches_to_secret_controls_or_invalid_offsets() {
    let mut window = window(
        vec![with_id(
            control("Password", "password-field", true),
            "secret",
        )],
        true,
    );
    let mut state = text_state(1, 2, Some(1), None, true);
    assert!(!window.owner_text("secret", state));
    state.caret = Some(3);
    assert!(!owner_window(2).owner_text("document-7", state));
    assert!(!state.valid());
}

#[test]
fn context_menu_is_a_distinct_reconfirmed_action_and_arrivals_do_not_replay() {
    let mut initial = window(
        vec![with_id(control("Message", "button", false), "notice")],
        true,
    );
    initial.attach_context_menu(CENTRE);
    initial.arrival("notice", 1);
    let mut bridge = Bridge::new(":1.7", "fixture");
    assert!(!bridge.update(&[initial.clone()]).iter().any(is_showing));
    let path = leaf(&mut bridge);
    let name = invoke(
        &mut bridge,
        &path,
        IFACE_ACTION,
        "GetName",
        vec![Value::I32(1)],
    );
    assert_eq!(name.body, [Value::Str("menu".into())]);
    assert_eq!(
        expect_action(&mut bridge, &do_action(&path, 1)).1,
        Action::ShowContextMenu
    );
    let mut next = initial.clone();
    next.arrival("notice", 2);
    assert_eq!(
        bridge
            .update(&[next.clone()])
            .iter()
            .filter(|e| is_showing(e))
            .count(),
        1
    );
    assert_eq!(
        bridge
            .update(&[next])
            .iter()
            .filter(|e| is_showing(e))
            .count(),
        0
    );
}

#[test]
fn owner_boundaries_preserve_unicode_crlf_and_distinct_legacy_start_end_rules() {
    for (offset, granularity, legacy, input, expected, start, end) in [
        (1, 1, false, "élan 文🙂", "élan ", 0, 5),
        (1, 1, true, "élan 文🙂", "élan ", 0, 5),
        (1, 2, true, "élan 文🙂", "élan", 0, 4),
        (1, 3, false, "é文\r\n🙂", "é文\r\n", 0, 4),
        (1, 6, true, "é文\r\n🙂", "é文", 0, 2),
    ] {
        assert_eq!(
            string_at_offset(1, offset, granularity, legacy).answer(1, input),
            Ok(TextAnswer::Span {
                text: expected.into(),
                start,
                end,
            })
        );
    }
    let normalized = TextQuery {
        revision: 1,
        kind: TextQueryKind::Range { start: 0, end: 3 },
    };
    let request = call("/unused", IFACE_TEXT, "GetText", vec![]);
    assert_eq!(
        normalized
            .reply(&request, Ok(TextAnswer::Text("é文".into())))
            .error_name
            .as_deref(),
        Some("org.freedesktop.DBus.Error.InvalidArgs")
    );
}

#[test]
fn indexed_boundary_windows_match_complete_unicode_and_legacy_queries() {
    let (mut expanded_before, mut expanded_after) = (false, false);
    for text in [
        "",
        "élan 文🙂e\u{301} word.\r\n\r\n!!!\r\n  \r\nNext? final!",
        "  one\n\n...\n\t\nword   \nLast.\n",
        "First. (Next?)\r\n\r\n\r\n---\r\n\r\nlast",
    ] {
        let bytes: Vec<_> = text
            .char_indices()
            .map(|(byte, _)| byte)
            .chain([text.len()])
            .collect();
        let count = bytes.len() as i32 - 1;
        let mut blocks = vec![0];
        let mut end = 0;
        for block in text.split_inclusive('\n') {
            end += block.chars().count() as i32;
            blocks.push(end);
        }
        if blocks.len() == 1 {
            blocks.push(0);
        }
        for legacy in [false, true] {
            for granularity in 0..=if legacy { 6 } else { 4 } {
                for offset in 0..=count {
                    let query = string_at_offset(9, offset, granularity, legacy);
                    let mut first = blocks[1..]
                        .partition_point(|end| *end <= offset)
                        .min(blocks.len() - 2);
                    let mut last = first + 1;
                    let actual = loop {
                        let window =
                            &text[bytes[blocks[first] as usize]..bytes[blocks[last] as usize]];
                        let (span, before, after) = query
                            .boundary_in_window(9, count, blocks[first], window)
                            .unwrap();
                        if !before && !after {
                            break TextAnswer::Span {
                                text: text[bytes[span.start as usize]..bytes[span.end as usize]]
                                    .into(),
                                start: span.start,
                                end: span.end,
                            };
                        }
                        expanded_before |= before;
                        expanded_after |= after;
                        if before {
                            assert!(first > 0, "{query:?}");
                            first -= 1;
                        }
                        if after {
                            assert!(last + 1 < blocks.len(), "{query:?}");
                            last += 1;
                        }
                    };
                    assert_eq!(Ok(actual), query.answer(9, text), "{text:?}: {query:?}");
                }
            }
        }
    }
    assert!(
        expanded_before && expanded_after,
        "both missing-context directions were exercised"
    );
}

#[test]
fn indexed_boundary_windows_validate_revision_bounds_kind_and_complete_context() {
    let invalid = Err(TextError::Invalid);
    assert_eq!(
        string_at_offset(9, 2, 1, false).boundary_in_window(8, 4, 2, "b\n"),
        Err(TextError::Stale)
    );
    assert_eq!(
        TextQuery {
            revision: 9,
            kind: TextQueryKind::Range { start: 0, end: -1 },
        }
        .boundary_in_window(9, 4, 2, "b\n"),
        invalid
    );
    for (offset, granularity, legacy, total, start, window) in [
        (2, 1, false, -1, 2, "b\n"),
        (2, 1, false, 4, -1, "b\n"),
        (2, 1, false, 3, 2, "b\n"),
        (i32::MAX, 1, false, i32::MAX, i32::MAX, "\n"),
        (1, 1, false, 4, 2, "b\n"),
        (4, 1, false, 6, 2, "b\n"),
        (2, 5, false, 4, 2, "b\n"),
        (2, 7, true, 4, 2, "b\n"),
        (2, 1, false, 6, 2, "b"),
    ] {
        assert_eq!(
            string_at_offset(9, offset, granularity, legacy)
                .boundary_in_window(9, total, start, window),
            invalid
        );
    }
    for (offset, granularity, total, start, window, expected) in [
        (2, 0, 6, 2, "é\n", 2..3),
        (4, 1, 4, 2, "b\n", 4..4),
        (0, 1, 0, 0, "", 0..0),
    ] {
        assert_eq!(
            string_at_offset(9, offset, granularity, false)
                .boundary_in_window(9, total, start, window),
            Ok((expected, false, false))
        );
    }
}

#[test]
fn initialized_bridge_announces_a_new_popup_frame_once_after_adding_its_node() {
    let bar = window(vec![control("Bar", "button", false)], true);
    let mut bridge = Bridge::new(":1.7", "fixture");
    bridge.update(std::slice::from_ref(&bar));
    let popup = popup_window(9, "New notice", "notice", 1);
    let events = bridge.update(&[bar.clone(), popup.clone()]);
    let showing = events
        .iter()
        .position(is_showing)
        .expect("new popup is an arrival even though frame is new");
    let path = events[showing].path.as_deref().unwrap();
    assert!(has_add_before(&events, showing, path));
    bridge.update(std::slice::from_ref(&bar));
    assert!(!bridge.update(&[bar, popup]).iter().any(is_showing));
}

#[test]
fn missing_owner_delta_retires_only_that_text_object_for_an_initial_resync_read() {
    let initial = owner_window(2);
    let (mut bridge, old) = bridge_with(std::slice::from_ref(&initial));
    let mut changed = initial;
    changed.owner_text("document-7", text_state(3, 4, Some(4), None, true));
    let events = bridge.update(&[changed]);
    assert!(events
        .iter()
        .any(|event| event.member.as_deref() == Some("RemoveAccessible")));
    let current = leaf(&mut bridge);
    assert_ne!(old, current);
    let stale = invoke(
        &mut bridge,
        &old,
        IFACE_TEXT,
        "GetText",
        vec![Value::I32(0), Value::I32(-1)],
    );
    assert_eq!(
        stale.error_name.as_deref(),
        Some("org.freedesktop.DBus.Error.UnknownObject")
    );
    let Reply::Query(_, query) = bridge.handle(&call(
        &current,
        IFACE_TEXT,
        "GetText",
        vec![Value::I32(0), Value::I32(-1)],
    )) else {
        panic!("resync uses current owner")
    };
    assert_eq!(query.revision, 3);
    assert_eq!(query.kind, TextQueryKind::Range { start: 0, end: 4 });
}

#[test]
fn arrival_batch_compares_all_new_notices_against_the_prior_watermark() {
    let make =
        |id: u32, sequence: u64| popup_window(id, "Notice", &format!("notice-{id}"), sequence);
    let mut bridge = Bridge::new(":1.7", "fixture");
    bridge.update(&[make(1, 1)]);
    let events = bridge.update(&[make(3, 3), make(2, 2), make(1, 1)]);
    assert_eq!(events.iter().filter(|e| is_showing(e)).count(), 2);
    for (index, event) in events.iter().enumerate().filter(|(_, e)| is_showing(e)) {
        assert!(has_add_before(
            &events,
            index,
            event.path.as_deref().unwrap()
        ));
    }
    assert_eq!(
        bridge
            .update(&[make(3, 3), make(2, 2), make(1, 1)])
            .iter()
            .filter(|e| is_showing(e))
            .count(),
        0
    );
}

#[test]
fn editable_and_enabled_state_bits_follow_atspi_numbers_across_controls() {
    // Pin the standard AT-SPI 2 state numbers so constants cannot drift.
    assert_eq!((STATE_DEFUNCT, STATE_EDITABLE, STATE_ENABLED), (6, 7, 8));

    let mut attached = window(vec![control("Search", "text-field", true)], true);
    attached.attach_text_field(CENTRE, text("hello", Some((5, 5))), false);
    let mut bridge = Bridge::new(":1.7", "fixture");
    bridge.update(&[attached]);
    let (frame, nodes) = frame_children(&mut bridge);
    assert_edit_states(&mut bridge, &frame, Some(true), false, "frame");
    assert_edit_states(&mut bridge, &nodes[0], Some(true), true, "attached field");

    let mut initial = semantic_window(
        "Editor",
        vec![
            with_id(positioned("Document", "text-field", true, 20), "document-7"),
            positioned("Find", "text-field", false, 80),
            positioned("Save", "button", false, 140),
        ],
    );
    assert!(initial.owner_text("document-7", text_state(1, 2, Some(2), None, true)));
    let mut bridge = Bridge::new(":1.7", "fixture");
    bridge.update(std::slice::from_ref(&initial));
    let (_, nodes) = frame_children(&mut bridge);
    let (owned_path, unfocused_path, button_path) = (&nodes[0], &nodes[1], &nodes[2]);
    let assert_editor_states = |bridge: &mut Bridge| {
        for path in [owned_path, unfocused_path] {
            assert_edit_states(bridge, path, Some(true), true, path);
        }
        assert_edit_states(bridge, button_path, Some(true), false, button_path);
    };
    assert_editor_states(&mut bridge);

    let mut next = initial.clone();
    assert!(next.owner_text("document-7", text_state(2, 3, Some(3), None, true)));
    next.text_update(insert_update("document-7", 1, 2, 2, "!"));
    assert_no_tree_churn(&bridge.update(&[next]));
    assert_editor_states(&mut bridge);

    // Plain shell/Mutator/app entry roles without attach_text_field or owner_text.
    for role in ["text-field", "text_field", "field", "textbox"] {
        let (mut bridge, path) = bridge_with(&[window(vec![control("Input", role, true)], true)]);
        assert_edit_states(
            &mut bridge,
            &path,
            Some(true),
            true,
            &format!("role {role}"),
        );
    }

    // Disabled controls have neither ENABLED nor EDITABLE, even when attached
    // or updated on the owner-text fast path.
    let mut snapshot = semantic_window(
        "Disabled",
        vec![
            disabled(positioned("Save", "button", false, 20)),
            disabled(positioned("Locked", "text-field", false, 80)),
            disabled(positioned("Passphrase", "password-field", false, 140)),
            with_id(
                disabled(positioned("Locked doc", "text-field", false, 200)),
                "locked-doc",
            ),
        ],
    );
    snapshot.attach_text_field((60.0, 95.0), text("nope", Some((0, 0))), false);
    assert!(snapshot.owner_text("locked-doc", text_state(1, 2, Some(0), None, true)));
    let mut bridge = Bridge::new(":1.7", "fixture");
    bridge.update(std::slice::from_ref(&snapshot));
    let (_, disabled_paths) = frame_children(&mut bridge);
    for path in &disabled_paths {
        assert_edit_states(&mut bridge, path, Some(false), false, path);
    }
    let mut next_disabled = snapshot.clone();
    assert!(next_disabled.owner_text("locked-doc", text_state(2, 3, Some(1), None, true)));
    next_disabled.text_update(insert_update("locked-doc", 1, 2, 0, "a"));
    assert_no_tree_churn(&bridge.update(&[next_disabled]));
    for path in &disabled_paths {
        assert_edit_states(&mut bridge, path, Some(false), false, path);
    }

    // Secret / password fields are EDITABLE and ENABLED and never DEFUNCT,
    // while keeping text and EditableText operations hidden and refused.
    for (role, attach_secret) in [
        ("field", true),
        ("password-field", false),
        ("password", false),
    ] {
        let mut snapshot = window(vec![control("Password", role, true)], true);
        if attach_secret {
            snapshot.attach_text_field(CENTRE, None, true);
        }
        let (mut bridge, path) = bridge_with(&[snapshot]);
        assert_eq!(
            invoke(&mut bridge, &path, ACCESSIBLE, "GetRole", vec![]).body,
            [Value::U32(40)],
            "role {role}"
        );
        assert_edit_states(
            &mut bridge,
            &path,
            Some(true),
            true,
            &format!("role {role}"),
        );
        let names = interfaces(&mut bridge, &path);
        assert!(!names.iter().any(|n| n == IFACE_TEXT), "role {role}");
        assert!(!names.iter().any(|n| n == IFACE_EDITABLE), "role {role}");
        assert!(invoke(
            &mut bridge,
            &path,
            IFACE_EDITABLE,
            "SetTextContents",
            vec![Value::Str("overwrite".into())],
        )
        .error_name
        .is_some());
    }

    let mut readonly_snapshot = semantic_window(
        "Read-only",
        vec![
            with_id(positioned("Reference", "text-area", false, 20), "reference"),
            with_id(positioned("Terminal", "terminal", true, 80), "terminal"),
            with_id(
                positioned("Read-only entry", "text-field", false, 140),
                "ro-entry",
            ),
            positioned("Static words", "text", false, 200),
            positioned("Server command", "text_field", false, 260),
        ],
    );
    for id in ["reference", "terminal", "ro-entry"] {
        assert!(readonly_snapshot.owner_text(id, text_state(1, 4, Some(0), None, false)));
    }
    readonly_snapshot.mark_read_only((60.0, 275.0));
    let mut bridge = Bridge::new(":1.7", "fixture");
    bridge.update(std::slice::from_ref(&readonly_snapshot));
    let (_, ro_paths) = frame_children(&mut bridge);
    for path in &ro_paths {
        assert_edit_states(&mut bridge, path, Some(true), false, path);
    }
    let mut next_ro = readonly_snapshot.clone();
    assert!(next_ro.owner_text("terminal", text_state(2, 5, Some(5), None, false)));
    next_ro.text_update(insert_update("terminal", 1, 2, 4, "$"));
    assert_no_tree_churn(&bridge.update(&[next_ro]));
    for path in &ro_paths {
        assert_edit_states(&mut bridge, path, None, false, path);
    }

    // StateChanged events use the standard names when disabling an editable field.
    let mut node = with_id(control("Query", "text-field", false), "query");
    let (mut bridge, path) = bridge_with(&[window(vec![node.clone()], true)]);
    node = disabled(node);
    let events = bridge.update(&[window(vec![node], true)]);
    for expected in ["enabled", "sensitive", "editable"] {
        assert!(
            events.iter().any(|event| {
                event.path.as_deref() == Some(path.as_str())
                    && is_state_changed(event, expected)
                    && event.body[1] == Value::I32(0)
            }),
            "missing StateChanged for {expected}"
        );
    }
    assert!(!events
        .iter()
        .any(|event| is_state_changed(event, "defunct")));
}

#[test]
fn described_control_roles_map_to_standard_atspi_roles() {
    for (input, expected_id, expected_name) in [
        ("text-area", 61, "text"),
        ("editor", 39, "panel"),
        ("textbox", 79, "entry"),
        ("password", 40, "password text"),
        ("check-box", 7, "check box"),
        ("radio_button", 44, "radio button"),
        ("radio", 44, "radio button"),
        ("radio_group", 99, "grouping"),
        ("menuitem", 35, "menu item"),
        ("menu item", 35, "menu item"),
        ("list item", 32, "list item"),
        ("file", 32, "list item"),
        ("folder", 32, "list item"),
        ("tab-list", 38, "page tab list"),
        ("tool-bar", 63, "tool bar"),
        ("window_control", 43, "push button"),
        ("breadcrumb", 43, "push button"),
        ("swatch", 43, "push button"),
        ("group-heading", 83, "heading"),
        ("title", 83, "heading"),
        ("plot", 80, "chart"),
        ("document", 82, "document frame"),
        ("article", 109, "article"),
        ("header", 71, "header"),
        ("section", 85, "section"),
        ("form", 87, "form"),
        ("banner", 102, "info bar"),
        ("warning", 2, "alert"),
        ("meter", 103, "level bar"),
        ("meter-bar", 103, "level bar"),
        ("signal-meter", 103, "level bar"),
        ("note", 29, "label"),
        ("popover", 39, "panel"),
        ("sidebar", 39, "panel"),
        ("content", 39, "panel"),
        ("navigation", 39, "panel"),
        ("search", 39, "panel"),
        ("table-header", 39, "panel"),
        ("launch_frame", 39, "panel"),
    ] {
        let (mut bridge, path) =
            bridge_with(&[window(vec![control("Control", input, false)], true)]);
        let role_id = invoke(&mut bridge, &path, ACCESSIBLE, "GetRole", vec![]);
        let role_name = invoke(&mut bridge, &path, ACCESSIBLE, "GetRoleName", vec![]);
        assert_eq!(role_id.body, [Value::U32(expected_id)], "role {input}");
        assert_ne!(role_id.body, [Value::U32(67)], "role {input} was unknown");
        assert_eq!(
            role_name.body,
            [Value::Str(expected_name.into())],
            "role {input}"
        );
    }
}
