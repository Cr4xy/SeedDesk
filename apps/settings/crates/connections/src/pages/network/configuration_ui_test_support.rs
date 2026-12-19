//! Real pointer/shared-field input, controller receipts, and retained app frames.
use super::*;
#[allow(unused_imports)]
use crate::pages::network::enterprise::MethodPresentation as _;
#[allow(unused_imports)]
use crate::pages::network::model::{
    DevicePresentation as _, KindPresentation as _, NetworkPresentation as _,
    ReachPresentation as _, SecurityPresentation as _, StatePresentation as _,
};
use crate::pages::network::{client, fixture, layout, profile_client::Command};
use seeddesk_app_widgets::field_input::{Clipboard, Input as FieldInput};
use seeddesk_settings_ui::test_support::{rect_centre, Frame, CTRL, PLAIN};
use seeddesk_ui::appearance::{self, Snapshot};

// The actual NM identity whose route caption exceeded the desktop's bound.
pub(super) const UUID: &str = "65b699ae-0c8f-40bd-beb3-ab87d5784519";
pub fn make_identity(owner: &str, uuid: &str) -> c::ProfileIdentity {
    c::ProfileIdentity {
        owner: owner.into(),
        path: "/org/freedesktop/NetworkManager/Settings/1".into(),
        uuid: uuid.into(),
    }
}
#[track_caller]
pub fn make_snapshot(identity: c::ProfileIdentity) -> c::Snapshot {
    let uuid = identity.uuid.clone();
    c::Snapshot {
        identity,
        version: 8,
        settings: c::ethernet("Lab", &uuid, "eth0").unwrap(),
    }
}
pub fn make_inventory(identity: &c::ProfileIdentity) -> c::Inventory {
    c::Inventory {
        owner: identity.owner.clone(),
        editing_supported: true,
        profiles: vec![c::ProfileEntry {
            owner: identity.owner.clone(),
            path: identity.path.clone(),
            uuid: Some(identity.uuid.clone()),
            name: Some("Lab".into()),
            kind: Some("802-3-ethernet".into()),
            vpn_service_type: None,
            version: Some(8),
            unreadable: None,
        }],
        active: vec![],
    }
}
pub fn identity() -> c::ProfileIdentity {
    make_identity(":1.119", UUID)
}
pub fn snapshot() -> c::Snapshot {
    make_snapshot(identity())
}
pub fn inventory() -> c::Inventory {
    make_inventory(&identity())
}
pub fn profile_inventory(profiles: &[c::ProfileIdentity]) -> c::Inventory {
    let mut current = inventory();
    current.owner = profiles[0].owner.clone();
    current.profiles = profiles
        .iter()
        .map(|profile| c::ProfileEntry {
            owner: profile.owner.clone(),
            path: profile.path.clone(),
            uuid: Some(profile.uuid.clone()),
            ..inventory().profiles.remove(0)
        })
        .collect();
    current
}

#[track_caller]
pub fn load_profile(h: &mut Editor, profile: &c::ProfileIdentity) {
    h.click(&format!("profile-row:{}", profile_key(profile)));
    let command = h.commands().remove(0);
    assert!(matches!(&command, Command::Load { profile: target, .. } if target == profile));
    h.app.configuration_event(c::Event::Loaded {
        token: command.token(),
        result: Ok(c::Snapshot {
            identity: profile.clone(),
            settings: c::ethernet("Lab", &profile.uuid, "eth0").unwrap(),
            ..snapshot()
        }),
    });
}
pub fn profile(suffix: &str) -> String {
    format!("profile:{}:{suffix}", profile_key(&identity()))
}
pub fn draft(suffix: &str) -> String {
    format!("draft:{UUID}:{suffix}")
}
pub fn point(area: Rect) -> (f64, f64) {
    rect_centre(area)
}

pub struct Editor {
    pub app: App,
    pub input: FieldInput,
}
impl Editor {
    pub fn new() -> Self {
        appearance::adopt(Snapshot::default());
        let mut app = App::for_test();
        app.resize(1000, 680);
        app.describe(fixture::described(), 0);
        app.configuration_event(c::Event::Inventory(Ok(inventory())));
        let _ = app.asked();
        let mut result = Self {
            app,
            input: FieldInput::new(Clipboard::in_process()),
        };
        result.input.focus(&mut result.app, true);
        let at = point(layout::compute(&result.app).toolbar.configure);
        result.press(at);
        result.release(at);
        assert!(
            result.app.configuration_open(),
            "real toolbar press opens sheet"
        );
        result
    }
    pub fn loaded() -> Self {
        let mut h = Self::new();
        h.click(&format!("profile-row:{}", profile_key(&identity())));
        let command = h.commands().remove(0);
        assert!(matches!(command, Command::Load { ref profile, .. } if profile == &identity()));
        h.app.configuration_event(c::Event::Loaded {
            token: command.token(),
            result: Ok(snapshot()),
        });
        h
    }
    pub fn commands(&mut self) -> Vec<Command> {
        self.app
            .asked()
            .into_iter()
            .filter_map(|command| match command {
                client::Command::Profile(command)
                | client::Command::GuardedProfile { command, .. } => Some(command),
                _ => None,
            })
            .collect()
    }
    pub fn key(
        &mut self,
        keysym: u32,
        key: Key,
        modifiers: TextFieldModifiers,
        typed: Option<&str>,
    ) {
        if !self.input.key(&mut self.app, keysym, typed, modifiers) {
            self.app.key(key, modifiers, typed);
        }
    }
    pub fn tab(&mut self, back: bool) {
        self.key(
            if back { 0xfe20 } else { 0xff09 },
            Key::Tab,
            TextFieldModifiers {
                shift: back,
                ..Default::default()
            },
            None,
        );
    }
    // Reveal controls with the same real Tab navigation a window uses. No
    // invisible inventory node or test-only scrolling substitutes for input.
    #[track_caller]
    pub fn reveal(&mut self, id: &str) -> Rect {
        let limit = sheet(&self.app).items.len() + 1;
        for _ in 0..limit {
            let laid = sheet(&self.app);
            let item = laid.find(id).unwrap_or_else(|| panic!("no control {id}"));
            if !laid.visible(item).is_empty() {
                return laid.visible(item);
            }
            self.tab(false);
        }
        panic!("Tab did not reveal {id}");
    }
    pub fn press(&mut self, at: (f64, f64)) {
        if !self.input.press(&mut self.app, at.0, at.1, false) {
            self.app.pressed(at.0, at.1);
        }
    }
    pub fn release(&mut self, at: (f64, f64)) {
        if !self.input.release(&mut self.app) {
            self.app.released(at.0, at.1);
        }
    }
    pub fn click(&mut self, id: &str) {
        let at = point(self.reveal(id));
        self.press(at);
        self.release(at);
    }
    #[track_caller]
    pub fn replace(&mut self, id: &str, value: &str) {
        self.click(id);
        self.key(0x61, Key::Character, CTRL, None);
        self.key(0, Key::Character, PLAIN, Some(value));
        assert_eq!(
            self.app.configuration_ui.as_ref().unwrap().fields[id].text(),
            value
        );
    }
    pub fn edit(&mut self, edit: c::Edit) {
        self.app.configuration_action(Action::Edit(
            identity(),
            self.app.configuration.profile_revision,
            edit,
        ));
    }
    pub fn paint(&mut self, scale: i32) {
        self.app.configuration_sync();
        self.app.text.set_scale(scale);
        let (w, h) = self.app.size();
        Frame::render(w * scale, h * scale, scale, |canvas| self.app.draw(canvas))
            .keep(seeddesk_app_media::frame_png::keep);
    }
}

pub fn inventory_for(app: &App) -> WidgetInventoryPayload {
    let inventory = super::inventory(app, 1024);
    validate_inventory(&serde_json::to_value(&inventory).unwrap());
    inventory
}

pub use seeddesk_settings_ui::test_support::inspect::validate_inventory;

#[track_caller]
pub fn validate_sheet_inventory(h: &mut Editor) {
    let laid = sheet(&h.app);
    let ids: Vec<_> = laid
        .items
        .iter()
        .map(|item| {
            published_control_id(h.app.configuration_ui.as_ref(), &item.id)
                .unwrap_or_else(|| panic!("missing semantic identity for {}", item.id))
        })
        .collect();
    let mut unique = BTreeSet::new();
    for id in &ids {
        seeddesk_ui::inventory_identity::validate(id, &mut unique).unwrap();
    }
    for _ in 0..=laid.items.len() {
        assert!(inventory_for(&h.app).nodes_complete);
        h.tab(false);
    }
}

/// Read-only projections for the retained executable's whole-window tests.
pub struct WindowControl {
    pub id: String,
    pub area: Rect,
    visible: Rect,
    enabled: bool,
}
impl WindowControl {
    pub fn enabled(&self) -> bool {
        self.enabled
    }
}
pub struct WindowSheet {
    pub body: Rect,
    pub offset: i32,
    pub footer_text: String,
    pub items: Vec<WindowControl>,
}
impl WindowSheet {
    pub fn find(&self, id: &str) -> Option<&WindowControl> {
        self.items.iter().find(|item| item.id == id)
    }
    pub fn visible(&self, item: &WindowControl) -> Rect {
        item.visible
    }
}
pub fn window_sheet(app: &App) -> WindowSheet {
    let laid = super::sheet(app);
    WindowSheet {
        body: laid.body,
        offset: laid.offset,
        footer_text: laid.footer_text.clone(),
        items: laid
            .items
            .iter()
            .map(|item| WindowControl {
                id: item.id.clone(),
                area: item.area,
                visible: laid.visible(item),
                enabled: item.enabled(),
            })
            .collect(),
    }
}
pub fn profile_key(profile: &c::ProfileIdentity) -> String {
    super::profile_key(profile)
}
pub fn published_control_id(panel: Option<&Panel>, raw: &str) -> Option<String> {
    super::published_control_id(panel, raw)
}
pub fn pressed_reload(app: &App, profile: &c::ProfileIdentity) -> bool {
    app.configuration_ui.as_ref().and_then(|p|p.pressed.as_ref()).is_some_and(|pressed| matches!(&pressed.kind,Kind::Button{action,..} if matches!(action.as_ref(),Action::Reload{profile:target,discard:true} if target==profile)))
}

impl Default for Editor {
    fn default() -> Self {
        Self::new()
    }
}
