//! Painter owns geometry while this model retains all registered items and clones/updates only the
//! visible range.
//! Never asks every item's menu to refresh when an overflow view opens.

use super::*;
use seeddesk_core::desktop_protocol::ActivationTokenTarget;
use seeddesk_ui::stable_list::StableList;

thread_local! {
    static PENDING_TRAY_ACTIVATIONS: RefCell<BTreeMap<u64, tray::PreparedActivation>> = const { RefCell::new(BTreeMap::new()) };
}

pub(super) fn request_tray_activation(
    state: &DesktopState,
    key: &str,
    action: tray::ActivationAction,
) -> DesktopAction {
    let route = InteractionRoute::of(state);
    if route.pointer() != InteractionOwner::Shell || route.keyboard() != InteractionOwner::Shell {
        return DesktopAction::None;
    }
    let Some(activation) = tray::prepare_activation(key, action) else {
        return DesktopAction::None;
    };
    let Some(target) = activation.target() else {
        // An unattributed publisher keeps its ordinary action, without extra
        // focus authority. It never receives another application's token.
        tray::activate_with_token(activation, None);
        return DesktopAction::None;
    };
    let request = loop {
        let id = u64::from_ne_bytes(
            uuid::Uuid::new_v4().as_bytes()[..8]
                .try_into()
                .expect("UUID has eight leading bytes"),
        );
        if id != 0 && !PENDING_TRAY_ACTIVATIONS.with(|pending| pending.borrow().contains_key(&id)) {
            break id;
        }
    };
    PENDING_TRAY_ACTIVATIONS.with(|pending| pending.borrow_mut().insert(request, activation));
    DesktopAction::RequestActivationToken { request, target }
}

pub(super) fn finish_tray_activation(
    state: &DesktopState,
    request: u64,
    target: ActivationTokenTarget,
    token: Option<String>,
) {
    let Some(activation) =
        PENDING_TRAY_ACTIVATIONS.with(|pending| pending.borrow_mut().remove(&request))
    else {
        return;
    };
    let route = InteractionRoute::of(state);
    if activation.target() == Some(target)
        && route.pointer() == InteractionOwner::Shell
        && route.keyboard() == InteractionOwner::Shell
    {
        tray::activate_with_token(activation, token);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TrayControlPress {
    pub(super) key: String,
    pub(super) menu: bool,
    pub(super) kind: tray::PressKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TrayControlRow {
    pub(super) item: PublishedIcon,
    pub(super) available: bool,
}

#[derive(Default)]
pub(super) struct TrayControls {
    shown: Rc<Vec<PublishedIcon>>,
    live: Rc<Vec<PublishedIcon>>,
    held: StableList<Rc<Vec<PublishedIcon>>, TrayControlPress>,
    revoked: BTreeSet<String>,
    first: usize,
    pressed: bool,
}

impl TrayControls {
    /// Offer the newest observation. A vanished or changed action loses its
    /// authority at once but keeps its displayed slot while the view is in use.
    pub(super) fn observe(&mut self, items: Rc<Vec<PublishedIcon>>, over: bool) {
        if let Some(ready) = self.held.pointer(over) {
            self.apply(ready);
        }
        if Rc::ptr_eq(&self.live, &items) || *self.live == *items {
            return;
        }
        self.live = Rc::clone(&items);
        let live_actions = items
            .iter()
            .map(|item| (item.key.as_str(), item.menu))
            .collect::<BTreeMap<_, _>>();
        for old in self.shown.iter() {
            if live_actions.get(old.key.as_str()) != Some(&old.menu) {
                self.revoked.insert(old.key.clone());
            }
        }
        if let Some(ready) = self.held.offer(items) {
            self.apply(ready);
        }
    }

    fn apply(&mut self, items: Rc<Vec<PublishedIcon>>) {
        self.shown = items;
        self.revoked.clear();
        self.first = self.first.min(self.shown.len().saturating_sub(1));
    }

    pub(super) fn len(&self) -> usize {
        self.shown.len()
    }

    pub(super) fn first(&self) -> usize {
        self.first
    }

    /// Clone only visible rows, independent of the number of retained items.
    /// Zero capacity means no visible work; it never drops registered items.
    pub(super) fn visible(&self, capacity: usize) -> Vec<TrayControlRow> {
        self.shown
            .iter()
            .skip(self.first)
            .take(capacity)
            .map(|item| TrayControlRow {
                item: item.clone(),
                available: !self.revoked.contains(&item.key),
            })
            .collect()
    }

    /// Scroll/reveal is a deliberate change. A held press keeps its original
    /// view until release, including when navigation would put another item in
    /// its slot. The caller brings a keyboard selection into this viewport.
    pub(super) fn reveal(&mut self, key: &str, capacity: usize) -> bool {
        if self.pressed || !self.live.iter().any(|item| item.key == key) {
            return false;
        }
        self.held.reset();
        self.apply(Rc::clone(&self.live));
        let index = self
            .shown
            .iter()
            .position(|item| item.key == key)
            .expect("the chosen live identity was just applied");
        let capacity = capacity.max(1);
        if index < self.first {
            self.first = index;
        } else if index >= self.first.saturating_add(capacity) {
            self.first = index + 1 - capacity;
        }
        true
    }

    pub(super) fn press(&mut self, key: &str, kind: tray::PressKind) -> bool {
        if self.pressed {
            return false;
        }
        let Some(item) = self.shown.iter().find(|item| item.key == key) else {
            return false;
        };
        if self.revoked.contains(key) {
            return false;
        }
        self.held.press(TrayControlPress {
            key: key.to_owned(),
            menu: item.menu,
            kind,
        });
        self.pressed = true;
        true
    }

    pub(super) fn release(&mut self, over_key: Option<&str>) -> Option<TrayControlPress> {
        self.pressed = false;
        let press = self.held.release().filter(|press| {
            over_key == Some(press.key.as_str())
                && !self.revoked.contains(&press.key)
                && self
                    .live
                    .iter()
                    .any(|item| item.key == press.key && item.menu == press.menu)
        });
        if let Some(ready) = self.held.take_ready() {
            self.apply(ready);
        }
        press
    }
}

/// Carry a deliberate bar/overflow action to the same live item. The menu
/// source is retained independently of whether the bar can still fit its icon.
pub(super) fn dispatch_tray_control(
    state: &mut DesktopState,
    output: usize,
    anchor: Rect,
    press: TrayControlPress,
) -> DesktopAction {
    let items = tray_items();
    let Some(item) = items
        .iter()
        .find(|item| item.key == press.key && item.menu == press.menu)
    else {
        return DesktopAction::None;
    };
    let kind = if item.menu && press.kind == tray::PressKind::Activate {
        tray::PressKind::ContextMenu
    } else {
        press.kind
    };
    if kind == tray::PressKind::ContextMenu && !item.entries.is_empty() {
        open_tray_menu_at(state, output, &item.key, anchor);
    } else {
        return request_tray_activation(
            state,
            &item.key,
            tray::ActivationAction::Press {
                x: anchor.x,
                y: anchor.y,
                kind,
            },
        );
    }
    DesktopAction::None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn icons(keys: &[&str]) -> Rc<Vec<PublishedIcon>> {
        Rc::new(
            keys.iter()
                .map(|key| PublishedIcon {
                    key: (*key).into(),
                    title: "Same title".into(),
                    tooltip: String::new(),
                    icon: None,
                    menu: false,
                    entries: Vec::new(),
                })
                .collect(),
        )
    }

    #[test]
    fn overflow_retains_every_identity_and_only_materializes_the_visible_page() {
        let mut controls = TrayControls::default();
        controls.observe(icons(&["a", "b", "c", "d", "e"]), false);
        assert_eq!(controls.len(), 5);
        assert!(controls.visible(0).is_empty());
        assert_eq!(
            controls
                .visible(2)
                .iter()
                .map(|row| row.item.key.as_str())
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert!(controls.reveal("e", 2));
        assert_eq!(controls.first(), 3);
        assert_eq!(
            controls
                .visible(2)
                .iter()
                .map(|row| row.item.key.as_str())
                .collect::<Vec<_>>(),
            ["d", "e"]
        );
        assert!(controls.reveal("a", 2));
        assert_eq!(controls.first(), 0);
    }

    #[test]
    fn overflow_holds_slots_and_never_redirects_a_press_to_a_new_owner() {
        let mut controls = TrayControls::default();
        controls.observe(icons(&["old-owner", "b"]), false);
        controls.observe(icons(&["old-owner", "b"]), true);
        assert!(controls.press("old-owner", tray::PressKind::Activate));
        controls.observe(icons(&["new-owner", "b", "c"]), true);
        assert_eq!(controls.len(), 2);
        assert_eq!(controls.visible(1)[0].item.key, "old-owner");
        assert!(!controls.visible(1)[0].available);
        assert!(!controls.reveal("c", 1));
        assert_eq!(controls.first(), 0, "a held press prevents navigation");
        controls.observe(icons(&["newest-owner"]), false);
        assert!(controls.release(Some("new-owner")).is_none());
        assert_eq!(controls.visible(2)[0].item.key, "newest-owner");
        assert_eq!(controls.len(), 1);
    }

    #[test]
    fn overflow_keeps_the_latest_observation_even_when_it_matches_the_held_view() {
        let mut controls = TrayControls::default();
        controls.observe(icons(&["a", "b"]), false);
        assert!(controls.press("a", tray::PressKind::SecondaryActivate));
        controls.observe(icons(&["c"]), true);
        controls.observe(icons(&["a", "b"]), true);
        assert!(
            controls.release(Some("a")).is_none(),
            "departed authority stays revoked during the hold"
        );
        controls.observe(icons(&["a", "b"]), false);
        assert_eq!(controls.len(), 2);
        assert!(controls.press("a", tray::PressKind::SecondaryActivate));
        let press = controls.release(Some("a")).unwrap();
        assert_eq!(press.kind, tray::PressKind::SecondaryActivate);
    }
}
