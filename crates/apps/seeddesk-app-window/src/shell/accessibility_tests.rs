use super::super::{test::TestWindow, Frame, NoFields, Window};
use super::*;
use crate::test_harness::{open_app, open_with, SingleField, TestApp, TestHost, MONO_8};
use crate::{field::Field, geom::Rect};
use serde_json::{json, Value};

struct Form {
    field: SingleField,
    enabled: bool,
    covered: bool,
    presses: usize,
    changes: usize,
    described: usize,
}
const FIELD: Rect = Rect::new(10, 10, 120, 30);
const BUTTON: Rect = Rect::new(10, 60, 120, 30);
impl Form {
    fn node(&self, area: Rect, label: &str, role: &str) -> Value {
        json!({"parent":null,"label":label,"role":role,"control_id":label,
            "interaction":{"interactive":true,"enabled":self.enabled,"supports_press":true,
                "focused":(role == "text-field").then_some(self.field.active),"checked":null,"selected":null,"expanded":null},
            "sources":[{"build_id":"fixture","file":"src/view.rs","line":1,"column":1,"purpose":"draw"}],
            "region":{"spans":[{"rectangle":{"x":area.x*1024,"y":area.y*1024,"width":area.width*1024,"height":area.height*1024},"coverage":255}]},
            "value":if role == "text-field" {self.field.inventory_value()} else {None}})
    }
}
fn open() -> TestWindow<TestApp<Form>> {
    open_app(
        "accessibility-fixture",
        Window::new("Form", 160, 120),
        TestApp::new(form())
            .on_fields(|s, _| TestHost::Single(&mut s.field))
            .on_paint(|_, _, frame| {
                frame.canvas().fill(FIELD, 0xffffffff);
                frame.canvas().fill(BUTTON, 0xff808080);
            })
            .on_pointer(|s, _, _, event| {
                if matches!(
                    event.kind,
                    PointerEventKind::Release {
                        button: BTN_LEFT,
                        ..
                    }
                ) && BUTTON.holds(event.position.0, event.position.1)
                {
                    s.presses += 1;
                    return true;
                }
                false
            })
            .on_field_changed(|s, _, _| s.changes += 1)
            .on_inventory(|s, _, _, _| {
                s.described += 1;
                Some(json!({"nodes_complete":true,"nodes":[s.node(FIELD,"Name","text-field"),s.node(BUTTON,"Apply","button")]}))
            })
            .on_inspect(|s, _, _, x, y| {
                if s.covered {
                    return Some(json!({"nodes":[]}));
                }
                let node = if FIELD.holds(x, y) {
                    s.node(FIELD, "Name", "text-field")
                } else {
                    s.node(BUTTON, "Apply", "button")
                };
                Some(json!({"nodes":[node]}))
            }),
    )
}
#[track_caller]
fn target_for(form: &Form, window: WindowId, area: Rect, label: &str, role: &str) -> Target {
    let node = form.node(area, label, role);
    Target {
        window: window.serial(),
        control_id: Some(label.into()),
        label: label.into(),
        role: role.into(),
        region: serde_json::from_value(node["region"].clone()).unwrap(),
        sources: serde_json::from_value(node["sources"].clone()).unwrap(),
    }
}
#[track_caller]
fn target(window: &TestWindow<TestApp<Form>>, area: Rect, label: &str, role: &str) -> Target {
    target_for(window.app(), window.window(), area, label, role)
}

#[test]
fn actions_use_the_real_shell_after_keyboard_and_pointer_input() {
    let mut window = open();
    window.click_in(FIELD).type_text("x");
    let button = target(&window, BUTTON, "Apply", "button");
    let serial = window.shell.desk.pressed;
    assert_ne!(serial, 0);
    assert!(!act_if(&mut window.shell, &button, &Action::Press, || {
        false
    }));
    assert_eq!(
        window.app().presses,
        0,
        "a retired batch cannot begin a press"
    );

    assert!(act(&mut window.shell, &button, &Action::Press));
    assert_eq!(window.app().presses, 1);
    assert_eq!(
        window.shell.desk.pressed, serial,
        "an action grants no new input serial"
    );
    window.move_to(30.0, 70.0).press(BTN_LEFT);
    assert!(
        !act(&mut window.shell, &button, &Action::Press),
        "a physical press is still held"
    );
    window.release(BTN_LEFT);
    assert!(act(&mut window.shell, &button, &Action::Press));
    assert_eq!(window.app().presses, 3);
}

#[test]
fn ending_a_carried_drag_restores_accessible_press_and_focus_without_a_release() {
    use crate::shell::{DndAction, Drag};
    for action in [None, Some(DndAction::Copy)] {
        let mut window = open();
        let button = target(&window, BUTTON, "Apply", "button");
        let field = target(&window, FIELD, "Name", "text-field");
        window.move_to(30.0, 70.0).press(BTN_LEFT);
        let origin = window.window();
        assert!(window.shell.desk.start_drag(
            origin,
            Drag::new(
                vec![("text/plain".into(), b"dragged".to_vec())],
                DndAction::Copy,
            )
        ));
        window.turn();
        assert!(window.carried().is_some());
        assert!(!act(&mut window.shell, &button, &Action::Press));
        assert!(!act(&mut window.shell, &field, &Action::Focus));
        // The compositor owns the drag grab and sends no pointer release.
        window.end_carried(action);
        assert!(window.carried().is_none());
        assert!(act(&mut window.shell, &button, &Action::Press));
        assert_eq!(window.app().presses, 1);
        assert!(act(&mut window.shell, &field, &Action::Focus));
        assert!(window.app().field.active);
    }
}

#[test]
fn public_field_focus_and_unicode_edits_reach_the_app_callback() {
    let mut window = open();
    let field = target(&window, FIELD, "Name", "text-field");
    assert!(act(&mut window.shell, &field, &Action::Focus));
    assert!(window.app().field.active);
    let before = window.app().changes;
    assert!(act(&mut window.shell, &field, &Action::Selection(0, 2)));
    assert!(act(
        &mut window.shell,
        &field,
        &Action::Replace("界é".into())
    ));
    assert_eq!(window.app().field.text(), "界é");
    assert_eq!(window.app().changes, before + 2);
    assert_eq!(window.app().field.content_changes, 1);
    assert_eq!(window.app().field.model, "界é");
    assert!(act(
        &mut window.shell,
        &field,
        &Action::Insert(1, "文".into())
    ));
    assert_eq!(window.app().field.model, "界文é");
    assert!(act(&mut window.shell, &field, &Action::Delete(1, 2)));
    assert_eq!(window.app().field.model, "界é");
    assert_eq!(window.app().field.content_changes, 3);
    for action in [
        Action::Caret(0),
        Action::Selection(0, 1),
        Action::Replace("界é".into()),
        Action::Insert(0, "".into()),
        Action::Delete(0, 0),
    ] {
        let content_before = window.app().field.content_changes;
        let changes_before = window.app().changes;
        let edits_content = matches!(
            &action,
            Action::Replace(_) | Action::Insert(_, _) | Action::Delete(_, _)
        );
        assert!(act(&mut window.shell, &field, &action));
        assert_eq!(
            window.app().field.content_changes,
            content_before + usize::from(edits_content)
        );
        assert_eq!(window.app().changes, changes_before + 1);
    }
    assert_eq!(window.app().field.content_changes, 6);
    assert_eq!(window.app().changes, before + 9);
    window.focus(false);
    assert!(!act(
        &mut window.shell,
        &field,
        &Action::Replace("hidden".into())
    ));
    assert_eq!(window.app().field.content_changes, 6);
    window.focus(true);
    window.app_mut().field.field = Field::secret();
    assert!(!act(
        &mut window.shell,
        &field,
        &Action::Replace("secret".into())
    ));
    assert_eq!(window.app().field.text(), "");
    assert_eq!(window.app().field.content_changes, 6);
}

#[test]
fn disabled_covered_and_stale_targets_never_operate_another_control() {
    let mut window = open();
    let mut button = target(&window, BUTTON, "Apply", "button");
    window.app_mut().enabled = false;
    assert!(!act(&mut window.shell, &button, &Action::Press));
    window.app_mut().enabled = true;
    window.app_mut().covered = true;
    assert!(!act(&mut window.shell, &button, &Action::Press));
    window.app_mut().covered = false;
    button.label = "Old button".into();
    assert!(!act(&mut window.shell, &button, &Action::Press));
    assert_eq!(window.app().presses, 0);
}

struct CommandForm {
    form: Form,
    ran: Vec<u32>,
}

impl Application for CommandForm {
    type Fields<'a> = &'a mut SingleField;
    fn fields(&mut self, _: WindowId) -> Self::Fields<'_> {
        &mut self.form.field
    }
    fn paint(&mut self, _: WindowId, _: &mut Frame<'_>) {}
    fn commands(&self, _: WindowId) -> crate::commands::Table<u32> {
        use crate::{
            commands::{Command, Table},
            icon::Common,
        };
        Table::new([
            Command::new(1, "Run", Common::New).toolbar(),
            Command::new(2, "Hidden action", Common::Open).toolbar(),
            Command::new(3, "Unavailable action", Common::Delete).enabled(false),
        ])
    }
    fn command_toolbar(&self, _: WindowId) -> Option<crate::commands::ToolbarArea> {
        Some(crate::commands::ToolbarArea {
            area: Rect::new(10, 10, 180, 32),
            icons_only: false,
        })
    }
    fn command(&mut self, _: &mut Desk<Self>, _: WindowId, action: u32) -> bool {
        self.ran.push(action);
        true
    }
    fn inventory(
        &mut self,
        _: &Desk<Self>,
        _: WindowId,
        _: u32,
    ) -> impl seeddesk_app_ui::inventory::InventoryAnswer {
        Some(json!({"nodes_complete":true,"nodes":[self.form.node(FIELD,"Name","text-field")]}))
    }
    fn inspect(
        &mut self,
        _: &Desk<Self>,
        _: WindowId,
        x: f64,
        y: f64,
    ) -> Option<impl serde::Serialize> {
        FIELD
            .holds(x, y)
            .then(|| json!({"nodes":[self.form.node(FIELD,"Name","text-field")]}))
    }
}

fn command_target(window: &mut TestWindow<CommandForm>, label: &str) -> Target {
    let id = window.window();
    let Shell { app, desk } = &mut window.shell;
    let state = desk.state(id).unwrap();
    let inventory =
        crate::commands::inventory::for_window(app, desk, id, &state.commands, state.size, 128)
            .unwrap();
    let node = inventory["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["label"] == label)
        .unwrap_or_else(|| panic!("missing {label}: {inventory}"));
    Target {
        window: id.serial(),
        control_id: node["control_id"].as_str().map(str::to_owned),
        label: label.into(),
        role: node["role"].as_str().unwrap().into(),
        region: serde_json::from_value(node["region"].clone()).unwrap(),
        sources: serde_json::from_value(node["sources"].clone()).unwrap(),
    }
}

#[test]
fn command_actions_and_search_follow_the_sheet_that_covers_the_app() {
    use crate::shell::{test::CTRL_SHIFT, Keysym};
    let mut form = form();
    form.field = SingleField::new(FIELD, 14.0, &MONO_8)
        .with_text("underlying text")
        .active(true)
        .focusable();
    form.field.model = "é文".into();
    let mut window = open_app(
        "accessible-command-fixture",
        Window::new("Commands", 320, 360),
        CommandForm {
            form,
            ran: Vec::new(),
        },
    );
    let run = command_target(&mut window, "Run");
    assert!(act(&mut window.shell, &run, &Action::Press));
    assert_eq!(window.ran, [1]);
    let more = command_target(&mut window, "More commands");
    assert!(act(&mut window.shell, &more, &Action::Press));
    let hidden = command_target(&mut window, "Hidden action");
    assert!(act(&mut window.shell, &hidden, &Action::Press));
    assert_eq!(window.ran, [1, 2]);

    let covered = command_target(&mut window, "Name");
    window.chord(CTRL_SHIFT, Keysym::p);
    let query = command_target(&mut window, "Search commands");
    let unavailable = command_target(&mut window, "Unavailable action");
    assert!(!act(&mut window.shell, &unavailable, &Action::Press));
    assert!(!act(
        &mut window.shell,
        &covered,
        &Action::Replace("wrong field".into())
    ));
    assert!(act(
        &mut window.shell,
        &query,
        &Action::Replace("Hidden".into())
    ));
    assert_eq!(window.form.field.text(), "underlying text");
    let hidden = command_target(&mut window, "Hidden action");
    assert!(act(&mut window.shell, &hidden, &Action::Press));
    assert_eq!(window.ran, [1, 2, 2]);
    assert!(
        !act(&mut window.shell, &hidden, &Action::Press),
        "a closed sheet has no live target"
    );
}

fn form() -> Form {
    Form {
        field: SingleField::new(FIELD, 14.0, &MONO_8)
            .with_text("é文")
            .focusable(),
        enabled: true,
        covered: false,
        presses: 0,
        changes: 0,
        described: 0,
    }
}

#[test]
fn an_accessible_edit_notifies_only_its_windows_field_host() {
    let mut window = open_with(
        "accessibility-fixture",
        Window::new("First", 160, 120),
        |desk, first| {
            let second = desk.open(Window::new("Second", 160, 120)).unwrap();
            TestApp::new(std::collections::BTreeMap::from([
                (first, form()),
                (second, form()),
            ]))
            .on_fields(|forms, w| TestHost::Single(&mut forms.get_mut(&w).unwrap().field))
            .on_field_changed(|forms, _, w| forms.get_mut(&w).unwrap().changes += 1)
            .on_inventory(|forms, _, w, _| {
                Some(json!({"nodes_complete":true,"nodes":[forms[&w].node(FIELD,"Name","text-field")]}))
            })
            .on_inspect(|forms, _, w, x, y| {
                FIELD
                    .holds(x, y)
                    .then(|| json!({"nodes":[forms[&w].node(FIELD,"Name","text-field")]}))
            })
        },
    );
    let first = window.window();
    let second = *window.app().keys().find(|id| **id != first).unwrap();
    window.point_into(second).focus(true);
    let target = target_for(&window.app()[&second], second, FIELD, "Name", "text-field");
    assert!(act(&mut window.shell, &target, &Action::Focus));
    let before = window.app()[&second].changes;
    assert!(act(
        &mut window.shell,
        &target,
        &Action::Replace("second edit".into())
    ));
    assert_eq!(window.app()[&second].field.content_changes, 1);
    assert_eq!(window.app()[&second].changes, before + 1);
    assert_eq!(window.app()[&second].field.model, "second edit");
    assert_eq!(window.app()[&first].field.content_changes, 0);
    assert_eq!(window.app()[&first].changes, 0);
    assert_eq!(window.app()[&first].field.text(), "é文");
}

struct DocumentOwner {
    content: String,
    revision: u64,
    controls: u64,
    collections: usize,
    reads: usize,
    enabled: Vec<bool>,
    shown: bool,
}
impl Application for DocumentOwner {
    type Fields<'a> = NoFields;
    fn fields(&mut self, _: WindowId) -> NoFields {
        NoFields
    }
    fn paint(&mut self, _: WindowId, _: &mut Frame<'_>) {}
    fn inventory(
        &mut self,
        _: &Desk<Self>,
        _: WindowId,
        _: u32,
    ) -> impl seeddesk_app_ui::inventory::InventoryAnswer {
        self.collections += 1;
        let node = json!({"parent":null,"label":"Document","role":"text-field","control_id":"document",
            "interaction":{"interactive":true,"enabled":true,"supports_press":false,"focused":true},
            "sources":[{"build_id":"fixture","file":"document.rs","line":1,"column":1,"purpose":"draw"}],
            "region":{"spans":[{"rectangle":{"x":0,"y":0,"width":102400,"height":30720},"coverage":255}]}});
        Some(json!({"nodes_complete":true,"nodes":if self.shown {vec![node]} else {vec![]}}))
    }
    fn accessibility_controls_revision(&self, _: WindowId) -> Option<u64> {
        Some(self.controls)
    }
    fn accessibility_enabled(&mut self, on: bool) {
        self.enabled.push(on);
    }
    fn accessibility_snapshot(
        &mut self,
        _: &Desk<Self>,
        _: WindowId,
        snapshot: &mut WindowSnapshot,
    ) {
        snapshot.owner_text(
            "document",
            crate::accessibility::TextState {
                revision: self.revision,
                characters: self.content.chars().count() as i32,
                caret: Some(0),
                selection: None,
                editable: true,
            },
        );
    }
    fn accessibility_text(
        &mut self,
        _: &Desk<Self>,
        _: WindowId,
        id: &str,
        query: &crate::accessibility::TextQuery,
    ) -> Result<crate::accessibility::TextAnswer, crate::accessibility::TextError> {
        self.reads += 1;
        if id != "document" || !self.shown {
            return Err(crate::accessibility::TextError::Unavailable);
        }
        query.answer(self.revision, &self.content)
    }
}
#[test]
fn shell_queries_current_owner_and_reuses_controls_for_text_only_changes() {
    use crate::accessibility::{TextAnswer, TextError, TextQuery, TextQueryKind};
    let mut window = open_app(
        "semantic-owner-fixture",
        Window::new("Document", 160, 120),
        DocumentOwner {
            content: "é文".into(),
            revision: 1,
            controls: 1,
            collections: 0,
            reads: 0,
            enabled: vec![],
            shown: true,
        },
    );
    window.focus(true);
    let id = window.window();
    let initial = snapshot(&mut window.shell.app, &window.shell.desk, id).unwrap();
    assert_eq!(window.collections, 1);
    let target = Target {
        window: id.serial(),
        control_id: Some("document".into()),
        label: "Document".into(),
        role: "text-field".into(),
        sources: vec![seeddesk_ui::accessibility::Source {
            build_id: "fixture".into(),
            file: "document.rs".into(),
            line: 1,
            column: 1,
            purpose: "draw".into(),
        }],
        region: seeddesk_ui::accessibility::Region { spans: vec![] },
    };
    let query = TextQuery {
        revision: 1,
        kind: TextQueryKind::Range { start: 1, end: 2 },
    };
    assert_eq!(
        query_if(
            &mut window.shell,
            &target,
            &query,
            Some(initial.clone()),
            || true
        ),
        Ok(TextAnswer::Text("文".into()))
    );
    assert_eq!(
        window.collections, 1,
        "owner query must not recollect unchanged controls"
    );
    window.app_mut().content.push('🙂');
    window.app_mut().revision = 2;
    assert_eq!(
        query_if(
            &mut window.shell,
            &target,
            &query,
            Some(initial.clone()),
            || true
        ),
        Err(TextError::Stale)
    );
    assert_eq!(window.reads, 1, "stale offsets never reach the owner");
    let current = TextQuery {
        revision: 2,
        kind: TextQueryKind::Range { start: 2, end: 3 },
    };
    assert_eq!(
        query_if(
            &mut window.shell,
            &target,
            &current,
            Some(initial.clone()),
            || true
        ),
        Ok(TextAnswer::Text("🙂".into()))
    );
    assert_eq!(window.collections, 1);
    window.app_mut().shown = false;
    window.app_mut().controls = 2;
    assert_eq!(
        query_if(&mut window.shell, &target, &current, Some(initial), || true),
        Err(TextError::Stale)
    );
    assert_eq!(window.reads, 2, "a hidden owner is never queried");
    let session = Session::detached();
    session.set_wanted(true);
    refresh(&mut window.shell, &session);
    session.set_wanted(false);
    refresh(&mut window.shell, &session);
    assert_eq!(window.enabled, [true, false]);
    let off_collections = window.collections;
    refresh(&mut window.shell, &session);
    assert_eq!(
        window.collections, off_collections,
        "disabled owners collect no snapshots"
    );
    session.set_wanted(true);
    refresh(&mut window.shell, &session);
    let collections = window.collections;
    session.set_wanted(false);
    session.set_wanted(true);
    refresh(&mut window.shell, &session);
    assert_eq!(window.enabled, [true, false, true, false, true]);
    assert!(
        window.collections > collections,
        "a coalesced re-enable describes its owner afresh"
    );
}

#[test]
fn shared_field_reads_beyond_diagnostic_text_budget_and_releases_its_delta_journal() {
    use crate::accessibility::{TextAnswer, TextChange, TextQuery, TextQueryKind};
    let mut window = open();
    window.click_in(FIELD).focus(true);
    let content = format!("{}文🙂", "é".repeat(5000));
    window.app_mut().field.set(content.clone());
    let session = Session::detached();
    session.set_wanted(true);
    refresh(&mut window.shell, &session);
    let mut target = target(&window, FIELD, "Name", "text-field");
    target.control_id = Some(window.field.accessibility_id());
    let revision = window.field.content_token().1;
    let query = TextQuery {
        revision,
        kind: TextQueryKind::Range { start: 0, end: -1 },
    };
    assert_eq!(
        query_if(
            &mut window.shell,
            &target,
            &query,
            session.window_snapshot(target.window),
            || true
        ),
        Ok(TextAnswer::Text(content))
    );
    window.app_mut().field.insert("界");
    let updates = window.field.accessibility_updates();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].before_revision, revision);
    assert_eq!(
        updates[0].changes,
        [TextChange::Insert {
            offset: 5002,
            text: "界".into()
        }]
    );
    window.app_mut().field.insert("z");
    session.set_wanted(false);
    refresh(&mut window.shell, &session);
    assert!(
        window.field.accessibility_updates().is_empty(),
        "disable releases pending public text immediately"
    );
    window.app_mut().field.insert("x");
    assert!(
        window.field.accessibility_updates().is_empty(),
        "disabled fields accumulate no journal"
    );
    session.set_wanted(true);
    let id = window.window();
    window.shell.desk.redraw(id);
    refresh(&mut window.shell, &session);
    let before = window.field.content_token().1;
    for _ in 0..40 {
        window.app_mut().field.insert("y");
    }
    assert!(
        window.field.accessibility_updates().len() <= 32,
        "a stalled reader gets a resync, never an unbounded journal"
    );
    assert_eq!(window.field.content_token().1, before + 40);
    window.app_mut().field.set_secret(true);
    assert!(window
        .field
        .accessibility_state(Some(session.field_activation()))
        .is_none());
    assert!(window.field.accessibility_updates().is_empty());
}

#[test]
fn shared_owner_actions_use_the_actual_field_and_reject_a_replacement_incarnation() {
    let mut window = open();
    window.click_in(FIELD).focus(true);
    let session = Session::detached();
    session.set_wanted(true);
    refresh(&mut window.shell, &session);
    let mut target = target(&window, FIELD, "Name", "text-field");
    target.control_id = Some(window.field.accessibility_id());
    assert!(act(&mut window.shell, &target, &Action::Caret(0)));
    assert!(act(
        &mut window.shell,
        &target,
        &Action::Insert(0, "文".into())
    ));
    assert!(window.field.text().starts_with('文'));
    window.app_mut().field.field = Field::new("replacement");
    assert!(!act(
        &mut window.shell,
        &target,
        &Action::Replace("stale".into())
    ));
    assert_eq!(window.field.text(), "replacement");
}

#[test]
fn idle_disable_and_coalesced_reenable_retire_field_journals_without_a_redraw() {
    let mut window = open();
    window.click_in(FIELD).focus(true);
    let id = window.window();
    let session = Session::detached();
    session.set_wanted(true);
    refresh(&mut window.shell, &session);
    window.app_mut().field.insert("pending idle delta");
    window.shell.desk.state_mut(id).unwrap().due.settle_frame();
    session.set_wanted(false);
    refresh(&mut window.shell, &session);
    assert!(!window.shell.desk.state(id).unwrap().due.frame());
    assert!(window.field.accessibility_updates().is_empty());
    assert!(session.window_snapshot(id.serial()).is_none());
    window.app_mut().field.insert("disabled edit");
    assert!(
        window.field.accessibility_updates().is_empty(),
        "disabled input records no changes"
    );
    session.set_wanted(true);
    refresh(&mut window.shell, &session);
    window.app_mut().field.insert("old activation delta");
    window.shell.desk.state_mut(id).unwrap().due.settle_frame();
    session.set_wanted(false);
    window.app_mut().field.insert("文🙂");
    session.set_wanted(true);
    // Both wakes arrived before the UI could hear false. The epoch still
    // forces disable/enable and a fresh count, rather than replaying deltas.
    refresh(&mut window.shell, &session);
    let state = window
        .field
        .accessibility_state(Some(session.field_activation()))
        .unwrap();
    assert_eq!(
        state.characters as usize,
        window.field.text().chars().count()
    );
    assert!(window.field.accessibility_updates().is_empty());
    assert!(session.window_snapshot(id.serial()).is_some());
    assert!(!window.shell.desk.state(id).unwrap().due.frame());
}

#[test]
fn a_window_that_only_looks_different_is_drawn_again_and_not_described_again() {
    use crate::frames::Damage;
    let mut window = open();
    let id = window.window();
    let session = Session::detached();
    session.set_wanted(true);
    refresh(&mut window.shell, &session);
    window.shell.desk.state_mut(id).unwrap().due.settle_frame();
    refresh(&mut window.shell, &session);
    let described = window.described;

    window.shell.desk.damage_look(id, Damage::area(BUTTON));
    assert!(window.shell.desk.state(id).unwrap().due.frame());
    refresh(&mut window.shell, &session);
    assert_eq!(window.described, described, "a look says nothing new");

    // A change is described on whichever side of a look it was asked for.
    window.shell.desk.damage(id, Damage::area(FIELD));
    window.shell.desk.damage_look(id, Damage::area(BUTTON));
    refresh(&mut window.shell, &session);
    assert_eq!(window.described, described + 1);
    window.shell.desk.state_mut(id).unwrap().due.settle_frame();
    window.shell.desk.damage_look(id, Damage::area(BUTTON));
    window.shell.desk.damage(id, Damage::area(FIELD));
    refresh(&mut window.shell, &session);
    assert_eq!(window.described, described + 2);
}

fn open_paced() -> TestWindow<TestApp<Form>> {
    open_app(
        "accessibility-paced-fixture",
        Window::new("Form", 160, 120).paced(),
        TestApp::new(form())
            .on_fields(|s, _| TestHost::Single(&mut s.field))
            .on_paint(|_, _, frame| {
                frame.canvas().fill(FIELD, 0xffffffff);
                frame.canvas().fill(BUTTON, 0xff808080);
            })
            .on_inventory(|s, _, _, _| {
                s.described += 1;
                Some(json!({"nodes_complete":true,"nodes":[s.node(FIELD,"Name","text-field"),s.node(BUTTON,"Apply","button")]}))
            })
            .on_inspect(|s, _, _, x, y| {
                let node = if FIELD.holds(x, y) {
                    s.node(FIELD, "Name", "text-field")
                } else {
                    s.node(BUTTON, "Apply", "button")
                };
                Some(json!({"nodes":[node]}))
            }),
    )
}

#[test]
fn one_change_with_a_pending_frame_describes_once_across_intervening_wakes() {
    use crate::frames::Damage;
    let mut window = open_paced();
    let id = window.window();
    window.screen_reader();
    // Draw one frame so `frame_pending` is armed, then hold the compositor callback.
    let _ = window.repaint();
    window.hold_frames(true);

    let painted = window.painted();
    let session_described = window.described();
    let app_described = window.app().described;

    window.with(|_, desk| desk.redraw(id));
    assert_eq!(window.painted(), painted, "frame stays pending");
    assert!(window.is_due(), "owed frame remains due until callback");
    assert_eq!(window.described(), session_described + 1);
    assert_eq!(window.app().described, app_described + 1);

    // Several intervening wakes (plain loop wakes and look-only updates) must
    // not rebuild the semantic inventory while the frame is still pending.
    for _ in 0..4 {
        window.turn();
    }
    window.with(|_, desk| desk.damage_look(id, Damage::area(BUTTON)));
    window.turn();
    assert_eq!(window.painted(), painted, "frame is still pending");
    assert!(window.is_due());
    assert_eq!(
        window.described(),
        session_described + 1,
        "intervening wakes while frame is pending must not re-describe"
    );
    assert_eq!(window.app().described, app_described + 1);

    window.hold_frames(false).turn();
    assert_eq!(window.painted(), painted + 1);
    assert!(!window.is_due());
    assert_eq!(window.described(), session_described + 1);
    assert_eq!(window.app().described, app_described + 1);

    // A later change requested before or after a look while pending still describes once.
    window.hold_frames(true);
    window.with(|_, desk| {
        desk.damage_look(id, Damage::area(BUTTON));
        desk.damage(id, Damage::area(FIELD));
    });
    window.turn();
    window.turn();
    assert_eq!(window.painted(), painted + 1);
    assert_eq!(window.described(), session_described + 2);
    assert_eq!(window.app().described, app_described + 2);

    window.with(|_, desk| {
        desk.damage(id, Damage::area(FIELD));
        desk.damage_look(id, Damage::area(BUTTON));
    });
    window.turn();
    assert_eq!(window.described(), session_described + 3);
    assert_eq!(window.app().described, app_described + 3);

    window.hold_frames(false).turn();
    assert_eq!(window.painted(), painted + 2);
    assert_eq!(window.described(), session_described + 3);
    assert_eq!(window.app().described, app_described + 3);
}

#[test]
fn drawing_before_a_session_refresh_still_describes_the_change() {
    let mut window = open();
    let id = window.window();
    let session = Session::detached();
    session.set_wanted(true);
    refresh(&mut window.shell, &session);
    let described = window.described;

    window.with(|_, desk| desk.redraw(id));
    assert!(!window.is_due(), "the frame itself was drawn");
    assert!(
        window.shell.desk.state(id).unwrap().due.described(),
        "drawing must not erase an undelivered description"
    );

    refresh(&mut window.shell, &session);
    assert_eq!(window.described, described + 1);
    refresh(&mut window.shell, &session);
    assert_eq!(
        window.described,
        described + 1,
        "once handed to the session, further refreshes do not re-describe"
    );
}
