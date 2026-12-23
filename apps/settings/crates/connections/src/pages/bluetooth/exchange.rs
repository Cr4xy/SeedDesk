//! File exchange presentation stays separate from native custody and radio pairing.
use crate::pages::bluetooth::model::DevicePresentation as _;
mod chooser;
mod drawing;
mod locale;
mod presentation;
#[cfg(test)]
mod tests;

use super::theme;
pub(super) use chooser::Chooser;
pub(super) use presentation::{Action, Availability, Key, Row};
use seeddesk_app_drawing::text::Text;
use seeddesk_app_widgets::{
    commands, field::Field, field_input, keys::Key as KeyPress, scroll_view::ScrollView,
};
use seeddesk_ui::stable_list::StableList;
use seeddesk_ui::{ButtonInteraction, ButtonState, TextFieldModifiers};
use std::collections::BTreeMap;
pub(super) fn label() -> &'static str {
    locale::text("File transfers")
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Target {
    Button(Key, Box<Action>),
    Name(Key),
}

pub(super) struct Intent {
    pub action: Action,
    pub name: Option<String>,
}

pub(super) struct Panel {
    pub text: Text,
    pub width: i32,
    pub height: i32,
    shown: Vec<Row>,
    latest: Vec<Row>,
    stable: StableList<Vec<Row>, Option<Target>>,
    fields: BTreeMap<Key, Field>,
    focus: Option<Target>,
    hovered: Option<Target>,
    pressing: ButtonInteraction<Target>,
    pointer: Option<(f64, f64)>,
    commands: Vec<(u32, Target)>,
    next_command: u32,
    pub scroll: ScrollView,
    pub effects: Vec<Intent>,
    pub open: bool,
    chooser_open: bool,
}
fn has_enabled_button(rows: &[Row], key: Key, action: &Action) -> bool {
    rows.iter()
        .find(|r| r.key == key)
        .is_some_and(|row| row.buttons.iter().any(|b| &b.action == action && b.enabled))
}

impl Panel {
    pub fn synchronize(
        &mut self,
        view: Result<&crate::obex::View, &str>,
        radio: &super::model::Snapshot,
        displayed: &super::model::Snapshot,
        selected: Option<&str>,
        availability: Availability,
        chooser: &Chooser,
    ) -> bool {
        let mut toolbar = Row::new(Key::Toolbar, locale::text("Bluetooth file transfers"));
        toolbar.button("Back to devices", Action::Back, availability);
        toolbar.button("Check file access…", Action::CheckFileAccess, availability);
        toolbar.detail.push(
            locale::text("The file access check sends no data and does not enable transfers.")
                .into(),
        );
        let selected = selected.filter(|path| {
            displayed
                .exchange_device(path)
                .is_some_and(|selected| radio.exchange_device(path) == Some(selected))
        });
        if let Some((device, binding)) = selected.and_then(|path| radio.exchange_device(path)) {
            let label = selected
                .and_then(|path| radio.device(path))
                .map_or("", |d| d.display_name());
            toolbar
                .detail
                .push(format!("{} {}", locale::text("Selected device:"), label));
            toolbar.button(
                "Choose files to send…",
                Action::Send { device, binding },
                availability,
            );
        } else {
            toolbar.detail.push(
                locale::text("Select a Bluetooth device on the devices page before sending files.")
                    .into(),
            );
        }
        if let Some((bluez, binding)) = radio.exchange_context() {
            if view.as_ref().is_ok_and(|v| {
                v.snapshot.receive.is_none()
                    && v.snapshot.retiring_receive.is_none()
                    && v.pending_receive.is_empty()
            }) {
                toolbar.button(
                    "Receive into folder…",
                    Action::Receive { bluez, binding },
                    availability,
                );
            }
        }
        if view.as_ref().is_ok_and(|v| {
            !v.snapshot.recovered.scans.iter().any(|s| {
                !matches!(
                    s.phase,
                    seeddesk_app_services::obex_protocol::recovered::ScanPhase::Released
                )
            })
        }) {
            toolbar.button("Review kept files…", Action::Scan, availability);
        }
        if chooser.waiting() {
            toolbar
                .detail
                .push(locale::text("Waiting for your file or folder choice.").into());
            toolbar.button("Cancel file question", Action::CancelChooser, availability);
        }
        if let Some(notice) = &chooser.notice {
            toolbar.detail.push(notice.clone());
        }
        self.chooser_open = chooser.waiting();
        let mut rows = vec![toolbar];
        match view {
            Ok(view) => {
                let mut projected = presentation::rows(view, availability);
                for row in &mut projected {
                    let request = match row.key {
                        Key::Receive(id) | Key::Pending(id) | Key::Recovery(id) => Some(id),
                        Key::Transfer(id) => view
                            .snapshot
                            .transfers
                            .iter()
                            .find(|t| t.request == id)
                            .and_then(|t| match &t.file {
                                seeddesk_app_services::obex_protocol::File::Receive {
                                    offer,
                                    ..
                                } => Some(offer.consent),
                                _ => None,
                            }),
                        _ => None,
                    };
                    if let Some(folder) = request.and_then(|id| chooser.folders.get(&id)) {
                        row.detail
                            .push(format!("{} {}", locale::text("Chosen folder:"), folder));
                    }
                }
                rows.extend(projected);
            }
            Err(error) => {
                let mut row = Row::new(Key::Notice, locale::text("File transfers unavailable"));
                row.detail.push(error.into());
                rows.push(row);
            }
        }
        for button in rows.iter_mut().flat_map(|row| &mut row.buttons) {
            let eligible = match &button.action {
                Action::Send { .. } => view.is_ok_and(|v| v.send_unavailable.is_none()),
                Action::Receive { .. } | Action::Approve { .. } => {
                    view.is_ok_and(|v| v.receive_unavailable.is_none())
                }
                Action::Scan | Action::SaveRecovered(_) | Action::DiscardRecovered(_) => {
                    view.is_ok_and(|v| v.recovery_unavailable.is_none())
                }
                _ => true,
            };
            button.enabled &= eligible;
        }
        self.update(rows)
    }
    /// Recheck the exact action against current observations, separately from hover protection.
    pub fn action_available(&self, action: &Action) -> bool {
        self.latest
            .iter()
            .any(|row| row.buttons.iter().any(|b| &b.action == action && b.enabled))
    }
    pub fn new(text: Text) -> Self {
        Self {
            text,
            width: 0,
            height: 0,
            shown: Vec::new(),
            latest: Vec::new(),
            stable: StableList::default(),
            fields: BTreeMap::new(),
            focus: None,
            hovered: None,
            pressing: ButtonInteraction::new(),
            pointer: None,
            commands: Vec::new(),
            next_command: 1,
            scroll: ScrollView::new(),
            effects: Vec::new(),
            open: false,
            chooser_open: false,
        }
    }
    pub fn update(&mut self, rows: Vec<Row>) -> bool {
        if self.latest == rows {
            return false;
        }
        for row in &rows {
            if let Some(name) = &row.name {
                self.fields
                    .entry(row.key)
                    .or_insert_with(|| Field::new(name));
            }
        }
        self.latest = rows.clone();
        // Protective disabling is immediate; enabling, labels and positions wait.
        let mut changed = false;
        let over = self.holds_still(&rows);
        // Older rows still waiting are replaced by these.
        let _ = self.stable.pointer(over);
        if let Some(rows) = self.stable.offer(rows) {
            self.apply(rows);
            changed = true;
        } else {
            changed |= self.refresh_words();
        }
        changed || self.shown != self.latest
    }
    /// While the rows hold still, what they say goes on changing, such as how
    /// much of a file has arrived, as long as no control moves for it.
    fn refresh_words(&mut self) -> bool {
        let mut rows = self.shown.clone();
        for row in &mut rows {
            if let Some(latest) = self.latest.iter().find(|latest| latest.key == row.key) {
                row.title.clone_from(&latest.title);
                row.detail.clone_from(&latest.detail);
            }
        }
        if rows == self.shown || !self.layout_of(&rows).same_controls(&self.layout()) {
            return false;
        }
        self.shown = rows;
        true
    }
    fn settle_rows(&mut self) {
        // With nothing waiting, the next rows decide for themselves.
        let Some(next) = self.stable.pending() else {
            return;
        };
        let over = self.holds_still(next);
        if let Some(rows) = self.stable.pointer(over) {
            self.apply(rows);
        }
    }
    fn apply(&mut self, rows: Vec<Row>) {
        self.shown = rows;
        for row in &self.shown {
            for b in &row.buttons {
                let target = Target::Button(row.key, Box::new(b.action.clone()));
                if !self.commands.iter().any(|(_, old)| old == &target) {
                    if let Some(next) = self.next_command.checked_add(1) {
                        self.commands.push((self.next_command, target));
                        self.next_command = next;
                    }
                }
            }
        }
        self.commands.retain(|(_, target)| {
            self.shown.iter().any(|row| {
                row.buttons
                    .iter()
                    .any(|b| *target == Target::Button(row.key, Box::new(b.action.clone())))
            })
        });
        self.fields.retain(|key, _| {
            self.latest
                .iter()
                .chain(&self.shown)
                .any(|row| row.key == *key && row.name.is_some())
        });
        if self
            .focus
            .as_ref()
            .is_some_and(|t| !self.targets().contains(t))
        {
            self.focus = None;
        }
        self.scroll.clamp(self.layout().extent);
    }
    pub fn resized(&mut self, width: i32, height: i32) {
        self.width = width.max(0);
        self.height = height.max(0);
        self.pointer_left();
        self.scroll.clamp(self.layout().extent);
    }
    pub fn appearance_changed(&mut self) {
        self.pointer_left();
        self.scroll.clamp(self.layout().extent);
    }
    pub fn set_open(&mut self, open: bool) {
        self.pointer_left();
        self.open = open;
        self.focus = None;
    }
    pub fn name(&self, key: Key) -> Option<&str> {
        self.fields.get(&key).map(Field::text)
    }
    fn enabled(&self, target: &Target) -> bool {
        match target {
            Target::Name(key) => self
                .latest
                .iter()
                .any(|row| row.key == *key && row.name.is_some()),
            Target::Button(key, action) => {
                let action = action.as_ref();
                !(self.chooser_open
                    && matches!(
                        action,
                        Action::Send { .. } | Action::Receive { .. } | Action::SaveRecovered(_)
                    ))
                    && has_enabled_button(&self.latest, *key, action)
                    && has_enabled_button(&self.shown, *key, action)
                    && (!matches!(
                        action,
                        Action::Approve { .. } | Action::Save { .. } | Action::SaveRecovered(_)
                    ) || self
                        .name(*key)
                        .is_some_and(seeddesk_app_services::obex_protocol::valid_received_name))
            }
        }
    }
    fn activate(&mut self, target: Target) -> bool {
        if !self.enabled(&target) {
            return false;
        }
        match target {
            Target::Name(_) => {
                self.focus = Some(target);
            }
            Target::Button(key, action) => {
                let name = self.name(key).map(str::to_owned);
                self.effects.push(Intent {
                    action: *action,
                    name,
                });
            }
        }
        true
    }
    fn targets(&self) -> Vec<Target> {
        self.shown
            .iter()
            .flat_map(|r| {
                r.name
                    .as_ref()
                    .map(|_| Target::Name(r.key))
                    .into_iter()
                    .chain(
                        r.buttons
                            .iter()
                            .map(|b| Target::Button(r.key, Box::new(b.action.clone()))),
                    )
            })
            .collect()
    }
    pub fn command_table(&self) -> commands::Table<u32> {
        use commands::Command;
        use seeddesk_app_drawing::icon::Common;
        commands::Table::new(self.commands.iter().filter_map(|(id, target)| {
            let Target::Button(key, action) = target else {
                return None;
            };
            let row = self.shown.iter().find(|r| r.key == *key)?;
            let b = row.buttons.iter().find(|b| &b.action == action.as_ref())?;
            let command = Command::new(
                *id,
                format!("{}: {}", row.title, locale::text(b.label)),
                Common::Grip,
            )
            .enabled(self.enabled(target));
            Some(if matches!(action.as_ref(), Action::Back) {
                command.shortcut(commands::Shortcut::named(KeyPress::Escape).any_modifiers())
            } else {
                command
            })
        }))
    }
    pub fn command(&mut self, id: u32) -> bool {
        self.commands
            .iter()
            .find(|(old, _)| *old == id)
            .map(|(_, t)| t.clone())
            .is_some_and(|t| self.activate(t))
    }
    pub fn key(&mut self, key: KeyPress, modifiers: TextFieldModifiers) -> bool {
        match key {
            KeyPress::Tab => {
                let targets: Vec<_> = self
                    .targets()
                    .into_iter()
                    .filter(|t| self.enabled(t))
                    .collect();
                if targets.is_empty() {
                    return false;
                }
                let at = self
                    .focus
                    .as_ref()
                    .and_then(|f| targets.iter().position(|t| t == f));
                let at = if modifiers.shift {
                    at.map_or(targets.len() - 1, |i| {
                        (i + targets.len() - 1) % targets.len()
                    })
                } else {
                    at.map_or(0, |i| (i + 1) % targets.len())
                };
                self.focus = Some(targets[at].clone());
                self.reveal_focus();
                true
            }
            KeyPress::Enter | KeyPress::Space => {
                if let Some(Target::Button(..)) = &self.focus {
                    return self.activate(self.focus.clone().unwrap());
                }
                false
            }
            KeyPress::Escape => {
                self.effects.push(Intent {
                    action: Action::Back,
                    name: None,
                });
                true
            }
            _ => self
                .scroll
                .key(
                    key,
                    usize::try_from(theme::button_height()).unwrap_or(1),
                    self.layout().extent,
                )
                .unwrap_or(false),
        }
    }
    fn reveal_focus(&mut self) {
        let layout = self.layout();
        if let Some(area) = layout.area(self.focus.as_ref()) {
            let top = area.y.saturating_add(self.scroll.pixels());
            self.scroll.reveal(
                usize::try_from(top).unwrap_or(0),
                usize::try_from(area.height).unwrap_or(0),
                layout.extent,
            );
        }
    }
    pub fn pointer_moved(&mut self, x: f64, y: f64) -> bool {
        self.pointer = Some((x, y));
        self.settle_rows();
        let layout = self.layout();
        let dragged = self.scroll.drag(layout.bar, x, y, layout.extent);
        let target = self.layout().target(x, y);
        let changed = self.hovered != target;
        self.hovered = target;
        changed || dragged
    }
    pub fn pointer_left(&mut self) -> bool {
        self.pointer = None;
        self.hovered = None;
        self.pressing.cancel();
        self.scroll.release();
        self.stable.release();
        self.settle_rows();
        true
    }
    pub fn press(&mut self) -> bool {
        let layout = self.layout();
        if let Some((x, y)) = self.pointer {
            if self.scroll.press(layout.bar, x, y, layout.extent) {
                return true;
            }
        }
        let target = self.hovered.clone().filter(|t| self.enabled(t));
        self.stable.press(target.clone());
        self.focus = target.clone();
        self.pressing.press(target);
        true
    }
    pub fn release(&mut self) -> bool {
        let captured = self.stable.release();
        let pressed = self.pressing.release(self.hovered.as_ref());
        self.scroll.release();
        if let (Some(Some(held)), Some(pressed)) = (captured, pressed) {
            if held == pressed {
                self.activate(held);
            }
        }
        self.settle_rows();
        true
    }
    pub fn scroll_by(&mut self, pixels: isize) -> bool {
        self.scroll.scroll_by(pixels, self.layout().extent)
    }
    pub fn hovered_button_state(&self) -> Option<ButtonState> {
        self.hovered.as_ref().map(|t| {
            self.pressing
                .state(t, self.hovered.as_ref(), self.enabled(t))
        })
    }
    pub fn paint(&self, canvas: &mut seeddesk_app_drawing::canvas::Canvas) {
        drawing::paint(self, canvas);
    }
    pub fn inspect(&self, x: f64, y: f64) -> Option<serde_json::Value> {
        serde_json::to_value(drawing::inspect(self, x, y)?).ok()
    }
    pub fn inventory(&self, max: u32) -> Option<serde_json::Value> {
        serde_json::to_value(drawing::inventory(self, max)).ok()
    }
}

impl field_input::Host for Panel {
    fn text_field(&self) -> Option<field_input::View<'_>> {
        let Target::Name(key) = self.focus.as_ref()? else {
            return None;
        };
        if !self.enabled(self.focus.as_ref()?) {
            return None;
        }
        let area = self.layout().area(self.focus.as_ref())?;
        Some(theme::field().view(
            &self.text,
            self.fields.get(key)?,
            area.inset_xy(theme::role_gap(), 0),
        ))
    }
    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        if let Some(target @ Target::Name(_)) = self.layout().target(x, y) {
            if self.enabled(&target) {
                self.focus = Some(target);
                return true;
            }
        }
        false
    }
    fn text_field_mut(&mut self) -> Option<&mut Field> {
        let Target::Name(key) = self.focus.as_ref()? else {
            return None;
        };
        self.fields.get_mut(key)
    }
    fn text_field_changed(&mut self) {}
}
