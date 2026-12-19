use super::*;
use seeddesk_app_window::accessibility::{TextChange, TextQueryKind};

fn published(app: &mut App) -> WindowSnapshot {
    app.resized(960, 680, 1);
    let layout = crate::view::layout(app, &mut crate::font::Fonts::load().unwrap());
    let mut inventory =
        seeddesk_app_ui::inventory::semantic(|| crate::inspect::inventory(app, &layout, u32::MAX));
    app.semantic_text_inventory(&layout, &mut inventory);
    let mut snapshot = WindowSnapshot::new(1, "Notepad", true, (960, 680), &inventory);
    app.semantic_text_snapshot(&mut snapshot);
    snapshot
}
#[test]
fn owner_queries_return_full_exact_text_and_refuse_stale_or_replaced_documents() {
    let (mut app, _scratch) = App::scratch("semantic-full-document");
    let source = "日本e\u{301}\n".repeat(512);
    app.tabs[0].document = Document::new(&source, LineEnding::Lf);
    app.semantic_text_enabled(true);
    published(&mut app);
    let id = app.tabs[0].document.text_control_id();
    let revision = app.tabs[0].document.text_revision();
    let query = TextQuery {
        revision,
        kind: TextQueryKind::Range { start: 0, end: -1 },
    };
    assert_eq!(
        app.semantic_text_query(&id, &query),
        Ok(TextAnswer::Text(source.clone()))
    );
    assert!(app.semantic_text_updates().is_empty());
    assert_eq!(
        app.semantic_text_action(&id, &Action::Insert(1, "é".into())),
        Some(true)
    );
    assert_eq!(app.semantic_text_query(&id, &query), Err(TextError::Stale));
    published(&mut app);
    let updates = app.semantic_text_updates();
    assert_eq!(updates.len(), 1);
    assert_eq!(
        updates[0].changes,
        vec![TextChange::Insert {
            offset: 1,
            text: "é".into()
        }]
    );
    assert!(app.semantic_text_updates().is_empty());
    assert!(app.tabs[0].document.undo());
    assert_eq!(app.tabs[0].document.text(), source);
    app.tabs[0].document = Document::new("replacement", LineEnding::Lf);
    published(&mut app);
    assert_eq!(
        app.semantic_text_query(&id, &query),
        Err(TextError::Unavailable)
    );
    app.semantic_text_enabled(false);
    assert!(app.semantic_text_updates().is_empty());
}
#[test]
fn reference_exposes_its_own_readonly_owner_and_navigation_uses_scalar_offsets() {
    let (mut app, _scratch) = App::scratch("semantic-reference");
    app.tabs[0].document = Document::new("draft", LineEnding::Lf);
    app.tabs[0].comparison = Some(Comparison::new(
        Document::new("日本 reference", LineEnding::Lf),
        DiskSignature::of(b"draft", None),
    ));
    app.semantic_text_enabled(true);
    published(&mut app);
    let reference = &app.tabs[0].comparison.as_ref().unwrap().left;
    let id = reference.text_control_id();
    let revision = reference.text_revision();
    assert_eq!(
        app.semantic_text_query(
            &id,
            &TextQuery {
                revision,
                kind: TextQueryKind::Range { start: 0, end: 2 }
            }
        ),
        Ok(TextAnswer::Text("日本".into()))
    );
    assert_eq!(
        app.semantic_text_action(&id, &Action::Selection(2, 0)),
        Some(true)
    );
    assert_eq!(app.reference_selected_text(), Some("日本"));
    assert_eq!(
        app.semantic_text_action(&id, &Action::Replace("lost".into())),
        Some(false)
    );
    assert_eq!(app.tabs[0].document.text(), "draft");
    assert_eq!(
        app.tabs[0].comparison.as_ref().unwrap().left.text(),
        "日本 reference"
    );
}

#[test]
fn document_and_comparison_panes_export_text_role_and_exact_editable_states() {
    use seeddesk_ui::accessibility::{
        Bridge, Message, Reply, Value, ACCESSIBLE, ROOT, STATE_DEFUNCT, STATE_EDITABLE,
        STATE_ENABLED,
    };

    fn answer(
        bridge: &mut Bridge,
        path: &str,
        interface: &str,
        member: &str,
        body: Vec<Value>,
    ) -> Message {
        let mut call = Message::call(":1.7", path, interface, member, body);
        call.serial = 1;
        call.sender = Some(":1.8".into());
        match bridge.handle(&call) {
            Reply::Message(reply) => reply,
            _ => panic!("expected synchronous AT-SPI query reply"),
        }
    }

    fn walk(
        bridge: &mut Bridge,
        path: &str,
        out: &mut Vec<(String, String, u32, String, [u32; 2])>,
    ) {
        let children: Vec<String> = answer(bridge, path, ACCESSIBLE, "GetChildren", vec![]).body[0]
            .as_items()
            .unwrap()
            .iter()
            .map(|r| r.as_items().unwrap()[1].as_str().unwrap().to_owned())
            .collect();
        for child in children {
            let name = answer(
                bridge,
                &child,
                "org.freedesktop.DBus.Properties",
                "Get",
                vec![Value::Str(ACCESSIBLE.into()), Value::Str("Name".into())],
            )
            .body[0]
                .as_str()
                .unwrap()
                .to_owned();
            let accessible_id = answer(
                bridge,
                &child,
                "org.freedesktop.DBus.Properties",
                "Get",
                vec![
                    Value::Str(ACCESSIBLE.into()),
                    Value::Str("AccessibleId".into()),
                ],
            )
            .body[0]
                .as_str()
                .unwrap()
                .to_owned();
            let role = answer(bridge, &child, ACCESSIBLE, "GetRole", vec![]).body[0]
                .as_u64()
                .unwrap() as u32;
            let role_name = answer(bridge, &child, ACCESSIBLE, "GetRoleName", vec![]).body[0]
                .as_str()
                .unwrap()
                .to_owned();
            let state_reply = answer(bridge, &child, ACCESSIBLE, "GetState", vec![]);
            let words = state_reply.body[0].as_items().unwrap();
            let states = [
                words[0].as_u64().unwrap() as u32,
                words[1].as_u64().unwrap() as u32,
            ];
            out.push((accessible_id, name, role, role_name, states));
            walk(bridge, &child, out);
        }
    }

    let has = |states: [u32; 2], bit: u32| states[bit as usize / 32] & (1 << (bit % 32)) != 0;

    let (mut app, _scratch) = App::scratch("semantic-atspi-states");
    app.tabs[0].document = Document::new("editable body", LineEnding::Lf);
    app.tabs[0].comparison = Some(Comparison::new(
        Document::new("read only copy", LineEnding::Lf),
        DiskSignature::of(b"editable body", None),
    ));
    let editing_id = app.tabs[0].document.text_control_id();
    let reference_id = app.tabs[0]
        .comparison
        .as_ref()
        .unwrap()
        .left
        .text_control_id();
    app.semantic_text_enabled(true);
    let snapshot = published(&mut app).into_engine();
    let mut bridge = Bridge::new(":1.7", "Notepad");
    bridge.update(&[snapshot]);

    let mut nodes = Vec::new();
    walk(&mut bridge, ROOT, &mut nodes);
    assert!(
        nodes
            .iter()
            .all(|(_, _, role, role_name, states)| *role != 67
                && role_name != "unknown"
                && !has(*states, STATE_DEFUNCT)),
        "no Notepad control may be exported as unknown or defunct: {nodes:#?}"
    );

    let editing = nodes
        .iter()
        .find(|(id, ..)| id == &editing_id)
        .unwrap_or_else(|| panic!("missing editable document pane in {nodes:#?}"));
    assert_eq!((editing.2, editing.3.as_str()), (61, "text"));
    assert!(has(editing.4, STATE_ENABLED));
    assert!(has(editing.4, STATE_EDITABLE));
    assert!(!has(editing.4, STATE_DEFUNCT));

    let reference = nodes
        .iter()
        .find(|(id, ..)| id == &reference_id)
        .unwrap_or_else(|| panic!("missing read-only comparison pane in {nodes:#?}"));
    assert_eq!((reference.2, reference.3.as_str()), (61, "text"));
    assert!(has(reference.4, STATE_ENABLED));
    assert!(!has(reference.4, STATE_EDITABLE));
    assert!(!has(reference.4, STATE_DEFUNCT));

    let editor = nodes
        .iter()
        .find(|(_, name, ..)| name.starts_with(crate::messages::text("Document text:")))
        .unwrap_or_else(|| panic!("missing editor container in {nodes:#?}"));
    assert_eq!((editor.2, editor.3.as_str()), (39, "panel"));
    assert!(!has(editor.4, STATE_EDITABLE));
    assert!(!has(editor.4, STATE_DEFUNCT));
}
